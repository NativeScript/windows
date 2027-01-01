//! Calls into `dotnet-bridge`, the C# half of .NET interop, and the values passed between them.
//!
//! Nothing here depends on an OS: how .NET starts is the embedder's. It either gives a loader that
//! starts .NET on the first call ([`set_platform`]; Windows, through hostfxr), or runs inside a .NET
//! app that passes the bridge's entry points ([`attach`]; Tizen).

#[cfg(feature = "napi")]
pub mod napi;

use std::ffi::c_void;
use std::sync::atomic::{AtomicBool, AtomicI32, Ordering};
use std::sync::{Mutex, OnceLock};

/// (request, request length, &response, &response length) -> HRESULT
pub type Invoke = unsafe extern "C" fn(*const u8, i32, *mut *mut u8, *mut i32) -> i32;
pub type Free = unsafe extern "C" fn(*mut u8);
/// Called by managed code to run a JS function: (callback id, args, args length, &response,
/// &response length). The response is from [`alloc_response`].
pub type JsCallback = unsafe extern "C" fn(i32, *const u8, i32, *mut *mut u8, *mut i32);
/// Called by the bridge (from the GC finalizer thread) when the managed delegate wrapping a JS
/// function has been collected, so the runtime can drop its reference to the function.
pub type ReleaseJsCallback = unsafe extern "C" fn(i32);

/// The bridge's native functions: `Bridge.EntryPoints` in C#.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct EntryPoints {
    /// UTF-8 JSON both ways
    pub invoke: Invoke,
    /// the tagged binary format both ways
    pub invoke_binary: Invoke,
    pub free: Free,
    pub register_js_callback: unsafe extern "C" fn(JsCallback) -> i32,
    /// Absent in bridges published before JS functions could be passed as delegates.
    pub register_js_callback_release: Option<unsafe extern "C" fn(ReleaseJsCallback) -> i32>,
}

/// What differs between embedders that start .NET themselves.
pub struct Platform {
    /// Starts .NET and loads the bridge. Called once, on the first call into .NET.
    pub load: fn() -> Result<EntryPoints, String>,
    /// The message of a failed HRESULT.
    pub describe_error: fn(i32) -> String,
    pub debug_output: fn(&str),
}

static PLATFORM: OnceLock<&'static Platform> = OnceLock::new();
static BRIDGE: OnceLock<Result<EntryPoints, String>> = OnceLock::new();
static JS_CALLBACK: OnceLock<JsCallback> = OnceLock::new();

/// Ids of JS functions managed code can call.
pub static NEXT_CALLBACK_ID: AtomicI32 = AtomicI32::new(1);

/// The first platform set stays.
pub fn set_platform(platform: &'static Platform) {
    let _ = PLATFORM.set(platform);
}

/// Uses the bridge of the .NET runtime this process already runs in. Call it before anything else
/// here. `false` if a bridge is already in use.
pub fn attach(entry_points: EntryPoints) -> bool {
    let attached = BRIDGE.set(Ok(entry_points)).is_ok();
    if attached {
        register_js_callback();
    }
    attached
}

/// Which function runs when a managed delegate, task or UI-thread hop calls back into JS. The first
/// one set stays.
pub fn set_js_callback(callback: JsCallback) {
    if JS_CALLBACK.set(callback).is_ok() {
        register_js_callback();
    }
}

fn register_js_callback() {
    let (Some(Ok(bridge)), Some(callback)) = (BRIDGE.get(), JS_CALLBACK.get()) else {
        return;
    };
    // SAFETY: the bridge's functions, with the signatures `EntryPoints` gives them
    unsafe {
        (bridge.register_js_callback)(*callback);
        if let Some(register_release) = bridge.register_js_callback_release {
            register_release(queue_js_callback_release);
        }
    }
}

fn bridge() -> Result<&'static EntryPoints, String> {
    if let Some(bridge) = BRIDGE.get() {
        return bridge.as_ref().map_err(Clone::clone);
    }
    let platform = PLATFORM.get().ok_or("DotNet host not available")?;
    let bridge = BRIDGE.get_or_init(platform.load);
    register_js_callback();
    bridge.as_ref().map_err(Clone::clone)
}

fn describe_error(code: i32) -> String {
    match PLATFORM.get() {
        Some(platform) => (platform.describe_error)(code),
        None => format!("error 0x{code:08X}"),
    }
}

fn call<R>(bridge: &EntryPoints, invoke: Invoke, name: &str, request: &[u8], read: impl FnOnce(&[u8]) -> R) -> Result<R, String> {
    let mut response: *mut u8 = std::ptr::null_mut();
    let mut len: i32 = 0;
    // SAFETY: the bridge reads `request` during the call and returns a buffer of `len` bytes
    let code = unsafe { invoke(request.as_ptr(), request.len() as i32, &mut response, &mut len) };
    if code < 0 {
        return Err(format!("DotNetBridge.{name}: {}", describe_error(code)));
    }
    if response.is_null() || len < 0 {
        return Err(format!("DotNetBridge.{name} returned null/empty response"));
    }
    // SAFETY: see above; freed once, after `read`
    let result = read(unsafe { std::slice::from_raw_parts(response, len as usize) });
    unsafe { (bridge.free)(response) };
    Ok(result)
}

/// Calls the managed bridge with a JSON request and returns the JSON response.
pub fn call_json(request: &str) -> Result<String, String> {
    let bridge = bridge()?;
    let result = call(bridge, bridge.invoke, "Invoke", request.as_bytes(), |response| {
        String::from_utf8_lossy(response).into_owned()
    });
    if let Some(platform) = PLATFORM.get() {
        match &result {
            Err(message) => (platform.debug_output)(&format!("[DOTNET] Invoke error: {message}\n")),
            // Very verbose, and only useful to find out why an object has no native pointer.
            Ok(response) if request.contains("GetNativePtrForHandle") && std::env::var_os("NS_DEBUG").is_some() => {
                (platform.debug_output)(&format!("[DOTNET] request: {request}\n[DOTNET] response: {response}\n"))
            }
            Ok(_) => {}
        }
    }
    result
}

/// Calls the managed bridge with a request in the binary format and returns the response's bytes.
pub fn call_binary(request: &[u8]) -> Result<Vec<u8>, String> {
    call_binary_with(request, |response| response.to_vec())
}

/// [`call_binary`] that hands the response to `read` in the bridge's own buffer (freed afterwards)
/// instead of copying it out first.
pub fn call_binary_with<R>(request: &[u8], read: impl FnOnce(&[u8]) -> R) -> Result<R, String> {
    let bridge = bridge()?;
    call(bridge, bridge.invoke_binary, "InvokeBinary", request, read)
}

/// Callback ids whose managed delegate was garbage-collected, queued from the finalizer thread
/// and dropped on the JS thread by [`take_released_js_callbacks`].
static RELEASED_JS_CALLBACKS: Mutex<Vec<i32>> = Mutex::new(Vec::new());
/// Whether `RELEASED_JS_CALLBACKS` may be non-empty (only changed under its lock), so the check
/// made before every bridge call takes no lock when nothing was released.
static RELEASED_JS_CALLBACKS_PENDING: AtomicBool = AtomicBool::new(false);

unsafe extern "C" fn queue_js_callback_release(callback_id: i32) {
    if let Ok(mut ids) = RELEASED_JS_CALLBACKS.lock() {
        ids.push(callback_id);
        RELEASED_JS_CALLBACKS_PENDING.store(true, Ordering::Release);
    }
}

/// Callback ids released since the last call. Called on the JS thread, which owns the functions.
pub fn take_released_js_callbacks() -> Vec<i32> {
    if !RELEASED_JS_CALLBACKS_PENDING.load(Ordering::Acquire) {
        return Vec::new();
    }
    match RELEASED_JS_CALLBACKS.lock() {
        Ok(mut ids) => {
            RELEASED_JS_CALLBACKS_PENDING.store(false, Ordering::Release);
            std::mem::take(&mut *ids)
        }
        _ => Vec::new(),
    }
}

/// A [`JsCallback`] response: managed code frees it with `Marshal.FreeHGlobal`. Null when empty or
/// out of memory.
pub fn alloc_response(bytes: &[u8]) -> *mut u8 {
    #[cfg(windows)]
    unsafe fn alloc(len: usize) -> *mut c_void {
        extern "system" {
            fn LocalAlloc(flags: u32, bytes: usize) -> *mut c_void;
        }
        LocalAlloc(0, len)
    }
    #[cfg(not(windows))]
    unsafe fn alloc(len: usize) -> *mut c_void {
        extern "C" {
            fn malloc(size: usize) -> *mut c_void;
        }
        malloc(len)
    }
    if bytes.is_empty() {
        return std::ptr::null_mut();
    }
    // SAFETY: a new allocation of that size
    unsafe {
        let data = alloc(bytes.len()) as *mut u8;
        if !data.is_null() {
            std::ptr::copy_nonoverlapping(bytes.as_ptr(), data, bytes.len());
        }
        data
    }
}

/// Length-prefixed (u16) string for the bridge's tagged binary wire format.
pub fn write_str16(buf: &mut Vec<u8>, bytes: &[u8]) {
    buf.extend_from_slice(&(bytes.len() as u16).to_le_bytes());
    buf.extend_from_slice(bytes);
}

/// Length-prefixed (u32) string for the bridge's tagged binary wire format.
pub fn write_str32(buf: &mut Vec<u8>, bytes: &[u8]) {
    buf.extend_from_slice(&(bytes.len() as u32).to_le_bytes());
    buf.extend_from_slice(bytes);
}

#[cfg(test)]
mod tests {
    use super::*;

    static REGISTERED: Mutex<Option<JsCallback>> = Mutex::new(None);
    static RELEASE: Mutex<Option<ReleaseJsCallback>> = Mutex::new(None);

    // Echoes the request; "fail" fails.
    unsafe extern "C" fn invoke(request: *const u8, len: i32, response: *mut *mut u8, response_len: *mut i32) -> i32 {
        let request = std::slice::from_raw_parts(request, len as usize);
        if request == b"fail" {
            return 0x80004005u32 as i32;
        }
        *response = alloc_response(request);
        *response_len = len;
        0
    }
    unsafe extern "C" fn free(response: *mut u8) {
        #[cfg(not(windows))]
        {
            extern "C" {
                fn free(data: *mut c_void);
            }
            free(response as *mut c_void)
        }
        #[cfg(windows)]
        let _ = response;
    }
    unsafe extern "C" fn register(callback: JsCallback) -> i32 {
        *REGISTERED.lock().unwrap() = Some(callback);
        0
    }
    unsafe extern "C" fn register_release(release: ReleaseJsCallback) -> i32 {
        *RELEASE.lock().unwrap() = Some(release);
        0
    }
    unsafe extern "C" fn on_callback(_: i32, _: *const u8, _: i32, _: *mut *mut u8, _: *mut i32) {}

    // One test: the bridge is the process's.
    #[test]
    fn attached_bridge() {
        assert_eq!(call_binary(b"x"), Err("DotNet host not available".into()));

        let entry_points = EntryPoints {
            invoke,
            invoke_binary: invoke,
            free,
            register_js_callback: register,
            register_js_callback_release: Some(register_release),
        };
        assert!(attach(entry_points));
        assert!(!attach(entry_points));
        assert!(REGISTERED.lock().unwrap().is_none());
        set_js_callback(on_callback);
        assert!(REGISTERED.lock().unwrap().is_some());

        assert_eq!(call_binary(b"abc").unwrap(), b"abc");
        assert_eq!(call_json("{}").unwrap(), "{}");
        assert_eq!(call_binary(b"fail"), Err("DotNetBridge.InvokeBinary: error 0x80004005".into()));

        let release = RELEASE.lock().unwrap().unwrap();
        unsafe { release(7) };
        assert_eq!(take_released_js_callbacks(), [7]);
        assert!(take_released_js_callbacks().is_empty());
    }
}
