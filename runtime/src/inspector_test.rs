//! `ns:inspector` and `__registerDomainDispatcher` objects behind a real DevTools server and
//! frontend, wired as nativescript's `runtime_devtools_start` wires them.

use std::net::TcpStream;
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use runtime_devtools::{DevtoolsHandle, DevtoolsServer, DevtoolsServerConfig, Embedder};
use serde_json::{json, Value};

use crate::inspector::{self, InspectorHost};
use crate::Runtime;

type Ws = tungstenite::WebSocket<tungstenite::stream::MaybeTlsStream<TcpStream>>;

struct Frontend {
    ws: Ws,
    next: u64,
    seen: Vec<Value>,
}

impl Frontend {
    fn call(&mut self, method: &str, params: Value) -> Value {
        self.next += 1;
        let id = self.next;
        let msg = json!({ "id": id, "method": method, "params": params });
        self.ws.send(tungstenite::Message::text(msg.to_string())).unwrap();
        loop {
            let reply: Value = serde_json::from_str(self.ws.read().unwrap().to_text().unwrap()).unwrap();
            if reply["id"] == id {
                return reply;
            }
            self.seen.push(reply);
        }
    }

    fn evaluate(&mut self, expression: &str) -> Value {
        let r = self.call("Runtime.evaluate", json!({ "expression": expression, "returnByValue": true }));
        r["result"]["result"]["value"].clone()
    }

    fn events(&self, method: &str) -> Vec<Value> {
        self.seen.iter().filter(|m| m["method"] == method).map(|m| m["params"].clone()).collect()
    }
}

fn send(ws: &mut Ws, id: u64, method: &str, params: Value) {
    let msg = json!({ "id": id, "method": method, "params": params });
    ws.send(tungstenite::Message::text(msg.to_string())).unwrap();
}

fn on_pause(ws: &mut Ws, expression: &str) -> Value {
    let mut value = None;
    loop {
        let msg: Value = serde_json::from_str(ws.read().unwrap().to_text().unwrap()).unwrap();
        if msg["method"] == "Debugger.paused" {
            let frame = msg["params"]["callFrames"][0]["callFrameId"].clone();
            send(ws, 90, "Debugger.evaluateOnCallFrame", json!({ "callFrameId": frame, "expression": expression }));
        }
        if msg["id"] == 90 {
            value = Some(msg["result"]["result"]["value"].clone());
            send(ws, 91, "Debugger.resume", json!({}));
        }
        if msg["id"] == 91 {
            return value.unwrap();
        }
    }
}

fn pump_until(server: &mut DevtoolsServer, done: &AtomicBool) {
    let start = std::time::Instant::now();
    while !done.load(Ordering::Acquire) {
        server.pump_messages();
        std::thread::sleep(std::time::Duration::from_millis(2));
        assert!(start.elapsed().as_secs() < 30, "timed out");
    }
    for _ in 0..50 {
        server.pump_messages();
        std::thread::sleep(std::time::Duration::from_millis(2));
    }
}

/// What nativescript's `runtime_devtools_start` installs.
struct Host(DevtoolsHandle);

impl InspectorHost for Host {
    fn connection(&self) -> Option<u64> {
        self.0.connection()
    }

    fn send(&self, message: &str) {
        self.0.send(message);
    }

    fn with_session(&self, f: &mut dyn FnMut(&v8::inspector::V8InspectorSession)) {
        self.0.with_session(f);
    }

    fn skip_all_pauses(&self, skip: bool) {
        self.0.skip_all_pauses(skip);
    }
}

struct Embed;

impl Embedder for Embed {
    fn dispatch(&self, connection: u64, message: &str, paused: bool) -> bool {
        inspector::dispatch(connection, message, paused)
    }

    fn closed(&self, connection: u64) {
        inspector::closed(connection);
    }

    fn value_subtype<'s>(
        &self,
        scope: &mut v8::PinScope<'s, '_>,
        value: v8::Local<'s, v8::Value>,
    ) -> Option<v8::UniquePtr<v8::inspector::StringBuffer>> {
        inspector::value_subtype(scope, value)
    }

    fn description_for_value_subtype<'s>(
        &self,
        scope: &mut v8::PinScope<'s, '_>,
        value: v8::Local<'s, v8::Value>,
    ) -> Option<v8::UniquePtr<v8::inspector::StringBuffer>> {
        inspector::description_for_value_subtype(scope, value)
    }
}

fn eval(rt: &mut Runtime, expression: &str) -> String {
    rt.eval_script_to_string(expression).unwrap_or_else(|| "<no result>".to_string())
}

#[test]
fn ns_inspector_without_devtools() {
    let mut rt = Runtime::new(".");
    assert_eq!(
        eval(
            &mut rt,
            "var ins = require('ns:inspector'); JSON.stringify([ins.sessions().length, ins.isEnabled('X'), typeof ins.captureStackTrace(), typeof ins.monotonicTime(), Object.isFrozen(ins)])"
        ),
        "[0,false,\"undefined\",\"number\",true]"
    );
    assert_eq!(
        eval(&mut rt, "try { ins.provide('Runtime'); 'no' } catch (e) { e.message }"),
        "The Runtime domain is implemented by the runtime"
    );
}

#[test]
fn ns_inspector_domains_and_commands_while_paused() {
    let mut rt = Box::new(Runtime::new("."));
    // as nativescript's runtime_init does: the inspector enters V8 through it
    rt.register_delegate_isolate_ptr();
    let context = rt.global_context().clone();
    let config = DevtoolsServerConfig { host: "127.0.0.1".into(), port: 0 };
    let mut server = DevtoolsServer::attach(&config, rt.isolate_mut(), &context, None, Some(Rc::new(Embed))).unwrap();
    inspector::set_host(Some(Rc::new(Host(server.handle()))));
    let url = server.endpoint().websocket_url.clone();

    eval(
        &mut rt,
        r#"
        const set = Map.prototype.set, splice = Array.prototype.splice;
        Map.prototype.set = Array.prototype.splice = () => { throw new Error('patched'); };
        const ins = require('ns:inspector');
        ins.handle('Thing.get', ({ name }, session, next) => (name === 'pass' ? next() : { value: name.toUpperCase() }));
        Map.prototype.set = set;
        Array.prototype.splice = splice;

        globalThis.ins = ins;
        globalThis.log = [];
        ins.provide('Thing');
        ins.on('enable', 'Thing', (session, params) => {
          log.push(`enable ${JSON.stringify(params)}`);
          session.emit('Thing.hello', { n: 1 });
        });
        ins.on('disable', 'Thing', () => log.push('disable'));
        ins.on('close', (session) => log.push(`close ${session.closed}`));
        ins.handle('Thing.later', async () => ({ late: true }));
        ins.handle('Thing.fail', () => { throw new ins.ProtocolError(-32602, 'bad'); });
        ins.handle('Thing.wrap', (params, session) => ({ remote: session.wrapObject({ a: 1 }, { objectGroup: 'g' }) }));
        ins.handle('Thing.unwrap', ({ objectId }, session) => ({ a: session.unwrapObject(objectId).a }));
        ins.handle('Thing.stack', function named() { return { top: ins.captureStackTrace().callFrames[0].functionName }; });
        ins.handle('Thing.get', (params, session, next) => next(), { order: 'pre' });
        ins.handle('Thing.now', () => ({ now: 'paused' }));
        class View {}
        ins.subtype(View.prototype, 'node', { describe: () => { debugger; return 'View#main'; } });
        globalThis.view = new View();
        globalThis.View = View;
        __registerDomainDispatcher('Legacy', class {
          enable() { return {}; }
          ping() { return { pong: true }; }
          later() { return Promise.resolve({ later: 1 }); }
          event() { __inspectorSendEvent(JSON.stringify({ method: 'Legacy.evt', params: {} })); }
          boom() { throw new Error('boom'); }
        });
        ins.handle('Legacy.ping', (params, session, next) => next());
        "#,
    );

    let done = Arc::new(AtomicBool::new(false));
    let client_done = done.clone();
    let client_url = url.clone();
    let client = std::thread::spawn(move || {
        let mut f = Frontend { ws: tungstenite::connect(client_url).unwrap().0, next: 0, seen: Vec::new() };
        let mut results = Vec::new();
        let mut check = |what: &str, actual: Value, expected: Value| results.push((what.to_owned(), actual, expected));
        f.call("Runtime.enable", json!({}));
        f.call("Debugger.enable", json!({}));
        check("enable is answered", f.call("Thing.enable", json!({ "flag": true }))["result"].clone(), json!({}));
        check("enable listener's event", json!(f.events("Thing.hello")), json!([{ "n": 1 }]));
        check("handler", f.call("Thing.get", json!({ "name": "x" }))["result"].clone(), json!({ "value": "X" }));
        check("next() reaches V8", f.call("Thing.get", json!({ "name": "pass" }))["error"]["code"].clone(), json!(-32601));
        check("async handler", f.call("Thing.later", json!({}))["result"].clone(), json!({ "late": true }));
        check("ProtocolError", f.call("Thing.fail", json!({}))["error"].clone(), json!({ "code": -32602, "message": "bad" }));
        let remote = f.call("Thing.wrap", json!({}))["result"]["remote"].clone();
        check("wrapObject", remote["type"].clone(), json!("object"));
        check("unwrapObject", f.call("Thing.unwrap", json!({ "objectId": remote["objectId"] }))["result"].clone(), json!({ "a": 1 }));
        check("captureStackTrace", f.call("Thing.stack", json!({}))["result"]["top"].clone(), json!("named"));
        let r = f.call("Runtime.evaluate", json!({ "expression": "view" }));
        check("subtype", json!([r["result"]["result"]["subtype"], r["result"]["result"]["description"]]), json!(["node", "View#main"]));
        check("describe never paused", json!(f.events("Debugger.paused").len()), json!(0));
        let r = f.call("Runtime.evaluate", json!({ "expression": "View.prototype" }));
        check("prototype is no instance", r["result"]["result"]["subtype"].clone(), Value::Null);
        check("legacy after next()", f.call("Legacy.ping", json!({}))["result"].clone(), json!({ "pong": true }));
        check("legacy promise", f.call("Legacy.later", json!({}))["result"].clone(), json!({ "later": 1 }));
        check("legacy throws", f.call("Legacy.boom", json!({}))["error"]["message"].clone(), json!("boom"));
        check("legacy undefined result", f.call("Legacy.event", json!({}))["result"].clone(), json!({}));
        check("legacy event", json!(f.events("Legacy.evt").len()), json!(1));
        check("legacy without the method", f.call("Legacy.nope", json!({}))["error"]["code"].clone(), json!(-32601));
        f.call("Legacy.enable", json!({}));
        f.call("Early.enable", json!({}));
        check(
            "enables before provide() count",
            f.evaluate("ins.provide('Legacy'); ins.provide('Early'); [ins.isEnabled('Legacy'), ins.isEnabled('Early'), ins.isEnabled('Other')]"),
            json!([true, true, false]),
        );
        check("unknown domain", f.call("Nobody.thing", json!({}))["error"]["code"].clone(), json!(-32601));
        f.call("Thing.disable", json!({}));
        check("listeners", f.evaluate("log"), json!(["enable {\"flag\":true}", "disable"]));
        check("sessions", f.evaluate("ins.sessions().length"), json!(1));
        send(&mut f.ws, 900, "Runtime.evaluate", json!({ "expression": "debugger; 1" }));
        check("pauses after describe", on_pause(&mut f.ws, "2 + 2"), json!(4));
        f.ws.close(None).unwrap();
        while f.ws.read().is_ok() {}
        client_done.store(true, Ordering::Release);
        results
    });
    pump_until(&mut server, &done);
    let mut failed = false;
    for (what, actual, expected) in client.join().unwrap() {
        if actual != expected {
            eprintln!("FAIL {what}: {actual} != {expected}");
            failed = true;
        }
    }
    assert_eq!(eval(&mut rt, "log.at(-1)"), "close true");

    // a second frontend, with commands while paused
    done.store(false, Ordering::Release);
    let client_done = done.clone();
    let client = std::thread::spawn(move || {
        let mut ws = tungstenite::connect(url).unwrap().0;
        send(&mut ws, 1, "Debugger.enable", json!({}));
        send(&mut ws, 2, "Runtime.evaluate", json!({ "expression": "debugger; 1" }));
        let mut answers = Vec::new();
        loop {
            let msg: Value = serde_json::from_str(ws.read().unwrap().to_text().unwrap()).unwrap();
            if msg["method"] == "Debugger.paused" {
                send(&mut ws, 3, "Thing.now", json!({}));
            }
            if msg["id"] == 3 {
                answers.push(msg["result"]["now"].clone());
                send(&mut ws, 4, "Legacy.ping", json!({}));
            }
            if msg["id"] == 4 {
                answers.push(msg["result"]["pong"].clone());
                send(&mut ws, 5, "Debugger.resume", json!({}));
            }
            if msg["id"] == 2 {
                break;
            }
        }
        send(&mut ws, 6, "Runtime.evaluate", json!({ "expression": "ins.sessions().length", "returnByValue": true }));
        loop {
            let msg: Value = serde_json::from_str(ws.read().unwrap().to_text().unwrap()).unwrap();
            if msg["id"] == 6 {
                answers.push(msg["result"]["result"]["value"].clone());
                break;
            }
        }
        ws.close(None).unwrap();
        while ws.read().is_ok() {}
        client_done.store(true, Ordering::Release);
        answers
    });
    pump_until(&mut server, &done);
    let answers = client.join().unwrap();
    assert_eq!(answers, vec![json!("paused"), json!(true), json!(1)]);
    assert!(!failed);
    inspector::set_host(None);
    drop(server);
    drop(rt);
}
