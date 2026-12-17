//! The inspector's JavaScript side: `__registerDomainDispatcher` objects, and the natives and
//! router of `ns:inspector`. runtime-devtools owns the session and the frontend connection, and
//! reaches this through the nativescript DLL, which also hands it over as [`InspectorHost`].

use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::rc::Rc;

use v8::inspector::{Inspectable, InspectableImpl, StringBuffer, StringView, V8InspectorSession};

use crate::throw_js_error;

type Args<'s> = v8::FunctionCallbackArguments<'s>;

/// runtime-devtools' side of the inspector. Used on the V8 thread.
pub trait InspectorHost {
    fn connection(&self) -> Option<u64>;
    /// Sends a message to the connected frontend.
    fn send(&self, message: &str);
    fn with_session(&self, f: &mut dyn FnMut(&V8InspectorSession));
    /// Stops every pause, or with `false` puts back the frontend's own setting.
    fn skip_all_pauses(&self, skip: bool);
}

struct Subtype {
    id: u64,
    prototype: v8::Global<v8::Object>,
    name: String,
    describe: Option<v8::Global<v8::Function>>,
}

/// Never borrowed while JS or the inspector runs: both can come back here.
#[derive(Default)]
struct State {
    host: Option<Rc<dyn InspectorHost>>,
    /// `__registerDomainDispatcher` objects
    legacy: HashMap<String, v8::Global<v8::Value>>,
    legacy_call: Option<v8::Global<v8::Function>>,
    /// ns:inspector's, once it loaded
    router: Option<v8::Global<v8::Object>>,
    /// domains V8 doesn't implement the frontend enabled before the router attached
    remembered: HashSet<String>,
    /// per domain, a mark unique to the frontend's last enable or disable
    marks: HashMap<String, u64>,
    last_mark: u64,
    /// newest last: the newest registration on a prototype wins
    subtypes: Vec<Subtype>,
    last_subtype: u64,
    /// a value a describe function logs is described by its constructor's name
    describing: bool,
}

thread_local!(static STATE: RefCell<State> = RefCell::new(State::default()));

fn state<R>(f: impl FnOnce(&mut State) -> R) -> R {
    STATE.with(|s| f(&mut s.borrow_mut()))
}

fn host() -> Option<Rc<dyn InspectorHost>> {
    state(|s| s.host.clone())
}

/// Called by the nativescript DLL once DevTools is attached to this thread's isolate.
pub fn set_host(host: Option<Rc<dyn InspectorHost>>) {
    state(|s| s.host = host);
}

/// Drop isolate-tied handles. Called from `Runtime::drop` while the isolate is still alive.
pub(crate) fn clear_thread_dispatchers() {
    let old = STATE.with(|s| std::mem::take(&mut *s.borrow_mut()));
    drop(old);
}

/// Runs `f` in the main context, then (unless paused) the microtasks it queued.
fn with_js<R>(checkpoint: bool, f: impl FnOnce(&mut v8::PinScope<'_, '_>) -> R) -> Option<R> {
    let isolate_ptr = crate::DELEGATE_ISOLATE_PTR.with(|c| c.get());
    if isolate_ptr.is_null() {
        return None;
    }
    let isolate: &mut v8::Isolate = unsafe { &mut *isolate_ptr };
    v8::scope!(scope, isolate);
    let context = scope.get_slot::<v8::Global<v8::Context>>()?.clone();
    let context = v8::Local::new(scope, &context);
    let scope = &mut v8::ContextScope::new(scope, context);
    v8::tc_scope!(tc, scope);
    let result = f(tc);
    if tc.has_caught() {
        if let Some(exception) = tc.exception() {
            let message = exception.to_rust_string_lossy(tc);
            crate::store_last_js_error(message);
        }
        tc.reset();
    }
    if checkpoint && !crate::defer_microtask_drain() {
        tc.perform_microtask_checkpoint();
    }
    Some(result)
}

/// `"method":"Domain.name"` of a CDP message, without parsing all of it.
fn method_of(message: &str) -> Option<&str> {
    let start = message.find("\"method\":\"")? + 10;
    let end = message[start..].find('"')?;
    Some(&message[start..start + end])
}

fn is_v8_method(method: &str) -> bool {
    V8InspectorSession::can_dispatch_method(StringView::from(method.as_bytes()))
}

fn str<'s>(scope: &mut v8::PinScope<'s, '_>, s: &str) -> v8::Local<'s, v8::String> {
    v8::String::new(scope, s).unwrap()
}

fn get<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    object: v8::Local<'s, v8::Object>,
    key: &str,
) -> v8::Local<'s, v8::Value> {
    let key = str(scope, key);
    object
        .get(scope, key.into())
        .unwrap_or_else(|| v8::undefined(scope).into())
}

/// A frontend's command for a domain V8 doesn't implement: ns:inspector's router, then a
/// `__registerDomainDispatcher` object. `false` passes it on to V8.
pub fn dispatch(connection: u64, message: &str, paused: bool) -> bool {
    let Some(method) = method_of(message).filter(|m| !is_v8_method(m)) else {
        return false;
    };
    // no microtask checkpoint while paused: it would run the app's promise callbacks in paused JS
    with_js(!paused, |scope| {
        dispatch_js_domain(scope, connection, method, message)
    })
    .unwrap_or(false)
}

fn dispatch_js_domain(
    scope: &mut v8::PinScope<'_, '_>,
    connection: u64,
    method: &str,
    message: &str,
) -> bool {
    let (domain, command) = method.split_once('.').unwrap_or((method, ""));
    let (router, mark) = state(|s| {
        let mark = if command == "enable" || command == "disable" {
            s.last_mark += 1;
            s.marks.insert(domain.to_owned(), s.last_mark);
            s.last_mark
        } else {
            s.marks.get(domain).copied().unwrap_or(0)
        };
        if command == "disable" {
            s.remembered.remove(domain);
        }
        (s.router.clone(), mark)
    });
    if let Some(router) = router {
        let text = str(scope, message);
        let parsed =
            v8::json::parse(scope, text).and_then(|m| v8::Local::<v8::Object>::try_from(m).ok());
        if let Some(parsed) = parsed {
            let id = get(scope, parsed, "id");
            let params = get(scope, parsed, "params");
            let args = [
                v8::Number::new(scope, connection as f64).into(),
                id,
                str(scope, domain).into(),
                str(scope, command).into(),
                params,
                text.into(),
            ];
            let answered = call_router(scope, &router, "dispatch", &args).unwrap_or(true);
            // a handler may have paused, and the frontend left meanwhile
            if answered || host().and_then(|h| h.connection()) != Some(connection) {
                return true;
            }
        }
    }
    dispatch_past_router(scope, connection, domain, command, message, mark)
}

/// Whether `router[name](...args)` returned a truthy value; `None` when it threw. What
/// escapes the router's own try/catch (a stack overflow) is logged.
fn call_router<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    router: &v8::Global<v8::Object>,
    name: &str,
    args: &[v8::Local<'s, v8::Value>],
) -> Option<bool> {
    v8::tc_scope!(let tc, scope);
    let router = v8::Local::new(tc, router);
    let f = v8::Local::<v8::Function>::try_from(get(tc, router, name)).ok()?;
    let result = f.call(tc, router.into(), args).map(|r| r.boolean_value(tc));
    if tc.has_caught() && !tc.has_terminated() {
        let text = tc
            .message()
            .map(|m| m.get(tc).to_rust_string_lossy(tc))
            .unwrap_or_default();
        crate::debug_output(&format!("ns:inspector: {text}\n"));
    }
    result
}

/// A `__registerDomainDispatcher` object answers, or `false` for V8 to.
fn dispatch_past_router(
    scope: &mut v8::PinScope<'_, '_>,
    connection: u64,
    domain: &str,
    command: &str,
    message: &str,
    mark: u64,
) -> bool {
    if call_legacy(scope, connection, domain, command, message, mark) {
        return true;
    }
    // nothing handles the domain yet, so the enable stands
    if command == "enable" {
        enable_stands(scope, connection, domain, mark);
    }
    false
}

/// The frontend has `domain` enabled as of its command `mark`, unless it sent another enable or
/// disable since: the router is told, or it is remembered for when it attaches.
fn enable_stands(scope: &mut v8::PinScope<'_, '_>, connection: u64, domain: &str, mark: u64) {
    if host().and_then(|h| h.connection()) != Some(connection) {
        return;
    }
    let router = state(|s| {
        if s.marks.get(domain).copied().unwrap_or(0) != mark {
            return None;
        }
        if s.router.is_none() {
            s.remembered.insert(domain.to_owned());
        }
        s.router.clone()
    });
    if let Some(router) = router {
        let args = [
            v8::Number::new(scope, connection as f64).into(),
            str(scope, domain).into(),
        ];
        call_router(scope, &router, "enabled", &args);
    }
}

/// Frontend `connection` left.
pub fn closed(connection: u64) {
    let router = state(|s| {
        s.remembered.clear();
        s.marks.clear();
        s.router.clone()
    });
    if let Some(router) = router {
        with_js(true, |scope| {
            let args = [v8::Number::new(scope, connection as f64).into()];
            call_router(scope, &router, "closed", &args);
        });
    }
}

/// Answers the command with what the object's method returns, or the error it throws; a
/// promise answers when it settles.
const LEGACY_CALL: &str = r#"(function (target, fn, params, message, id, send, settled) {
  const reply = (body) => {
    let text;
    try {
      text = JSON.stringify({ id, ...body });
    } catch (e) {
      text = JSON.stringify({ id, error: { code: -32000, message: String(e?.message ?? e) } });
    }
    send(text);
  };
  const done = (result) => {
    settled(true);
    reply({ result: result ?? {} });
  };
  const fail = (e) => {
    settled(false);
    reply({ error: { code: -32000, message: String(e?.message ?? e) } });
  };
  try {
    const result = fn.call(target, params, message);
    if (typeof result?.then === 'function') Promise.resolve(result).then(done, fail);
    else done(result);
  } catch (e) {
    fail(e);
  }
})"#;

/// Calls the method of the domain's `__registerDomainDispatcher` object; `false` without one.
fn call_legacy(
    scope: &mut v8::PinScope<'_, '_>,
    connection: u64,
    domain: &str,
    command: &str,
    message: &str,
    mark: u64,
) -> bool {
    let Some(target) = state(|s| s.legacy.get(domain).cloned()) else {
        return false;
    };
    let target = v8::Local::new(scope, &target);
    let Ok(target) = v8::Local::<v8::Object>::try_from(target) else {
        return false;
    };
    let Ok(f) = v8::Local::<v8::Function>::try_from(get(scope, target, command)) else {
        return false;
    };
    let Some(call) = legacy_call(scope) else {
        return false;
    };
    let text = str(scope, message);
    let Some(parsed) =
        v8::json::parse(scope, text).and_then(|m| v8::Local::<v8::Object>::try_from(m).ok())
    else {
        return false;
    };
    let id = get(scope, parsed, "id");
    let params = get(scope, parsed, "params");
    let connection_value: v8::Local<v8::Value> = v8::Number::new(scope, connection as f64).into();
    let settle_data = [
        connection_value,
        str(scope, domain).into(),
        str(scope, command).into(),
        v8::Number::new(scope, mark as f64).into(),
    ];
    let settle_data = v8::Array::new_with_elements(scope, &settle_data);
    let (Some(send), Some(settled)) = (
        v8::Function::builder(legacy_send)
            .data(connection_value)
            .build(scope),
        v8::Function::builder(legacy_settled)
            .data(settle_data.into())
            .build(scope),
    ) else {
        return false;
    };
    let recv = v8::undefined(scope).into();
    let args = [
        target.into(),
        f.into(),
        params,
        parsed.into(),
        id,
        send.into(),
        settled.into(),
    ];
    call.call(scope, recv, &args);
    true
}

fn legacy_call<'s>(scope: &mut v8::PinScope<'s, '_>) -> Option<v8::Local<'s, v8::Function>> {
    if let Some(f) = state(|s| s.legacy_call.clone()) {
        return Some(v8::Local::new(scope, &f));
    }
    let source = str(scope, LEGACY_CALL);
    let f = v8::Script::compile(scope, source, None)?.run(scope)?;
    let f = v8::Local::<v8::Function>::try_from(f).ok()?;
    let global = v8::Global::new(scope, f);
    state(|s| s.legacy_call = Some(global));
    Some(f)
}

fn legacy_send<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    args: Args<'s>,
    _rv: v8::ReturnValue<'s, v8::Value>,
) {
    let connection = args.data().number_value(scope).unwrap_or(0.0) as u64;
    let message = args.get(0).to_rust_string_lossy(scope);
    if let Some(host) = host().filter(|h| h.connection() == Some(connection)) {
        host.send(&message);
    }
}

/// A legacy enable that succeeded, or a disable that failed, leaves the domain enabled.
fn legacy_settled<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    args: Args<'s>,
    _rv: v8::ReturnValue<'s, v8::Value>,
) {
    let Ok(data) = v8::Local::<v8::Array>::try_from(args.data()) else {
        return;
    };
    let item = |i| {
        data.get_index(scope, i)
            .unwrap_or_else(|| v8::undefined(scope).into())
    };
    let (connection, domain, command, mark) = (item(0), item(1), item(2), item(3));
    let connection = connection.number_value(scope).unwrap_or(0.0) as u64;
    let domain = domain.to_rust_string_lossy(scope);
    let command = command.to_rust_string_lossy(scope);
    let mark = mark.number_value(scope).unwrap_or(0.0) as u64;
    let ok = args.get(0).boolean_value(scope);
    if (ok && command == "enable") || (!ok && command == "disable") {
        enable_stands(scope, connection, &domain, mark);
    }
}

pub(crate) fn handle_register_domain_dispatcher(
    scope: &mut v8::PinScope<'_, '_>,
    args: v8::FunctionCallbackArguments,
    mut _retval: v8::ReturnValue,
) {
    if args.length() < 2 {
        throw_js_error(
            scope,
            "__registerDomainDispatcher(domain, dispatcher) expects 2 arguments",
        );
        return;
    }

    let Some(domain) = crate::global_fns::value_to_string(scope, args.get(0)) else {
        throw_js_error(scope, "Unable to convert domain argument to string");
        return;
    };

    let dispatcher_val = args.get(1);
    if !dispatcher_val.is_object() && !dispatcher_val.is_function() {
        throw_js_error(
            scope,
            "dispatcher must be an object or constructor function",
        );
        return;
    }

    // If a constructor was provided, attempt to instantiate it. Keep this
    // resilient: constructor failures should not crash the runtime.
    let mut instance: v8::Local<v8::Value> = dispatcher_val;
    if dispatcher_val.is_function() {
        if let Ok(_ctor) = v8::Local::<v8::Function>::try_from(dispatcher_val) {
            // Build a tiny function expression that constructs the ctor and
            // returns the instance (or null on error).
            if let Some(src) = v8::String::new(
                scope,
                "(function(ctor){ try { return new ctor(); } catch (e) { return null; } })",
            ) {
                if let Some(script) = v8::Script::compile(scope, src, None) {
                    if let Some(factory) = script.run(scope) {
                        if let Ok(factory_fn) = v8::Local::<v8::Function>::try_from(factory) {
                            let recv: v8::Local<v8::Value> = v8::undefined(scope).into();
                            let args = [dispatcher_val];
                            let _ = factory_fn.call(scope, recv, &args).map(|res| {
                                if !res.is_null_or_undefined() {
                                    instance = res;
                                }
                            });
                        }
                    }
                }
            }
        }
    }

    let global = v8::Global::new(scope, instance);
    state(|s| s.legacy.insert(domain, global));
}

/// `__inspectorSendEvent(message)`: to the connected frontend, if any.
pub(crate) fn handle_inspector_send_event(
    scope: &mut v8::PinScope<'_, '_>,
    args: v8::FunctionCallbackArguments,
    mut _retval: v8::ReturnValue,
) {
    if args.length() < 1 {
        throw_js_error(scope, "__inspectorSendEvent(jsonStr) expects 1 argument");
        return;
    }
    let Some(sv) = args.get(0).to_string(scope) else {
        throw_js_error(scope, "__inspectorSendEvent: argument must be a string");
        return;
    };
    let message = sv.to_rust_string_lossy(scope);
    if let Some(host) = host() {
        host.send(&message);
    }
}

pub(crate) fn handle_inspector_timestamp(
    _scope: &mut v8::PinScope<'_, '_>,
    _args: v8::FunctionCallbackArguments,
    mut retval: v8::ReturnValue,
) {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default();
    let ms = now.as_secs() as f64 * 1000.0 + (now.subsec_millis() as f64);
    retval.set_double(ms);
}

/// `__nsInspectorModule()`: `(function (exports, binding, primordials) { ... })`, ns:inspector.
pub(crate) fn handle_ns_inspector_module(
    scope: &mut v8::PinScope<'_, '_>,
    _args: v8::FunctionCallbackArguments,
    mut retval: v8::ReturnValue,
) {
    let source = concat!(
        "(function (exports, binding, primordials) {\n",
        include_str!("js/ns-inspector.js"),
        "\n})"
    );
    let source = str(scope, source);
    let name = str(scope, "nativescript:inspector");
    let origin = v8::ScriptOrigin::new(
        scope,
        name.into(),
        0,
        0,
        false,
        0,
        None,
        false,
        false,
        false,
        None,
    );
    if let Some(f) = v8::Script::compile(scope, source, Some(&origin)).and_then(|s| s.run(scope)) {
        retval.set(f);
    }
}

/// `__nsInspectorBinding()`: ns:inspector's natives once DevTools is attached; undefined
/// before, where builtins.js's stubs stand in.
pub(crate) fn handle_ns_inspector_binding(
    scope: &mut v8::PinScope<'_, '_>,
    _args: v8::FunctionCallbackArguments,
    mut retval: v8::ReturnValue,
) {
    if host().is_none() {
        return;
    }
    let binding = v8::Object::new(scope);
    macro_rules! set {
        ($name:literal, $f:expr) => {{
            if let Some(f) = v8::Function::new(scope, $f) {
                let k = str(scope, $name);
                binding.set(scope, k.into(), f.into());
            }
        }};
    }
    let k = str(scope, "available");
    let t = v8::Boolean::new(scope, true);
    binding.set(scope, k.into(), t.into());
    set!("attach", attach);
    set!("checkDomain", check_domain);
    set!("passOn", pass_on);
    set!("addSubtype", add_subtype);
    set!("removeSubtype", remove_subtype);
    set!("connections", connections);
    set!("send", send);
    set!("wrapObject", wrap_object);
    set!("unwrapObject", unwrap_object);
    set!("releaseObjectGroup", release_object_group);
    set!("addInspectedObject", add_inspected_object);
    set!("captureStackTrace", capture_stack_trace);
    retval.set(binding.into());
}

/// Returns [domain, connectionId] pairs: the domains the frontend enabled before.
fn attach<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    args: Args<'s>,
    mut rv: v8::ReturnValue<'s, v8::Value>,
) {
    let Ok(router) = v8::Local::<v8::Object>::try_from(args.get(0)) else {
        return throw_js_error(scope, "attach expects a router");
    };
    let router = v8::Global::new(scope, router);
    let connection = host().and_then(|h| h.connection());
    let enabled = state(|s| {
        s.router = Some(router);
        std::mem::take(&mut s.remembered)
    });
    let mut pairs = Vec::new();
    if let Some(connection) = connection {
        let mut enabled: Vec<_> = enabled.into_iter().collect();
        enabled.sort();
        for domain in enabled {
            let pair = [
                str(scope, &domain).into(),
                v8::Number::new(scope, connection as f64).into(),
            ];
            pairs.push(v8::Array::new_with_elements(scope, &pair).into());
        }
    }
    rv.set(v8::Array::new_with_elements(scope, &pairs).into());
}

fn check_domain<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    args: Args<'s>,
    _rv: v8::ReturnValue<'s, v8::Value>,
) {
    let name = args.get(0).to_rust_string_lossy(scope);
    if is_v8_method(&format!("{name}.enable")) {
        throw_js_error(
            scope,
            &format!("The {name} domain is implemented by the runtime"),
        );
    }
}

fn connection_arg(scope: &mut v8::PinScope<'_, '_>, args: &Args<'_>) -> Option<u64> {
    let v = args.get(0);
    v.is_number()
        .then(|| v.number_value(scope))
        .flatten()
        .map(|n| n as u64)
}

/// `f` with frontend `connection`'s session, unless it left.
fn with_session<R>(connection: u64, f: impl FnOnce(&V8InspectorSession) -> R) -> Option<R> {
    let host = host().filter(|h| h.connection() == Some(connection))?;
    let mut f = Some(f);
    let mut result = None;
    host.with_session(&mut |session| result = f.take().map(|f| f(session)));
    result
}

fn pass_on<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    args: Args<'s>,
    _rv: v8::ReturnValue<'s, v8::Value>,
) {
    let Some(connection) = connection_arg(scope, &args) else {
        return;
    };
    if host().and_then(|h| h.connection()) != Some(connection) {
        return;
    }
    let message = args.get(1).to_rust_string_lossy(scope);
    let Some(method) = method_of(&message) else {
        return;
    };
    let (domain, command) = method.split_once('.').unwrap_or((method, ""));
    let mark = state(|s| s.marks.get(domain).copied().unwrap_or(0));
    if !dispatch_past_router(scope, connection, domain, command, &message, mark) {
        with_session(connection, |session| {
            session.dispatch_protocol_message(StringView::from(message.as_bytes()))
        });
    }
}

fn add_subtype<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    args: Args<'s>,
    mut rv: v8::ReturnValue<'s, v8::Value>,
) {
    let Ok(prototype) = v8::Local::<v8::Object>::try_from(args.get(0)) else {
        return rv.set_uint32(0);
    };
    let name = args.get(1).to_rust_string_lossy(scope);
    let describe = v8::Local::<v8::Function>::try_from(args.get(2))
        .ok()
        .map(|f| v8::Global::new(scope, f));
    let prototype = v8::Global::new(scope, prototype);
    let id = state(|s| {
        s.last_subtype += 1;
        let id = s.last_subtype;
        s.subtypes.push(Subtype {
            id,
            prototype,
            name,
            describe,
        });
        id
    });
    rv.set_double(id as f64);
}

fn remove_subtype<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    args: Args<'s>,
    _rv: v8::ReturnValue<'s, v8::Value>,
) {
    let id = args.get(0).number_value(scope).unwrap_or(0.0) as u64;
    let removed: Vec<Subtype> = state(|s| {
        let (removed, kept) = std::mem::take(&mut s.subtypes)
            .into_iter()
            .partition(|t| t.id == id);
        s.subtypes = kept;
        removed
    });
    drop(removed);
}

fn connections<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    _args: Args<'s>,
    mut rv: v8::ReturnValue<'s, v8::Value>,
) {
    let ids: Vec<v8::Local<v8::Value>> = host()
        .and_then(|h| h.connection())
        .map(|c| v8::Number::new(scope, c as f64).into())
        .into_iter()
        .collect();
    rv.set(v8::Array::new_with_elements(scope, &ids).into());
}

fn send<'s>(scope: &mut v8::PinScope<'s, '_>, args: Args<'s>, _rv: v8::ReturnValue<'s, v8::Value>) {
    let Some(connection) = connection_arg(scope, &args) else {
        return;
    };
    let message = args.get(1).to_rust_string_lossy(scope);
    if let Some(host) = host().filter(|h| h.connection() == Some(connection)) {
        host.send(&message);
    }
}

/// The connection the first argument names, or `None` with an exception thrown.
fn session_arg(scope: &mut v8::PinScope<'_, '_>, args: &Args<'_>) -> Option<u64> {
    let Some(connection) = connection_arg(scope, args) else {
        throw_js_error(scope, "Invalid session");
        return None;
    };
    if with_session(connection, |_| ()).is_none() {
        throw_js_error(scope, "The session is closed");
        return None;
    }
    Some(connection)
}

fn utf16(scope: &mut v8::PinScope<'_, '_>, value: v8::Local<'_, v8::Value>) -> Vec<u16> {
    let Some(text) = value.is_string().then(|| value.to_string(scope)).flatten() else {
        return Vec::new();
    };
    let mut units = vec![0u16; text.length()];
    text.write_v2(scope, 0, &mut units, v8::WriteFlags::empty());
    units
}

fn wrap_object<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    args: Args<'s>,
    mut rv: v8::ReturnValue<'s, v8::Value>,
) {
    let Some(connection) = session_arg(scope, &args) else {
        return;
    };
    let group = utf16(scope, args.get(2));
    let preview = args.get(3).boolean_value(scope);
    let context = scope.get_current_context();
    let value = args.get(1);
    let bytes = with_session(connection, |session| {
        session
            .wrap_object(scope, context, value, StringView::from(&group[..]), preview)
            .map(|r| r.to_bytes())
    })
    .flatten();
    let json = bytes.and_then(|b| cbor::to_json(&b));
    let value = json
        .and_then(|j| v8::String::new(scope, &j.to_string()))
        .and_then(|j| v8::json::parse(scope, j));
    match value {
        Some(value) => rv.set(value),
        None if scope.is_execution_terminating() => {}
        None => throw_js_error(scope, "The value cannot be wrapped"),
    }
}

fn unwrap_object<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    args: Args<'s>,
    mut rv: v8::ReturnValue<'s, v8::Value>,
) {
    let Some(connection) = session_arg(scope, &args) else {
        return;
    };
    if !args.get(1).is_string() {
        return throw_js_error(scope, "Invalid remote object id");
    }
    let id = args.get(1).to_rust_string_lossy(scope);
    let result = with_session(connection, |session| {
        match session.unwrap_object(scope, StringView::from(id.as_bytes())) {
            Ok((value, _, _)) => Ok(v8::Global::new(scope, value)),
            Err(error) => Err(error
                .as_ref()
                .map(|e| e.string().to_string())
                .unwrap_or_default()),
        }
    });
    match result {
        Some(Ok(value)) => rv.set(v8::Local::new(scope, value)),
        Some(Err(message)) if !message.is_empty() => throw_js_error(scope, &message),
        _ => throw_js_error(scope, "Could not find object with given id"),
    }
}

fn release_object_group<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    args: Args<'s>,
    _rv: v8::ReturnValue<'s, v8::Value>,
) {
    let Some(connection) = session_arg(scope, &args) else {
        return;
    };
    let group = utf16(scope, args.get(1));
    with_session(connection, |session| {
        session.release_object_group(StringView::from(&group[..]))
    });
}

struct FunctionInspectable(v8::Global<v8::Function>);

impl InspectableImpl for FunctionInspectable {
    fn get<'s>(
        &self,
        scope: &mut v8::PinScope<'s, '_>,
        _context: v8::Local<'s, v8::Context>,
    ) -> v8::Local<'s, v8::Value> {
        let value = {
            v8::tc_scope!(let tc, scope);
            let f = v8::Local::new(tc, &self.0);
            let recv = v8::undefined(tc).into();
            f.call(tc, recv, &[]).map(|v| v8::Global::new(tc, v))
        };
        match value {
            Some(v) => v8::Local::new(scope, v),
            None => v8::undefined(scope).into(),
        }
    }
}

fn add_inspected_object<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    args: Args<'s>,
    _rv: v8::ReturnValue<'s, v8::Value>,
) {
    let Some(connection) = session_arg(scope, &args) else {
        return;
    };
    let Ok(get) = v8::Local::<v8::Function>::try_from(args.get(1)) else {
        let message = str(scope, "addInspectedObject expects a function");
        let error = v8::Exception::type_error(scope, message);
        scope.throw_exception(error);
        return;
    };
    let get = v8::Global::new(scope, get);
    with_session(connection, |session| {
        session.add_inspected_object(Inspectable::new(Box::new(FunctionInspectable(get))))
    });
}

/// The caller's stack as a `Runtime.StackTrace`, built as V8's inspector builds them.
fn capture_stack_trace<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    _args: Args<'s>,
    mut rv: v8::ReturnValue<'s, v8::Value>,
) {
    let Some(trace) = v8::StackTrace::current_stack_trace(scope, 200) else {
        return;
    };
    let mut frames = Vec::new();
    for i in 0..trace.get_frame_count() {
        let Some(frame) = trace.get_frame(scope, i) else {
            continue;
        };
        let function = frame
            .get_function_name(scope)
            .map(|f| f.to_rust_string_lossy(scope));
        let url = frame
            .get_script_name_or_source_url(scope)
            .map(|n| n.to_rust_string_lossy(scope))
            .filter(|u| !u.starts_with("data:"))
            .unwrap_or_default();
        frames.push(serde_json::json!({
            "functionName": function.unwrap_or_default(),
            "scriptId": frame.get_script_id().to_string(),
            "url": url,
            "lineNumber": frame.get_line_number().saturating_sub(1),
            "columnNumber": frame.get_column().saturating_sub(1),
        }));
    }
    if frames.is_empty() {
        return;
    }
    let json = serde_json::json!({ "callFrames": frames }).to_string();
    if let Some(value) = v8::String::new(scope, &json).and_then(|j| v8::json::parse(scope, j)) {
        rv.set(value);
    }
}

/// Called for every object V8 mirrors, preview properties included, so it runs no JS.
pub fn value_subtype<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    value: v8::Local<'s, v8::Value>,
) -> Option<v8::UniquePtr<StringBuffer>> {
    STATE.with(|s| {
        let s = s.try_borrow().ok()?;
        let (index, _) = match_subtype(scope, &s.subtypes, value)?;
        let name = &s.subtypes[index].name;
        Some(StringBuffer::create(StringView::from(name.as_bytes())))
    })
}

pub fn description_for_value_subtype<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    value: v8::Local<'s, v8::Value>,
) -> Option<v8::UniquePtr<StringBuffer>> {
    let (describe, instance) = STATE.with(|s| {
        let s = s.try_borrow().ok()?;
        let (index, instance) = match_subtype(scope, &s.subtypes, value)?;
        let describe = (!s.describing)
            .then(|| s.subtypes[index].describe.clone())
            .flatten();
        Some((describe, instance))
    })?;
    let mut text = None;
    if let Some(describe) = describe.filter(|_| !scope.is_execution_terminating()) {
        // as in Chrome, where labels are native, building a mirror never pauses
        let host = host();
        if let Some(host) = &host {
            host.skip_all_pauses(true);
        }
        state(|s| s.describing = true);
        {
            v8::tc_scope!(let tc, scope);
            let f = v8::Local::new(tc, &describe);
            let recv = v8::undefined(tc).into();
            text = f
                .call(tc, recv, &[instance.into()])
                .and_then(|v| v8::Local::<v8::String>::try_from(v).ok())
                .filter(|s| s.length() > 0)
                .map(|s| s.to_rust_string_lossy(tc));
        }
        state(|s| s.describing = false);
        if let Some(host) = &host {
            host.skip_all_pauses(false);
        }
    }
    let text = match text {
        Some(text) => v8::String::new(scope, &text)?,
        None => instance.get_constructor_name(),
    };
    // the frontend reads a node's description as `name#id.class` and shows only its start
    const MAX_DESCRIPTION: usize = 1000;
    let mut units = vec![0u16; text.length().min(MAX_DESCRIPTION)];
    text.write_v2(scope, 0, &mut units, v8::WriteFlags::empty());
    if units.len() < text.length() && units.last().is_some_and(|u| (0xD800..0xDC00).contains(u)) {
        units.pop();
    }
    Some(StringBuffer::create(StringView::from(&units[..])))
}

/// The registration `value` (a Proxy: its target) belongs to, and that object. Runs no JS.
fn match_subtype<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    list: &[Subtype],
    value: v8::Local<'s, v8::Value>,
) -> Option<(usize, v8::Local<'s, v8::Object>)> {
    if list.is_empty() || !value.is_object() {
        return None;
    }
    let mut current = value;
    while let Ok(proxy) = v8::Local::<v8::Proxy>::try_from(current) {
        current = proxy.get_target(scope);
    }
    let object = v8::Local::<v8::Object>::try_from(current).ok()?;
    let mut level = object.get_prototype(scope);
    let mut found = None;
    while let Some(prototype) = level.and_then(|l| v8::Local::<v8::Object>::try_from(l).ok()) {
        found = list.iter().rposition(|s| s.prototype == prototype);
        if found.is_some() {
            break;
        }
        level = prototype.get_prototype(scope);
    }
    let index = found?;
    // as in Chrome, a class's prototype is not one of its instances
    (!is_constructor_prototype(scope, object)).then_some((index, object))
}

/// The own data property `name`, read without running JS (no trap, no getter).
fn own_data<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    object: v8::Local<'s, v8::Object>,
    name: &str,
) -> Option<v8::Local<'s, v8::Value>> {
    if object.is_proxy() {
        return None;
    }
    let key = v8::String::new(scope, name)?.into();
    if !object.has_real_named_property(scope, key)? {
        return None;
    }
    let descriptor = object.get_own_property_descriptor(scope, key)?;
    let descriptor = v8::Local::<v8::Object>::try_from(descriptor).ok()?;
    let value = v8::String::new(scope, "value")?;
    if !descriptor.has_real_named_property(scope, value.into())? {
        return None;
    }
    descriptor.get(scope, value.into())
}

fn is_constructor_prototype<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    object: v8::Local<'s, v8::Object>,
) -> bool {
    v8::tc_scope!(let tc, scope);
    let Some(constructor) = own_data(tc, object, "constructor")
        .and_then(|c| v8::Local::<v8::Function>::try_from(c).ok())
    else {
        return false;
    };
    own_data(tc, constructor.into(), "prototype").is_some_and(|p| p == object)
}

/// The CBOR V8's inspector serializes protocol objects to (crdtp), as JSON.
mod cbor {
    use serde_json::{Map, Number, Value};

    pub fn to_json(bytes: &[u8]) -> Option<Value> {
        let mut reader = Reader { bytes, at: 0 };
        let value = reader.item()?;
        (reader.at == bytes.len()).then_some(value)
    }

    struct Reader<'a> {
        bytes: &'a [u8],
        at: usize,
    }

    enum Item {
        Value(Value),
        Break,
    }

    impl Reader<'_> {
        fn take(&mut self, n: usize) -> Option<&[u8]> {
            let slice = self.bytes.get(self.at..self.at.checked_add(n)?)?;
            self.at += n;
            Some(slice)
        }

        fn byte(&mut self) -> Option<u8> {
            self.take(1).map(|b| b[0])
        }

        fn argument(&mut self, info: u8) -> Option<u64> {
            Some(match info {
                0..=23 => info as u64,
                24 => self.byte()? as u64,
                25 => u16::from_be_bytes(self.take(2)?.try_into().ok()?) as u64,
                26 => u32::from_be_bytes(self.take(4)?.try_into().ok()?) as u64,
                27 => u64::from_be_bytes(self.take(8)?.try_into().ok()?),
                _ => return None,
            })
        }

        fn item(&mut self) -> Option<Value> {
            match self.next()? {
                Item::Value(v) => Some(v),
                Item::Break => None,
            }
        }

        fn next(&mut self) -> Option<Item> {
            let initial = self.byte()?;
            let (major, info) = (initial >> 5, initial & 0x1f);
            let value = match (major, info) {
                (0, _) => Value::Number(self.argument(info)?.into()),
                (1, _) => Value::Number(Number::from(-1 - self.argument(info)? as i64)),
                // a byte string is a UTF-16LE string
                (2, _) => {
                    let n = self.argument(info)? as usize;
                    let units: Vec<u16> = self
                        .take(n)?
                        .chunks_exact(2)
                        .map(|c| u16::from_le_bytes([c[0], c[1]]))
                        .collect();
                    Value::String(String::from_utf16_lossy(&units))
                }
                (3, _) => {
                    let n = self.argument(info)? as usize;
                    Value::String(String::from_utf8_lossy(self.take(n)?).into_owned())
                }
                (4, 31) => {
                    let mut items = Vec::new();
                    loop {
                        match self.next()? {
                            Item::Value(v) => items.push(v),
                            Item::Break => break Value::Array(items),
                        }
                    }
                }
                (4, _) => {
                    let n = self.argument(info)?;
                    Value::Array((0..n).map(|_| self.item()).collect::<Option<_>>()?)
                }
                (5, _) => {
                    let n = (info != 31).then(|| self.argument(info)).flatten();
                    let mut map = Map::new();
                    let mut read = 0;
                    loop {
                        if n.is_some_and(|n| read == n) {
                            break;
                        }
                        let key = match self.next()? {
                            Item::Value(Value::String(k)) => k,
                            Item::Break if n.is_none() => break,
                            _ => return None,
                        };
                        map.insert(key, self.item()?);
                        read += 1;
                    }
                    Value::Object(map)
                }
                // the envelope around a map or array
                (6, _) if self.argument(info)? == 24 => {
                    let header = self.byte()?;
                    let n = self.argument(header & 0x1f)? as usize;
                    let end = self.at + n;
                    let value = self.item()?;
                    (self.at == end).then_some(value)?
                }
                (7, 20) => Value::Bool(false),
                (7, 21) => Value::Bool(true),
                (7, 22) | (7, 23) => Value::Null,
                (7, 27) => {
                    let n = f64::from_be_bytes(self.take(8)?.try_into().ok()?);
                    Number::from_f64(n).map_or(Value::Null, Value::Number)
                }
                (7, 31) => return Some(Item::Break),
                _ => return None,
            };
            Some(Item::Value(value))
        }
    }
}
