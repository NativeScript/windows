//! `nativescript.dll` C ABI for the Hermes engine: the WinUI 3 .NET host P/Invokes exactly this
//! surface (`runtime_init`, `runtime_runscript`, `runtime_pump_timers`, …), identical to the
//! classic V8 runtime's DLL, so an app swaps `@nativescript/windows` for
//! `@nativescript/windows-hermes` with no code change. Built into the cdylib only under the
//! `host_dll` feature (`build.ps1 -Engine hermes`); the default build still produces the standalone
//! `nativescript-windows.exe`.
//!
//! Same shape as the reference (`windows-quickjs/src/abi.rs`): the engine-neutral work (WinRT
//! init, globals, `Windows` namespace, event-loop turn) lives in `runtime::napi_engine::host_abi`;
//! the three engine-specific pieces (create the env, evaluate a script, drain microtasks) come
//! from `crate::host`.

use std::cell::Cell;
use std::ffi::{c_char, c_int, c_void, CStr, CString};

use napi::Env;
use runtime::napi_engine::{host_abi, module_runner};

use crate::host;

thread_local! {
    /// The Hermes `napi_env` for this thread, captured at `runtime_init`. `runtime_pump_timers`
    /// takes no handle (the classic ABI is stateless there), so the env is kept thread-local for
    /// the pump to reach it.
    static HOST_ENV: Cell<*mut c_void> = const { Cell::new(std::ptr::null_mut()) };
    /// `app_root` from `runtime_init`, which a relative entry-module name resolves against.
    static APP_ROOT: std::cell::RefCell<String> = const { std::cell::RefCell::new(String::new()) };
}

fn host_env() -> Option<*mut c_void> {
    let raw = HOST_ENV.with(|c| c.get());
    (!raw.is_null()).then_some(raw)
}

/// Create the runtime on Hermes and bring WinRT up. Returns a non-zero handle on success (the
/// classic host treats `0` as failure). `app_root` is accepted for ABI parity.
#[no_mangle]
pub extern "C" fn runtime_init(app_root: *const c_char) -> i64 {
    let result = std::panic::catch_unwind(|| unsafe {
        // Populate napi-sys's symbol table from Hermes's `napi_*`, which this module forward-exports
        // to hermes.dll (build.rs's /EXPORT:napi_*=hermes.napi_* linker args, applied to the cdylib
        // as well as the exe). Resolving THIS module rather than the process .exe requires the
        // vendored napi-sys patch (packages/vendor/napi-sys): stock napi-sys queries
        // GetModuleHandleExW(0, NULL) = the .NET host .exe, which exports no napi_*, so every call
        // would abort. The patch's probe follows the forwarders into hermes.dll. Validated by a C#
        // P/Invoke harness (LoadLibrary nativescript.dll → runtime_init → real WinRT round-trip).
        std::mem::forget(napi::sys::setup());

        let app_root = if app_root.is_null() {
            String::new()
        } else {
            CStr::from_ptr(app_root).to_string_lossy().into_owned()
        };

        let raw = host::shared_env_ptr();
        if raw.is_null() {
            return 0;
        }
        let env = Env::from_raw(raw as napi::sys::napi_env);
        if host_abi::initialize_runtime(&env, &app_root).is_err() {
            return 0;
        }
        runtime::napi_engine::event_loop::set_microtask_drain(move || host::drain_microtasks(raw));
        // Before the prelude, whose builtins.js wraps these natives.
        if let Err(e) = module_runner::install(&env, eval_for_modules) {
            runtime::store_last_js_error(format!("[module_runner] {e}"));
        }
        // Engine-specific JS setup that needs the engine's own eval: URL polyfill + runtime prelude
        // (queueMicrotask + NSWinRT.toPromise over the loop keep-alive natives).
        if let Err(e) = host::run_script_checked(raw, ns_windows_common::url_polyfill::POLYFILL) {
            runtime::store_last_js_error(format!("[url_polyfill] {e}"));
        }
        if let Err(e) = host::run_script_checked(raw, ns_windows_common::prelude::PRELUDE) {
            runtime::store_last_js_error(format!("[prelude] {e}"));
        }

        HOST_ENV.with(|c| c.set(raw));
        APP_ROOT.with(|r| *r.borrow_mut() = app_root);
        // A stable non-zero token; per-instance state is process-global (one leaked runtime), so
        // the handle only needs to be truthy and round-trip through the host.
        1
    });
    result.unwrap_or(0)
}

#[no_mangle]
pub extern "C" fn runtime_deinit(_runtime: i64) {
    // The Hermes runtime + env are process-lifetime (leaked, as a real host keeps them); nothing
    // per-call to free. Present for ABI parity with the classic runtime.
    HOST_ENV.with(|c| c.set(std::ptr::null_mut()));
    host_abi::shutdown();
}

#[no_mangle]
pub extern "C" fn runtime_runscript(
    _runtime: i64,
    script: *const c_char,
    filename: *const c_char,
) {
    if script.is_null() {
        return;
    }
    let _ = std::panic::catch_unwind(|| unsafe {
        if let Some(raw) = host_env() {
            let code = CStr::from_ptr(script).to_string_lossy();
            if run_module_entry(raw, filename, &code) {
                return;
            }
            let name = if filename.is_null() { String::new() } else { CStr::from_ptr(filename).to_string_lossy().into_owned() };
            let path = APP_ROOT.with(|r| entry_script_path(&r.borrow(), &name));
            if let Err(e) = crate::run_entry_script(&Env::from_raw(raw as napi::sys::napi_env), &code, &path) {
                eprintln!("[NativeScript] script error: {e}");
                runtime::store_last_js_error(e);
            }
        }
    });
}

/// The path of an entry script the host names by file name (`vendor.js`): in `app/` under the app
/// root, or in the root.
fn entry_script_path(app_root: &str, name: &str) -> String {
    let path = std::path::Path::new(name);
    if path.is_absolute() || app_root.is_empty() {
        return name.to_string();
    }
    let root = std::path::Path::new(app_root);
    [root.join("app").join(path), root.join(path)]
        .into_iter()
        .find(|p| p.is_file())
        .map(|p| p.to_string_lossy().into_owned())
        .unwrap_or_else(|| name.to_string())
}

/// Hermes's script evaluator for the module runner (`runtime::napi_engine::module_runner`).
fn eval_for_modules(env: &Env, code: &str, filename: &str) -> Result<napi::sys::napi_value, ()> {
    crate::eval_named(env, code, filename)
}

/// An ES-module entry (Vite's bundle.mjs) goes through the module runner; its imports resolve
/// relative to its full path. False for a classic script.
unsafe fn run_module_entry(raw: *mut c_void, filename: *const c_char, code: &str) -> bool {
    let filename = if filename.is_null() {
        String::new()
    } else {
        CStr::from_ptr(filename).to_string_lossy().into_owned()
    };
    if !runtime::esm_loader::is_module_entry(&filename, code) {
        return false;
    }
    let env = Env::from_raw(raw as napi::sys::napi_env);
    let started = APP_ROOT.with(|r| module_runner::run_entry(&env, &filename, &r.borrow()));
    if let Err(e) = started {
        runtime::store_last_js_error(format!("[module_runner] {e}"));
    }
    true
}

/// Drive one turn of the event loop (timers, WinRT async completions, microtasks). The WinUI 3
/// host calls this each frame from `CompositionTarget.Rendering`.
#[no_mangle]
pub extern "C" fn runtime_pump_timers() {
    let _ = std::panic::catch_unwind(|| unsafe {
        if let Some(raw) = host_env() {
            let env = Env::from_raw(raw as napi::sys::napi_env);
            let mut drain = || runtime::napi_engine::event_loop::drain_microtasks();
            host_abi::pump_once(&env, &mut drain);
        }
    });
}

/// Forward a host lifecycle event into JS via `globalThis.__nsOnAppEvent(kind, message)`.
#[no_mangle]
pub extern "C" fn runtime_notify_app_event(_runtime: i64, kind: c_int, message: *const c_char) {
    let _ = std::panic::catch_unwind(|| unsafe {
        if let Some(raw) = host_env() {
            let msg = if message.is_null() {
                "null".to_string()
            } else {
                let m = CStr::from_ptr(message).to_string_lossy().replace('`', "\\`");
                format!("`{m}`")
            };
            let code = format!(
                "typeof __nsOnAppEvent==='function' && __nsOnAppEvent({kind}, {msg})"
            );
            let _ = host::run_script_checked(raw, &code);
        }
    });
}

#[no_mangle]
pub extern "C" fn runtime_set_local_folder(path: *const c_char) {
    if path.is_null() {
        return;
    }
    let s = unsafe { CStr::from_ptr(path) }.to_string_lossy().into_owned();
    runtime::set_log_dir(s);
}

/// Supply a custom key (64 hex chars = 32 bytes) for opening a `key_mode == 1` app.nsbundle
/// container. Must be called before `runtime_init`. Returns 1 on success, 0 on malformed input.
#[no_mangle]
pub extern "C" fn runtime_set_bundle_key(key_hex: *const c_char) -> c_int {
    if key_hex.is_null() {
        return 0;
    }
    let hex = unsafe { CStr::from_ptr(key_hex) }.to_string_lossy();
    runtime::source_protect::set_custom_key_hex(hex.as_ref()) as c_int
}

/// Debug hosts (the app's Debug build) always allow dev-server modules, which Vite HMR serves over
/// HTTP; release builds need `security.allowRemoteModules`. The classic runtime derives this from
/// its devtools build. Call before `runtime_runscript`.
#[no_mangle]
pub extern "C" fn runtime_set_debug_build(debug: c_int) {
    runtime::esm_http::set_debug_build(debug != 0);
}

#[no_mangle]
pub extern "C" fn runtime_install_ctrlc_handler(_exit_code: i32) {
    // No-op on the engine hosts: the WinUI 3 process owns Ctrl+C. Present for ABI parity.
}

#[no_mangle]
pub extern "C" fn runtime_has_devtools() -> bool {
    false
}

/// Returns the last JS error (message + stack) or NULL. Caller frees with `runtime_free_js_error`.
#[no_mangle]
pub extern "C" fn runtime_get_last_js_error() -> *mut c_char {
    match runtime::get_last_js_error() {
        Some(s) => CString::new(s)
            .map(|c| c.into_raw())
            .unwrap_or(std::ptr::null_mut()),
        None => std::ptr::null_mut(),
    }
}

#[no_mangle]
pub extern "C" fn runtime_free_js_error(ptr: *mut c_char) {
    if !ptr.is_null() {
        drop(unsafe { CString::from_raw(ptr) });
    }
}

/// Read a JS source file out of the sealed app.nsbundle loaded for this process, if any. NULL
/// means no bundle loaded or the path isn't in it. Free non-NULL results with
/// `runtime_free_protected_string`.
#[no_mangle]
pub extern "C" fn runtime_read_protected_file(virtual_path: *const c_char) -> *mut c_char {
    if virtual_path.is_null() {
        return std::ptr::null_mut();
    }
    let path = unsafe { CStr::from_ptr(virtual_path) }.to_string_lossy();
    match runtime::source_protect::read_text(path.as_ref()) {
        Some(content) => CString::new(content)
            .map(|c| c.into_raw())
            .unwrap_or(std::ptr::null_mut()),
        None => std::ptr::null_mut(),
    }
}

#[no_mangle]
pub extern "C" fn runtime_free_protected_string(ptr: *mut c_char) {
    if !ptr.is_null() {
        drop(unsafe { CString::from_raw(ptr) });
    }
}
