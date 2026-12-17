use anyhow::Result;
use parking_lot::Mutex;
use serde_json::Value as JsonValue;
use std::cell::Cell;
use std::io::Write;
use std::net::{TcpListener, TcpStream};
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::mpsc::{self, Receiver, SyncSender};
use std::sync::Arc;
use std::thread;
use tungstenite::Message;
use v8::inspector::{
    Channel, ChannelImpl, StringBuffer, StringView, V8Inspector, V8InspectorClient,
    V8InspectorClientImpl, V8InspectorClientTrustLevel, V8InspectorSession,
};
use v8::UniquePtr;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DevtoolsServerConfig {
    pub host: String,
    pub port: u16,
}

impl Default for DevtoolsServerConfig {
    fn default() -> Self {
        Self {
            host: "127.0.0.1".to_string(),
            port: 43000,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DevtoolsEndpoint {
    pub websocket_url: String,
    pub frontend_url: String,
}

/// What the embedder adds to V8's inspector. Called on the V8 thread.
pub trait Embedder {
    /// A frontend's command for a domain V8 doesn't implement, also while paused; `false` passes
    /// it on to V8, which answers that it doesn't know it.
    fn dispatch(&self, connection: u64, message: &str, paused: bool) -> bool;
    /// Frontend `connection` left.
    fn closed(&self, connection: u64);
    fn value_subtype<'s>(
        &self,
        scope: &mut v8::PinScope<'s, '_>,
        value: v8::Local<'s, v8::Value>,
    ) -> Option<UniquePtr<StringBuffer>>;
    fn description_for_value_subtype<'s>(
        &self,
        scope: &mut v8::PinScope<'s, '_>,
        value: v8::Local<'s, v8::Value>,
    ) -> Option<UniquePtr<StringBuffer>>;
}

/// Id of the commands the runtime sends the session itself; their answers stay here.
const OWN_COMMAND: i32 = i32::MIN;

/// Frontend connections, numbered from 1 and never reused.
static CONNECTIONS: AtomicU64 = AtomicU64::new(0);

/// From the server thread to the V8 thread, in order.
enum Inbound {
    Opened(u64),
    Message(u64, String),
    Closed(u64),
}

/// V8-thread state the server, its client and its handles share.
struct Shared {
    session_ptr: Arc<AtomicUsize>,
    /// the connected frontend, 0 for none
    connection: Cell<u64>,
    /// the frontend's own `Debugger.setSkipAllPauses`
    skip_all_pauses: Cell<bool>,
    embedder: Option<Rc<dyn Embedder>>,
}

impl Shared {
    fn dispatch_to_v8(&self, message: &str) {
        let ptr = self.session_ptr.load(Ordering::Acquire);
        if ptr != 0 {
            // SAFETY: session_ptr is zeroed in DevtoolsServer::drop before the session is freed,
            // and only the V8 thread dispatches.
            unsafe {
                (*(ptr as *const V8InspectorSession))
                    .dispatch_protocol_message(StringView::from(message.as_bytes()));
            }
        }
    }

    fn handle(&self, item: Inbound, paused: bool) {
        match item {
            Inbound::Opened(connection) => {
                self.connection.set(connection);
                self.skip_all_pauses.set(false);
            }
            Inbound::Closed(connection) => {
                if self.connection.get() == connection {
                    self.connection.set(0);
                }
                if let Some(embedder) = &self.embedder {
                    embedder.closed(connection);
                }
            }
            Inbound::Message(connection, message) => {
                if connection != self.connection.get() {
                    return;
                }
                let method = method_of(&message);
                let v8_method = method.is_none_or(|m| {
                    V8InspectorSession::can_dispatch_method(StringView::from(m.as_bytes()))
                });
                if v8_method {
                    match method {
                        Some("Debugger.setSkipAllPauses") => self.skip_all_pauses.set(
                            serde_json::from_str::<JsonValue>(&message)
                                .is_ok_and(|m| m["params"]["skip"] == true),
                        ),
                        Some("Debugger.enable" | "Debugger.disable") => {
                            self.skip_all_pauses.set(false)
                        }
                        _ => {}
                    }
                } else if self
                    .embedder
                    .as_ref()
                    .is_some_and(|e| e.dispatch(connection, &message, paused))
                {
                    return;
                }
                self.dispatch_to_v8(&message);
            }
        }
    }
}

/// `"method":"Domain.name"` of a CDP message, without parsing all of it.
fn method_of(message: &str) -> Option<&str> {
    let start = message.find("\"method\":\"")? + 10;
    let end = message[start..].find('"')?;
    Some(&message[start..start + end])
}

/// The server's frontend and session, for the embedder. Use on the V8 thread.
#[derive(Clone)]
pub struct DevtoolsHandle {
    shared: Rc<Shared>,
    outbound_tx: SyncSender<String>,
}

impl DevtoolsHandle {
    pub fn connection(&self) -> Option<u64> {
        Some(self.shared.connection.get()).filter(|&c| c != 0)
    }

    /// Sends a message to the connected frontend.
    pub fn send(&self, message: &str) {
        if self.connection().is_some() {
            let _ = self.outbound_tx.try_send(message.to_string());
        }
    }

    /// `None` once the server is gone.
    pub fn with_session<R>(&self, f: impl FnOnce(&V8InspectorSession) -> R) -> Option<R> {
        let ptr = self.shared.session_ptr.load(Ordering::Acquire);
        // SAFETY: as in Shared::dispatch_to_v8.
        (ptr != 0).then(|| f(unsafe { &*(ptr as *const V8InspectorSession) }))
    }

    /// Stops every pause, or with `false` puts back the frontend's own setting.
    pub fn skip_all_pauses(&self, skip: bool) {
        let skip = skip || self.shared.skip_all_pauses.get();
        let message = format!(
            r#"{{"id":{OWN_COMMAND},"method":"Debugger.setSkipAllPauses","params":{{"skip":{skip}}}}}"#
        );
        self.shared.dispatch_to_v8(&message);
    }
}

struct DevtoolsChannel {
    tx: SyncSender<String>,
    forwarder: Option<Arc<dyn Fn(&str) + Send + Sync>>,
}

fn string_buffer_to_string(buf: &StringBuffer) -> String {
    match buf.string() {
        StringView::U8(chars) => String::from_utf8_lossy(&chars).into_owned(),
        StringView::U16(chars) => String::from_utf16_lossy(&chars),
    }
}

fn format_remote_object(arg: &JsonValue, depth: usize) -> String {
    // Avoid deep recursion; increase if you need more detail
    if depth > 2 {
        if let Some(d) = arg.get("description").and_then(|d| d.as_str()) {
            return d.to_string();
        }
        return "[Object]".to_string();
    }

    if arg.is_null() {
        return "null".to_string();
    }

    if let Some(v) = arg.get("value") {
        if v.is_string() {
            return v.as_str().unwrap().to_string();
        } else if v.is_array() {
            let mut items = Vec::new();
            for it in v.as_array().unwrap().iter() {
                if it.is_string() {
                    items.push(it.as_str().unwrap().to_string())
                } else {
                    items.push(it.to_string())
                }
            }
            return format!("[{}]", items.join(", "));
        } else {
            return v.to_string();
        }
    }

    if let Some(desc) = arg.get("description").and_then(|d| d.as_str()) {
        return desc.to_string();
    }

    if let Some(preview) = arg.get("preview") {
        if let Some(items) = preview.get("items").and_then(|i| i.as_array()) {
            let mut elems = Vec::new();
            for it in items.iter() {
                if let Some(vv) = it.get("value") {
                    elems.push(format_remote_object(vv, depth + 1));
                } else if let Some(desc) = it.get("description").and_then(|d| d.as_str()) {
                    elems.push(desc.to_string());
                } else {
                    elems.push(it.to_string());
                }
            }
            return format!("[{}]", elems.join(", "));
        }

        if let Some(props) = preview.get("properties").and_then(|p| p.as_array()) {
            let mut pairs = Vec::new();
            for p in props.iter() {
                let name = p.get("name").and_then(|n| n.as_str()).unwrap_or("?");
                let val = if let Some(vv) = p.get("value") {
                    format_remote_object(vv, depth + 1)
                } else if let Some(dv) = p.get("description").and_then(|d| d.as_str()) {
                    dv.to_string()
                } else {
                    p.to_string()
                };
                pairs.push(format!("{}: {}", name, val));
            }
            return format!("{{{}}}", pairs.join(", "));
        }

        return preview.to_string();
    }

    arg.to_string()
}

fn format_stack_trace(stack: &JsonValue) -> String {
    // stack: { callFrames: [ { functionName, url, lineNumber, columnNumber }, ... ] }
    if let Some(frames) = stack.get("callFrames").and_then(|f| f.as_array()) {
        let mut out = String::new();
        for f in frames.iter() {
            let fn_name = f
                .get("functionName")
                .and_then(|s| s.as_str())
                .unwrap_or("(anonymous)");
            let url = f.get("url").and_then(|s| s.as_str()).unwrap_or("");
            let line = f.get("lineNumber").and_then(|n| n.as_i64()).unwrap_or(0);
            let col = f.get("columnNumber").and_then(|n| n.as_i64()).unwrap_or(0);
            if url.is_empty() {
                out.push_str(&format!("    at {}\n", fn_name));
            } else {
                out.push_str(&format!("    at {} ({}:{}:{})\n", fn_name, url, line, col));
            }
        }
        return out;
    }
    String::new()
}

fn try_format_inspector_message(s: &str) -> Option<String> {
    if let Ok(json) = serde_json::from_str::<JsonValue>(s) {
        if let Some(method) = json.get("method").and_then(|m| m.as_str()) {
            match method {
                "Runtime.consoleAPICalled" => {
                    if let Some(params) = json.get("params") {
                        let typ = params.get("type").and_then(|t| t.as_str()).unwrap_or("log");
                        let mut parts: Vec<String> = Vec::new();
                        if let Some(args) = params.get("args").and_then(|a| a.as_array()) {
                            for arg in args.iter() {
                                parts.push(format_remote_object(arg, 0));
                            }
                        }
                        let mut out =
                            format!("[DEVTOOLS] [{}] {}", typ.to_uppercase(), parts.join(" "));
                        if let Some(stack) = params.get("stackTrace") {
                            out.push_str("\n");
                            out.push_str(&format_stack_trace(stack));
                        }
                        out.push('\n');
                        return Some(out);
                    }
                }
                "Console.messageAdded" => {
                    if let Some(msg) = json.get("params").and_then(|p| p.get("message")) {
                        let level = msg.get("level").and_then(|l| l.as_str()).unwrap_or("info");
                        let text = msg.get("text").and_then(|t| t.as_str()).unwrap_or("");
                        let out = format!("[DEVTOOLS] [{}] {}\n", level.to_uppercase(), text);
                        return Some(out);
                    }
                }
                "Runtime.exceptionThrown" => {
                    if let Some(params) = json.get("params") {
                        if let Some(details) = params.get("exceptionDetails") {
                            let text = details
                                .get("text")
                                .and_then(|t| t.as_str())
                                .unwrap_or("(exception)");
                            let mut out = format!("[DEVTOOLS] [EXCEPTION] {}\n", text);
                            if let Some(stack) = details.get("stackTrace") {
                                out.push_str(&format_stack_trace(stack));
                            }
                            out.push('\n');
                            return Some(out);
                        }
                    }
                }
                _ => {}
            }
        }
    }
    None
}

impl ChannelImpl for DevtoolsChannel {
    fn send_response(&self, call_id: i32, message: UniquePtr<StringBuffer>) {
        if call_id == OWN_COMMAND {
            return;
        }
        if let Some(buf) = message.as_ref() {
            let s = string_buffer_to_string(buf);
            if let Some(fwd) = &self.forwarder {
                if let Some(out) = try_format_inspector_message(&s) {
                    fwd(&out);
                }
            }
            let _ = self.tx.try_send(s);
        }
    }
    fn send_notification(&self, message: UniquePtr<StringBuffer>) {
        if let Some(buf) = message.as_ref() {
            let s = string_buffer_to_string(buf);
            if let Some(fwd) = &self.forwarder {
                if let Some(out) = try_format_inspector_message(&s) {
                    fwd(&out);
                }
            }
            let _ = self.tx.try_send(s);
        }
    }
    fn flush_protocol_notifications(&self) {}
}

struct DevtoolsClient {
    isolate: *mut v8::Isolate,
    context: v8::Global<v8::Context>,
    paused: Arc<AtomicBool>,
    debugger_released: Arc<AtomicBool>,
    inbound_rx: Arc<Mutex<Receiver<Inbound>>>,
    shared: Rc<Shared>,
}

impl V8InspectorClientImpl for DevtoolsClient {
    fn run_message_loop_on_pause(&self, _ctx_group_id: i32) {
        self.paused.store(true, Ordering::Release);
        while self.paused.load(Ordering::Acquire) {
            // Not held while handling: a command may pause again.
            let item = self.inbound_rx.lock().try_recv();
            match item {
                Ok(item) => self.shared.handle(item, true),
                Err(_) => thread::sleep(std::time::Duration::from_millis(5)),
            }
        }
    }

    fn value_subtype<'s>(
        &self,
        scope: &mut v8::PinScope<'s, '_>,
        value: v8::Local<'s, v8::Value>,
    ) -> Option<UniquePtr<StringBuffer>> {
        self.shared.embedder.as_ref()?.value_subtype(scope, value)
    }

    fn description_for_value_subtype<'s>(
        &self,
        scope: &mut v8::PinScope<'s, '_>,
        value: v8::Local<'s, v8::Value>,
    ) -> Option<UniquePtr<StringBuffer>> {
        self.shared
            .embedder
            .as_ref()?
            .description_for_value_subtype(scope, value)
    }

    fn quit_message_loop_on_pause(&self) {
        self.paused.store(false, Ordering::Release);
    }

    // Default context for CDP calls sent without a `contextId`.
    fn ensure_default_context_in_group(&self, _ctx_group_id: i32) -> Option<v8::Local<'_, v8::Context>> {
        // SAFETY: V8 calls this inside its HandleScope; CallbackScope adds none.
        let isolate = unsafe { &mut *self.isolate };
        v8::callback_scope!(unsafe scope, isolate);
        let context = v8::Local::new(scope, &self.context);
        Some(unsafe { std::mem::transmute::<v8::Local<'_, v8::Context>, v8::Local<'_, v8::Context>>(context) })
    }

    // Sent by the frontend once its startup handshake is done.
    fn run_if_waiting_for_debugger(&self, _ctx_group_id: i32) {
        self.debugger_released.store(true, Ordering::Release);
    }
}

pub struct DevtoolsServer {
    endpoint: DevtoolsEndpoint,
    inbound_rx: Arc<Mutex<Receiver<Inbound>>>,
    shared: Rc<Shared>,
    outbound_tx: SyncSender<String>,
    debugger_released: Arc<AtomicBool>,
    // Fields drop in order: the session must drop before its inspector.
    session: Box<V8InspectorSession>,
    _inspector: V8Inspector,
}

impl DevtoolsServer {
    /// Bind a TCP listener, start the background WS server thread, and wire the
    /// V8 inspector to `isolate`/`global_context`.  Must be called from the V8
    /// thread.  Takes a `Global<Context>` so that no active scope is required at
    /// the call site — a short-lived scope is created internally for the
    /// `context_created` registration.
    pub fn attach(
        config: &DevtoolsServerConfig,
        isolate: &mut v8::Isolate,
        global_context: &v8::Global<v8::Context>,
        console_forwarder: Option<Arc<dyn Fn(&str) + Send + Sync>>,
        embedder: Option<Rc<dyn Embedder>>,
    ) -> Result<Self> {
        // Try the configured port first; if it is already in use (e.g. from a
        // previous run that did not shut down cleanly), scan upward for a free
        // one so the runtime does not crash on reconnect.
        let listener = Self::bind_listener(&config.host, config.port)?;
        let addr = listener.local_addr()?;

        let websocket_url = format!("ws://{}/devtools/page/runtime", addr);
        let frontend_url = format!(
            "devtools://devtools/bundled/inspector.html?ws={}/devtools/page/runtime",
            addr
        );

        let (outbound_tx, outbound_rx) = mpsc::sync_channel::<String>(512);
        let (inbound_tx, inbound_rx) = mpsc::channel::<Inbound>();
        let inbound_rx = Arc::new(Mutex::new(inbound_rx));

        let paused = Arc::new(AtomicBool::new(false));
        let debugger_released = Arc::new(AtomicBool::new(false));
        let session_ptr = Arc::new(AtomicUsize::new(0));
        let shared = Rc::new(Shared {
            session_ptr: Arc::clone(&session_ptr),
            connection: Cell::new(0),
            skip_all_pauses: Cell::new(false),
            embedder,
        });

        let client = V8InspectorClient::new(Box::new(DevtoolsClient {
            isolate: isolate as *mut v8::Isolate,
            context: global_context.clone(),
            paused,
            debugger_released: Arc::clone(&debugger_released),
            inbound_rx: Arc::clone(&inbound_rx),
            shared: Rc::clone(&shared),
        }));

        // create() only needs &mut Isolate — no active scope required.
        let inspector = V8Inspector::create(isolate, client);

        // Short-lived scope to localise the Global context for registration.
        {
            let name = b"NativeScript Runtime";
            v8::scope!(scope, isolate);
            let context = v8::Local::new(scope, global_context);
            inspector.context_created(context, 1, StringView::from(&name[..]), StringView::empty());
        }

        let session = Box::new(inspector.connect(
            1,
            Channel::new(Box::new(DevtoolsChannel {
                tx: outbound_tx.clone(),
                forwarder: console_forwarder.clone(),
            })),
            StringView::empty(),
            V8InspectorClientTrustLevel::FullyTrusted,
        ));

        // The session is heap-allocated (Box), so its address is stable after this.
        // Release so any subsequent Acquire load on another thread sees the fully
        // initialized session.
        session_ptr.store(
            session.as_ref() as *const V8InspectorSession as usize,
            Ordering::Release,
        );

        let ws_url = websocket_url.clone();
        thread::Builder::new()
            .name("ns-devtools-server".to_string())
            .spawn(move || run_server(listener, inbound_tx, outbound_rx, ws_url))?;

        Ok(Self {
            endpoint: DevtoolsEndpoint {
                websocket_url,
                frontend_url,
            },
            inbound_rx,
            shared,
            outbound_tx,
            debugger_released,
            session,
            _inspector: inspector,
        })
    }

    /// Try to bind a TCP listener on `host:port`, falling back to up to 10
    /// subsequent ports if the preferred port is already in use.
    fn bind_listener(host: &str, port: u16) -> Result<TcpListener> {
        for offset in 0u16..=10 {
            let p = port.saturating_add(offset);
            match TcpListener::bind(format!("{}:{}", host, p)) {
                Ok(l) => {
                    if offset > 0 {
                        eprintln!(
                            "[devtools] port {} in use, bound to {}:{} instead",
                            port, host, p
                        );
                    }
                    return Ok(l);
                }
                Err(e) if e.kind() == std::io::ErrorKind::AddrInUse => continue,
                Err(e) => return Err(e.into()),
            }
        }
        Err(anyhow::anyhow!(
            "Could not bind devtools listener: ports {}–{} on {} are all in use",
            port,
            port.saturating_add(10),
            host
        ))
    }

    /// Send a pre-formed DevTools protocol message string to connected clients.
    /// Returns an error if sending fails (e.g. channel full or no clients).
    pub fn send(&self, message: &str) -> Result<()> {
        match self.outbound_tx.try_send(message.to_string()) {
            Ok(()) => Ok(()),
            Err(e) => Err(anyhow::anyhow!("failed to send inspector message: {:?}", e)),
        }
    }

    pub fn endpoint(&self) -> &DevtoolsEndpoint {
        &self.endpoint
    }

    pub fn handle(&self) -> DevtoolsHandle {
        DevtoolsHandle {
            shared: Rc::clone(&self.shared),
            outbound_tx: self.outbound_tx.clone(),
        }
    }

    /// Pumps CDP until a frontend attaches, then pauses; `false` on timeout.
    pub fn wait_for_debugger(&mut self, timeout: std::time::Duration) -> bool {
        let deadline = std::time::Instant::now() + timeout;
        loop {
            self.pump_messages();
            if self.debugger_released.load(Ordering::Acquire) {
                break;
            }
            if std::time::Instant::now() >= deadline {
                return false;
            }
            thread::sleep(std::time::Duration::from_millis(5));
        }
        let reason = b"Break on start";
        self.session
            .schedule_pause_on_next_statement(StringView::from(&reason[..]), StringView::empty());
        true
    }

    /// Dispatch any pending CDP messages that arrived from a connected DevTools
    /// client to V8.  Call this periodically from the V8 thread.
    pub fn pump_messages(&mut self) {
        loop {
            // Not held while handling: a command may pause, and the pause loop reads the queue.
            let item = self.inbound_rx.lock().try_recv();
            let Ok(item) = item else { break };
            self.shared.handle(item, false);
        }
    }
}

impl Drop for DevtoolsServer {
    fn drop(&mut self) {
        // Zero before field destructors free the session (LIFO field drop order).
        self.shared.session_ptr.store(0, Ordering::Release);
    }
}

fn run_server(
    listener: TcpListener,
    inbound_tx: mpsc::Sender<Inbound>,
    outbound_rx: Receiver<String>,
    ws_url: String,
) {
    loop {
        let (stream, _addr) = match listener.accept() {
            Ok(s) => s,
            Err(_) => continue,
        };
        handle_connection(stream, &inbound_tx, &outbound_rx, &ws_url);
    }
}

fn handle_connection(
    stream: TcpStream,
    inbound_tx: &mpsc::Sender<Inbound>,
    outbound_rx: &Receiver<String>,
    ws_url: &str,
) {
    // Peek at the request line to route without consuming any bytes.
    // TcpStream::peek() leaves data in the kernel receive buffer so that
    // tungstenite can re-read the full HTTP upgrade request.
    let mut peek_buf = [0u8; 2048];
    let n = match stream.peek(&mut peek_buf) {
        Ok(n) => n,
        Err(_) => return,
    };
    let peek_str = String::from_utf8_lossy(&peek_buf[..n]);
    let path = peek_str
        .split_whitespace()
        .nth(1)
        .unwrap_or("/")
        .to_string();

    if !host_allowed(header_value(&peek_str, "host")) {
        let mut stream = stream;
        let _ = stream.write_all(
            b"HTTP/1.1 403 Forbidden\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
        );
        return;
    }

    if path.starts_with("/json") {
        serve_json(stream, &path, ws_url);
    } else {
        stream.set_nonblocking(false).ok();
        if let Ok(ws) = tungstenite::accept_hdr(stream, check_handshake) {
            let connection = CONNECTIONS.fetch_add(1, Ordering::Relaxed) + 1;
            let _ = inbound_tx.send(Inbound::Opened(connection));
            handle_ws(ws, connection, inbound_tx, outbound_rx);
            let _ = inbound_tx.send(Inbound::Closed(connection));
        }
    }
}

/// Any web page can open a WebSocket to localhost, and an inspector session runs arbitrary
/// code, so the handshake must come from a DevTools frontend or a non-browser client.
fn check_handshake(
    req: &tungstenite::handshake::server::Request,
    resp: tungstenite::handshake::server::Response,
) -> Result<tungstenite::handshake::server::Response, tungstenite::handshake::server::ErrorResponse>
{
    // A header that isn't valid text maps to "", which neither check accepts.
    let header = |name: &str| req.headers().get(name).map(|v| v.to_str().unwrap_or(""));
    if origin_allowed(header("origin")) && host_allowed(header("host")) {
        return Ok(resp);
    }
    let mut err = tungstenite::handshake::server::ErrorResponse::new(Some("Forbidden".into()));
    *err.status_mut() = tungstenite::http::StatusCode::FORBIDDEN;
    Err(err)
}

/// Browsers always send `Origin` on WebSocket handshakes; CDP clients such as VS Code don't.
fn origin_allowed(origin: Option<&str>) -> bool {
    match origin {
        None => true,
        Some(o) => o.starts_with("devtools://") || o.starts_with("chrome-devtools://"),
    }
}

/// Rejects DNS rebinding, where `Host` names the attacker's domain resolved to loopback.
fn host_allowed(host: Option<&str>) -> bool {
    let Some(host) = host else { return true };
    let name = match host.strip_prefix('[') {
        Some(rest) => rest.split(']').next().unwrap_or(""),
        None => host.rsplit_once(':').map_or(host, |(name, _)| name),
    };
    name.eq_ignore_ascii_case("localhost")
        || name.parse::<std::net::IpAddr>().is_ok_and(|ip| ip.is_loopback())
}

fn header_value<'a>(head: &'a str, name: &str) -> Option<&'a str> {
    head.split("\r\n")
        .skip(1)
        .take_while(|line| !line.is_empty())
        .find_map(|line| {
            let (key, value) = line.split_once(':')?;
            key.trim().eq_ignore_ascii_case(name).then(|| value.trim())
        })
}

fn serve_json(mut stream: TcpStream, path: &str, ws_url: &str) {
    let body = if path == "/json/version" {
        build_version_json(ws_url)
    } else {
        build_list_json(ws_url)
    };
    let response = format!(
        "HTTP/1.1 200 OK\r\nContent-Type: application/json; charset=utf-8\r\n\
         Content-Length: {}\r\nConnection: close\r\n\r\n{}",
        body.len(),
        body
    );
    let _ = stream.write_all(response.as_bytes());
}

fn handle_ws(
    mut ws: tungstenite::WebSocket<TcpStream>,
    connection: u64,
    inbound_tx: &mpsc::Sender<Inbound>,
    outbound_rx: &Receiver<String>,
) {
    ws.get_mut().set_nonblocking(true).ok();

    loop {
        // Receive from the DevTools client.
        match ws.read() {
            Ok(Message::Text(text)) => {
                let _ = inbound_tx.send(Inbound::Message(connection, text.to_string()));
            }
            Ok(Message::Close(_)) => break,
            Ok(_) => {}
            Err(tungstenite::Error::Io(ref e)) if e.kind() == std::io::ErrorKind::WouldBlock => {}
            Err(_) => break,
        }

        // Flush outbound messages (V8 → DevTools).
        while let Ok(msg) = outbound_rx.try_recv() {
            if ws.send(Message::Text(msg)).is_err() {
                return;
            }
        }

        thread::sleep(std::time::Duration::from_millis(1));
    }
}

fn build_version_json(ws_url: &str) -> String {
    serde_json::json!({
        "Browser": "NativeScript/1.0",
        "Protocol-Version": "1.3",
        "V8-Version": "15.8",
        "webSocketDebuggerUrl": ws_url
    })
    .to_string()
}

fn build_list_json(ws_url: &str) -> String {
    let http_url = ws_url.replacen("ws://", "http://", 1);
    serde_json::json!([{
        "description": "NativeScript Runtime",
        "devtoolsFrontendUrl": format!(
            "devtools://devtools/bundled/inspector.html?ws={}",
            ws_url.trim_start_matches("ws://")
        ),
        "id": "nativescript-runtime",
        "title": "NativeScript Runtime",
        "type": "node",
        "url": http_url,
        "webSocketDebuggerUrl": ws_url
    }])
    .to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_config() {
        let cfg = DevtoolsServerConfig::default();
        assert_eq!(cfg.host, "127.0.0.1");
        assert_eq!(cfg.port, 43000);
    }

    #[test]
    fn handshake_rejects_web_origins() {
        assert!(origin_allowed(None));
        assert!(origin_allowed(Some("devtools://devtools")));
        assert!(!origin_allowed(Some("https://example.com")));
        assert!(!origin_allowed(Some("null")));
        assert!(!origin_allowed(Some("")));
    }

    #[test]
    fn host_must_be_loopback() {
        assert!(host_allowed(None));
        assert!(host_allowed(Some("127.0.0.1:43000")));
        assert!(host_allowed(Some("localhost:43000")));
        assert!(host_allowed(Some("LOCALHOST")));
        assert!(host_allowed(Some("[::1]:43000")));
        assert!(!host_allowed(Some("evil.example:43000")));
        assert!(!host_allowed(Some("localhost.evil.example")));
        assert!(!host_allowed(Some("")));
    }

    #[test]
    fn header_value_reads_request_headers() {
        let req = "GET /json HTTP/1.1\r\nhost: evil.example\r\nX: y\r\n\r\nbody: no";
        assert_eq!(header_value(req, "Host"), Some("evil.example"));
        assert_eq!(header_value(req, "body"), None);
    }

    #[test]
    fn version_json_is_valid() {
        let ws = "ws://127.0.0.1:43000/devtools/page/runtime";
        let v: serde_json::Value = serde_json::from_str(&build_version_json(ws)).unwrap();
        assert!(v.get("Browser").is_some());
        assert!(v.get("Protocol-Version").is_some());
        assert_eq!(
            v.get("webSocketDebuggerUrl").and_then(|u| u.as_str()),
            Some(ws)
        );
    }

    #[test]
    fn list_json_contains_ws_url() {
        let ws = "ws://127.0.0.1:43000/devtools/page/runtime";
        let v: serde_json::Value = serde_json::from_str(&build_list_json(ws)).unwrap();
        let arr = v.as_array().unwrap();
        assert_eq!(arr.len(), 1);
        assert_eq!(arr[0]["webSocketDebuggerUrl"], ws);
    }

    #[test]
    fn format_console_api_called_simple() {
        let json = serde_json::json!({
            "method": "Runtime.consoleAPICalled",
            "params": {
                "type": "log",
                "args": [ { "type": "string", "value": "hello" } ]
            }
        })
        .to_string();
        let out = try_format_inspector_message(&json).unwrap();
        assert_eq!(out, "[DEVTOOLS] [LOG] hello\n");
    }

    #[test]
    fn format_console_message_added_error() {
        let json = serde_json::json!({
            "method": "Console.messageAdded",
            "params": { "message": { "level": "error", "text": "oops" } }
        })
        .to_string();
        let out = try_format_inspector_message(&json).unwrap();
        assert_eq!(out, "[DEVTOOLS] [ERROR] oops\n");
    }

    #[test]
    fn format_exception_thrown_with_stack() {
        let json = serde_json::json!({
            "method": "Runtime.exceptionThrown",
            "params": {
                "exceptionDetails": {
                    "text": "TypeError: x is not a function",
                    "stackTrace": { "callFrames": [ { "functionName": "foo", "url": "file.js", "lineNumber": 10, "columnNumber": 5 } ] }
                }
            }
        })
        .to_string();
        let out = try_format_inspector_message(&json).unwrap();
        assert!(out.contains("[DEVTOOLS] [EXCEPTION] TypeError"));
        assert!(out.contains("at foo (file.js:10:5)") || out.contains("at foo"));
    }
}
