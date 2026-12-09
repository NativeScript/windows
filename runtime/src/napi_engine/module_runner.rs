//! ES modules for napi engines without a module loader reachable through their shim (QuickJS,
//! Hermes, JSC; Hermes can't parse `import`/`export` at all). Each module is transformed with oxc's
//! `ModuleRunnerTransform` (Vite's ssrTransform) into a function whose imports, exports,
//! `import.meta` and `import()` go through runtime calls, and a JS module runner (`RUNNER`) keeps
//! the registry, links the static graph, then evaluates each module after its dependencies.
//! Exports are getters, hoisted above the imports, so live bindings hold through import cycles.
//!
//! Resolution, source loading (files, the sealed app.nsbundle, HTTP dev-server modules, the
//! `ns:` / `node:` builtins) and error text come from `crate::esm_loader`, as for the V8 engines, so a
//! graph resolves the same way on every engine. The engine supplies only its script evaluator.
//! Only a module with top-level await gets an async wrapper, so a graph without one evaluates
//! synchronously (and `require()` can load it from anywhere). `import()` from a classic script is
//! not supported, since that syntax never reaches the transform.

use std::cell::Cell;

use napi::{sys, CallContext, Env, JsObject, JsUnknown, NapiRaw, NapiValue, Status, ValueType};

use crate::esm_loader;

/// Evaluate `code` as a classic script named `filename` and return its completion value. On
/// failure the engine's exception is left pending.
pub type EvalScript = fn(env: &Env, code: &str, filename: &str) -> Result<sys::napi_value, ()>;

thread_local! {
    static EVAL: Cell<Option<EvalScript>> = const { Cell::new(None) };
}

/// The runner's module body parameters, in the order `RUNNER` passes them.
const WRAPPER_PARAMS: &str = "(__vite_ssr_exports__, __vite_ssr_import_meta__, \
__vite_ssr_import__, __vite_ssr_dynamic_import__, __vite_ssr_exportAll__, __vite_ssr_exportName__) \
{\"use strict\";\n";
const WRAPPER_TAIL: &str = "\n})";

/// A transformed module: the wrapper function's source, the specifiers it imports statically (in
/// source order) and whether it uses top-level await (only then is the wrapper async).
pub struct Transformed {
    pub code: String,
    pub deps: Vec<String>,
    pub has_tla: bool,
}

/// Finds `await`, `for await` and `await using` outside function bodies.
#[derive(Default)]
struct TopLevelAwait(bool);

impl<'a> oxc::ast_visit::Visit<'a> for TopLevelAwait {
    fn visit_await_expression(&mut self, _it: &oxc::ast::ast::AwaitExpression<'a>) {
        self.0 = true;
    }

    fn visit_for_of_statement(&mut self, it: &oxc::ast::ast::ForOfStatement<'a>) {
        if it.r#await {
            self.0 = true;
        } else {
            oxc::ast_visit::walk::walk_for_of_statement(self, it);
        }
    }

    fn visit_variable_declaration(&mut self, it: &oxc::ast::ast::VariableDeclaration<'a>) {
        if it.kind == oxc::ast::ast::VariableDeclarationKind::AwaitUsing {
            self.0 = true;
        } else {
            oxc::ast_visit::walk::walk_variable_declaration(self, it);
        }
    }

    fn visit_function(&mut self, _it: &oxc::ast::ast::Function<'a>, _flags: oxc::syntax::scope::ScopeFlags) {}

    fn visit_arrow_function_expression(&mut self, _it: &oxc::ast::ast::ArrowFunctionExpression<'a>) {}
}

fn line_col(source: &str, offset: usize) -> (usize, usize) {
    let before = &source[..offset.min(source.len())];
    let line = before.matches('\n').count() + 1;
    let col = before.rfind('\n').map_or(before.len(), |i| before.len() - i - 1) + 1;
    (line, col)
}

/// Transform an ES module into the runner's async wrapper. `Err` carries a SyntaxError message
/// with the first error's location.
pub fn transform(source: &str, key: &str) -> Result<Transformed, String> {
    use oxc::allocator::Allocator;
    use oxc::codegen::Codegen;
    use oxc::parser::Parser;
    use oxc::semantic::SemanticBuilder;
    use oxc::span::SourceType;
    use oxc_transformer_plugins::ModuleRunnerTransform;

    let allocator = Allocator::default();
    let parsed = Parser::new(&allocator, source, SourceType::mjs()).parse();
    if let Some(error) = parsed.diagnostics.first() {
        let at = error
            .labels
            .as_ref()
            .first()
            .map(|label| line_col(source, label.offset() as usize));
        return Err(match at {
            Some((line, col)) => format!("{} ({key}:{line}:{col})", error.message),
            None => format!("{} ({key})", error.message),
        });
    }
    let mut program = parsed.program;
    let mut tla = TopLevelAwait::default();
    oxc::ast_visit::Visit::visit_program(&mut tla, &program);
    let order = |spec: &str| {
        parsed
            .module_record
            .requested_modules
            .get(spec)
            .and_then(|uses| uses.iter().map(|u| u.span.start).min())
            .unwrap_or(u32::MAX)
    };
    let scoping = SemanticBuilder::new().build(&program).semantic.into_scoping();
    let (deps, _dynamic) = ModuleRunnerTransform::new().transform(&allocator, &mut program, scoping);
    // The runner evaluates a module's dependencies before its body, so imports are plain calls.
    let body = Codegen::new().build(&program).code.replace("await __vite_ssr_import__(", "__vite_ssr_import__(");
    let mut deps: Vec<String> = deps.into_iter().collect();
    deps.sort_by(|a, b| order(a).cmp(&order(b)).then_with(|| a.cmp(b)));
    let head = if tla.0 { "(async function " } else { "(function " };
    Ok(Transformed { code: format!("{head}{WRAPPER_PARAMS}{body}{WRAPPER_TAIL}"), deps, has_tla: tla.0 })
}

fn arg_string(ctx: &CallContext, index: usize) -> napi::Result<Option<String>> {
    if ctx.length <= index {
        return Ok(None);
    }
    let v = ctx.get::<JsUnknown>(index)?;
    if matches!(v.get_type()?, ValueType::Undefined | ValueType::Null) {
        return Ok(None);
    }
    Ok(Some(v.coerce_to_string()?.into_utf8()?.as_str()?.to_owned()))
}

fn arg_strings(ctx: &CallContext, index: usize) -> napi::Result<Vec<String>> {
    let mut out = Vec::new();
    if ctx.length <= index {
        return Ok(out);
    }
    let list = ctx.get::<JsUnknown>(index)?;
    if !list.is_array()? {
        return Ok(out);
    }
    let list: JsObject = unsafe { list.cast() };
    for i in 0..list.get_array_length()? {
        let item = list.get_element::<JsUnknown>(i)?;
        out.push(item.coerce_to_string()?.into_utf8()?.as_str()?.to_owned());
    }
    Ok(out)
}

/// Throw a real `SyntaxError` (napi8 has no constructor for one) and return the pending marker.
fn throw_syntax_error(env: &Env, message: &str) -> napi::Error {
    let thrown = (|| -> napi::Result<()> {
        let ctor: napi::JsFunction = env.get_global()?.get_named_property("SyntaxError")?;
        let error = ctor.new_instance(&[env.create_string(message)?])?;
        env.throw(error)
    })();
    match thrown {
        Ok(()) => napi::Error::new(Status::PendingException, String::new()),
        Err(_) => napi::Error::from_reason(message.to_string()),
    }
}

/// String coercion of the pending exception, cleared.
fn take_exception(env: &Env) -> String {
    let mut exc: sys::napi_value = std::ptr::null_mut();
    if unsafe { sys::napi_get_and_clear_last_exception(env.raw(), &mut exc) } != sys::Status::napi_ok
        || exc.is_null()
    {
        return "<no exception>".into();
    }
    unsafe { JsUnknown::from_raw_unchecked(env.raw(), exc) }
        .coerce_to_string()
        .and_then(|s| s.into_utf8())
        .and_then(|s| Ok(s.as_str()?.to_owned()))
        .unwrap_or_else(|_| "<unprintable exception>".into())
}

/// `__nsEsmLoad(key, spec, referrer) → { fn, deps, async }`: read, transform and evaluate a
/// module's wrapper. Throws the not-found reason, a SyntaxError, or the engine's own evaluation error.
fn load(ctx: CallContext) -> napi::Result<JsObject> {
    let env = &ctx.env;
    let key = arg_string(&ctx, 0)?.unwrap_or_default();
    let Some(source) = esm_loader::read_source(&key) else {
        let spec = arg_string(&ctx, 1)?.unwrap_or_else(|| key.clone());
        let referrer = arg_string(&ctx, 2)?;
        return Err(napi::Error::from_reason(esm_loader::not_found_message(
            &spec,
            referrer.as_deref(),
            &key,
        )));
    };
    let transformed = transform(&source, &key).map_err(|e| throw_syntax_error(env, &e))?;
    let Some(eval) = EVAL.with(Cell::get) else {
        return Err(napi::Error::from_reason("module runner is not installed"));
    };
    let function = eval(env, &transformed.code, &key)
        .map_err(|()| napi::Error::new(Status::PendingException, String::new()))?;
    let mut deps = env.create_array_with_length(transformed.deps.len())?;
    for (i, dep) in transformed.deps.iter().enumerate() {
        deps.set_element(i as u32, env.create_string(dep)?)?;
    }
    let mut out = env.create_object()?;
    out.set_named_property("fn", unsafe { JsUnknown::from_raw_unchecked(env.raw(), function) })?;
    out.set_named_property("deps", deps)?;
    out.set_named_property("async", env.get_boolean(transformed.has_tla)?)?;
    Ok(out)
}

/// Install the runner's natives and the runner itself, then `ns:module`'s natives over it. Call
/// after `host_abi::initialize_runtime` and before the shared prelude (whose builtins.js registers
/// `ns:module` when `__nsModuleConfigureLoader` exists).
pub fn install(env: &Env, eval: EvalScript) -> napi::Result<()> {
    EVAL.with(|e| e.set(Some(eval)));
    let mut global = env.get_global()?;

    crate::napi_engine::module_natives::install_script_compiler(env, eval)?;

    let load_fn = env.create_function_from_closure("__nsEsmLoad", load)?;
    global.set_named_property("__nsEsmLoad", load_fn)?;

    let resolve = env.create_function_from_closure("__nsEsmResolve", |ctx: CallContext| {
        let spec = arg_string(&ctx, 0)?.unwrap_or_default();
        let referrer = arg_string(&ctx, 1)?;
        ctx.env.create_string(&esm_loader::resolve(&spec, referrer.as_deref()))
    })?;
    global.set_named_property("__nsEsmResolve", resolve)?;

    let prefetch = env.create_function_from_closure("__nsEsmPrefetch", |ctx: CallContext| {
        esm_loader::prefetch(&arg_strings(&ctx, 0)?);
        ctx.env.get_undefined()
    })?;
    global.set_named_property("__nsEsmPrefetch", prefetch)?;

    let volatile = env.create_function_from_closure("__nsEsmIsVolatile", |ctx: CallContext| {
        let key = arg_string(&ctx, 0)?.unwrap_or_default();
        ctx.env.get_boolean(esm_loader::is_volatile(&key))
    })?;
    global.set_named_property("__nsEsmIsVolatile", volatile)?;

    let registry_key = env.create_function_from_closure("__nsEsmRegistryKey", |ctx: CallContext| {
        let url = arg_string(&ctx, 0)?.unwrap_or_default();
        ctx.env.create_string(&esm_loader::registry_key_for(&url))
    })?;
    global.set_named_property("__nsEsmRegistryKey", registry_key)?;

    // Registry keys the runner dropped: forget their load failures and prefetched bodies, and
    // cache-bust the next fetch of each HTTP one.
    let forget = env.create_function_from_closure("__nsEsmForget", |ctx: CallContext| {
        let keys = arg_strings(&ctx, 0)?;
        for key in &keys {
            esm_loader::forget(key);
        }
        let http: Vec<String> = keys.into_iter().filter(|k| esm_loader::is_http(k)).collect();
        esm_loader::mark_keys_for_cache_bust(&http);
        ctx.env.get_undefined()
    })?;
    global.set_named_property("__nsEsmForget", forget)?;

    let report = env.create_function_from_closure("__nsEsmReportError", |ctx: CallContext| {
        let report = arg_string(&ctx, 0)?.unwrap_or_default();
        crate::debug_output(&format!("[NativeScript] Uncaught error evaluating module: {report}\n"));
        crate::store_last_js_error(report);
        ctx.env.get_undefined()
    })?;
    global.set_named_property("__nsEsmReportError", report)?;

    let configure = env.create_function_from_closure("__nsModuleConfigureLoader", |ctx: CallContext| {
        let json = arg_string(&ctx, 0)?.unwrap_or_default();
        esm_loader::configure_loader(&json).map_err(napi::Error::from_reason)?;
        ctx.env.get_undefined()
    })?;
    global.set_named_property("__nsModuleConfigureLoader", configure)?;

    let boot_complete = env.create_function_from_closure("__nsModuleSetDevBootComplete", |ctx: CallContext| {
        esm_loader::set_dev_boot_complete(ctx.get::<JsUnknown>(0)?.coerce_to_bool()?.get_value()?);
        ctx.env.get_undefined()
    })?;
    global.set_named_property("__nsModuleSetDevBootComplete", boot_complete)?;

    eval(env, RUNNER, "<module-runner>").map_err(|()| {
        napi::Error::from_reason(format!("module runner failed to install: {}", take_exception(env)))
    })?;
    Ok(())
}

/// Run the entry module the host passes to `runtime_runscript` (`filename`, absolute or relative
/// to the app root). Failures are reported through `__nsEsmReportError` when the graph settles.
pub fn run_entry(env: &Env, filename: &str, app_root: &str) -> napi::Result<()> {
    let key = esm_loader::entry_key(filename, app_root);
    let global = env.get_global()?;
    let runner: JsObject = global.get_named_property("__nsEsmRunner")?;
    let run_entry: napi::JsFunction = runner.get_named_property("runEntry")?;
    run_entry.call(Some(&runner), &[env.create_string(&key)?])?;
    Ok(())
}

/// The module runner. Engine-conservative like the prelude (function expressions, no syntax the
/// transform would have to lower), since it's evaluated as a classic script on every engine.
pub const RUNNER: &str = r#"
(function (g) {
  'use strict';
  if (typeof g.__nsEsmLoad !== 'function' || g.__nsEsmRunner) { return; }

  var load = g.__nsEsmLoad;
  var resolve = g.__nsEsmResolve;
  var prefetch = g.__nsEsmPrefetch;
  var isVolatile = g.__nsEsmIsVolatile;
  var registryKey = g.__nsEsmRegistryKey;
  var forget = g.__nsEsmForget;
  var report = g.__nsEsmReportError;

  // Registry key -> { key, exports, fn, async, specs, deps, status, promise, error }. `deps` maps
  // each static import specifier to its record once the module is linked; `status` is 'linked',
  // 'evaluating', 'evaluated' or 'errored'.
  var registry = new Map();

  function newNamespace() {
    var ns = Object.create(null);
    Object.defineProperty(ns, Symbol.toStringTag, { value: 'Module' });
    return ns;
  }

  // `import.meta`: `url` (a file:/// URL, as bundlers' `new URL(x, import.meta.url)` expect),
  // `filename` and `dirname`. A served module's identity is its URL alone.
  function importMeta(key) {
    if (/^(https?:\/\/|ns:|node:)/.test(key)) { return { url: key }; }
    var path = key.indexOf('\\\\?\\') === 0 ? key.slice(4) : key;
    var sep = Math.max(path.lastIndexOf('\\'), path.lastIndexOf('/'));
    return {
      url: 'file:///' + path.replace(/\\/g, '/'),
      filename: path,
      dirname: sep < 0 ? '' : path.slice(0, sep)
    };
  }

  function defineExport(exports, name, getter) {
    Object.defineProperty(exports, name, { enumerable: true, configurable: true, get: getter });
  }

  // `export * from`: every name but `default` and the ones the module declares itself.
  function exportAll(exports, source) {
    for (var name in source) {
      if (name !== 'default' && name !== '__esModule' && !(name in exports)) {
        defineExport(exports, name, (function (n) { return function () { return source[n]; }; })(name));
      }
    }
  }

  function describe(e) {
    var text = String(e);
    var stack = e && e.stack ? String(e.stack) : '';
    if (!stack) { return text; }
    return stack.indexOf(text) >= 0 ? stack : text + '\n' + stack;
  }

  function evict(key) {
    var removed = registry.delete(key);
    forget([key]);
    return removed;
  }

  // Load `key` and its static imports, transitively, without evaluating anything. A load failure
  // throws; the modules loaded so far stay registered and the next import retries the rest.
  function link(key, spec, referrer, visiting) {
    var record = registry.get(key);
    if (!record) {
      var loaded = load(key, spec, referrer);
      record = { key: key, exports: newNamespace(), fn: loaded.fn, async: !!loaded.async, specs: loaded.deps,
                 deps: null, status: 'linked', promise: null, error: undefined };
      registry.set(key, record);
    }
    if (record.deps || visiting.indexOf(key) >= 0) { return record; }
    visiting.push(key);
    var keys = [];
    var missing = [];
    for (var i = 0; i < record.specs.length; i++) {
      keys.push(resolve(record.specs[i], key));
      if (!registry.has(keys[i]) && missing.indexOf(keys[i]) < 0) { missing.push(keys[i]); }
    }
    // Fetch the dependencies served over HTTP concurrently before loading them in turn.
    if (missing.length > 1) { prefetch(missing); }
    var deps = Object.create(null);
    for (var j = 0; j < keys.length; j++) {
      deps[record.specs[j]] = link(keys[j], record.specs[j], key, visiting);
    }
    record.deps = deps;
    return record;
  }

  function hasTopLevelAwait(record, seen) {
    if (seen.indexOf(record) >= 0) { return false; }
    seen.push(record);
    if (record.async) { return true; }
    for (var i = 0; i < record.specs.length; i++) {
      if (hasTopLevelAwait(record.deps[record.specs[i]], seen)) { return true; }
    }
    return false;
  }

  function runBody(record) {
    var exports = record.exports;
    return record.fn.call(
      undefined,
      exports,
      importMeta(record.key),
      function (s) { return record.deps[s] ? record.deps[s].exports : undefined; },
      function (s) { return dynamicImport(s, record.key); },
      function (source) { exportAll(exports, source); },
      function (name, getter) { defineExport(exports, name, getter); }
    );
  }

  // Evaluate a linked module after its dependencies, in import order. Returns undefined once it has
  // run synchronously, or a promise while it or a dependency waits on top-level await. Re-entered
  // through an import cycle, a module's partially evaluated exports stand in.
  function evaluate(record) {
    if (record.status === 'evaluated') { return undefined; }
    if (record.status === 'errored') { throw record.error; }
    if (record.status === 'evaluating') { return record.promise || undefined; }
    record.status = 'evaluating';
    var waits = [];
    try {
      for (var i = 0; i < record.specs.length; i++) {
        var pending = evaluate(record.deps[record.specs[i]]);
        if (pending) { waits.push(pending); }
      }
      if (!waits.length && !record.async) {
        runBody(record);
        record.status = 'evaluated';
        return undefined;
      }
    } catch (e) {
      record.status = 'errored';
      record.error = e;
      throw e;
    }
    record.promise = Promise.all(waits).then(function () { return runBody(record); }).then(function () {
      record.status = 'evaluated';
    }, function (e) {
      record.status = 'errored';
      record.error = e;
      throw e;
    });
    return record.promise;
  }

  // `import()`: settles with the namespace once the graph (including any top-level await) has
  // evaluated, or rejects with the real error.
  function dynamicImport(spec, referrer) {
    try {
      var key = resolve(spec, referrer);
      // Volatile URLs (configureLoader) are re-fetched on every import.
      if (isVolatile(key)) { evict(key); }
      var record = link(key, spec, referrer, []);
      var pending = evaluate(record);
      return pending ? pending.then(function () { return record.exports; }) : Promise.resolve(record.exports);
    } catch (e) {
      return Promise.reject(e);
    }
  }

  // `require()` of an ES module: the exports once the graph has evaluated synchronously, the
  // evaluation promise while it settles, or 'async' (linked, nothing evaluated) for a graph with
  // top-level await unless `allowAsync`.
  function requireModule(spec, allowAsync) {
    var record = link(resolve(spec, null), spec, null, []);
    if (record.status === 'errored') { throw record.error; }
    if (!allowAsync && hasTopLevelAwait(record, [])) { return 'async'; }
    return evaluate(record) || record.exports;
  }

  // The exports of a module that may still be evaluating (createPumpingRequire's 'return-pending').
  function namespaceOf(spec) {
    var record = registry.get(resolve(spec, null));
    return record ? record.exports : undefined;
  }

  function runEntry(key) {
    var promise;
    try {
      promise = evaluate(link(key, key, null, [])) || Promise.resolve();
    } catch (e) {
      promise = Promise.reject(e);
    }
    return promise.then(null, function (e) { report(describe(e)); });
  }

  // `ns:module`'s `invalidateModules(urls)`: registry eviction plus a one-shot cache-bust nonce on
  // each evicted URL's next fetch. Importers already linked keep the old exports; the HMR client
  // re-imports the graph above them.
  g.__nsModuleInvalidate = function (urls) {
    if (!Array.isArray(urls)) { throw new TypeError('invalidateModules expects an array of URL strings'); }
    var keys = [];
    for (var i = 0; i < urls.length; i++) {
      if (typeof urls[i] !== 'string') { throw new TypeError('invalidateModules: urls[' + i + '] must be a string'); }
      var key = registryKey(urls[i]);
      if (key && keys.indexOf(key) < 0) { keys.push(key); }
    }
    var removed = 0;
    for (var j = 0; j < keys.length; j++) {
      if (registry.delete(keys[j])) { removed++; }
    }
    forget(keys);
    return removed;
  };

  // `ns:module`'s `getLoadedModuleUrls()`: the URL-keyed (served) modules currently registered.
  g.__nsModuleLoadedUrls = function () {
    var urls = [];
    registry.forEach(function (record, key) {
      if (key.indexOf('://') >= 0) { urls.push(key); }
    });
    return urls.sort();
  };

  Object.defineProperty(g, '__nsEsmRunner', {
    value: Object.freeze({
      runEntry: runEntry,
      importModule: dynamicImport,
      requireModule: requireModule,
      namespaceOf: namespaceOf,
      evict: function (spec) { return evict(resolve(spec, null)); }
    }),
    configurable: true
  });
})(globalThis);
'module-runner-ok'
"#;

#[cfg(test)]
mod tests {
    use super::transform;

    #[test]
    fn exports_are_getters_hoisted_above_imports() {
        let out = transform(
            "import './z.mjs';\nimport d, { a } from './dep.mjs';\nexport let n = a;\nexport default d;\nexport * from './star.mjs';",
            "C:/app/main.mjs",
        )
        .unwrap();
        assert_eq!(out.deps, vec!["./z.mjs".to_string(), "./dep.mjs".to_string(), "./star.mjs".to_string()]);
        assert!(!out.has_tla);
        assert!(out.code.starts_with("(function (__vite_ssr_exports__"), "{}", out.code);
        let getter = out.code.find("Object.defineProperty(__vite_ssr_exports__, \"n\"").unwrap();
        let import = out.code.find("__vite_ssr_import__(\"./dep.mjs\"").unwrap();
        assert!(getter < import, "{}", out.code);
        assert!(!out.code.contains("await"), "{}", out.code);
        assert!(out.code.contains("__vite_ssr_exportAll__("), "{}", out.code);
    }

    #[test]
    fn only_top_level_await_makes_the_wrapper_async() {
        for source in ["await 1;", "for await (const x of []) {}", "await using x = null;", "if (a) { await b; }", "class C { [await k]() {} }"] {
            let out = transform(source, "k").unwrap();
            assert!(out.has_tla && out.code.starts_with("(async function "), "{source}");
        }
        for source in ["async function f() { await 1; }", "const g = async () => { for await (const x of []) {} };", "const o = { async m() { await 1; } };"] {
            let out = transform(source, "k").unwrap();
            assert!(!out.has_tla && out.code.starts_with("(function "), "{source}");
        }
    }

    #[test]
    fn import_meta_and_dynamic_import_go_through_the_runner() {
        let out = transform("const u = import.meta.url; const m = () => import('./lazy.mjs');", "k").unwrap();
        assert!(out.code.contains("__vite_ssr_import_meta__.url"), "{}", out.code);
        assert!(out.code.contains("__vite_ssr_dynamic_import__(\"./lazy.mjs\")"), "{}", out.code);
        assert!(out.deps.is_empty());
    }

    #[test]
    fn syntax_errors_name_the_module_and_location() {
        let err = transform("export const ok = 1;\nexport const = 2;", "C:/app/bad.mjs").err().unwrap();
        assert!(err.contains("(C:/app/bad.mjs:2:"), "{err}");
    }
}
