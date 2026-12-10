//! The runtime's C API, imported from `nativescript.dll` in the package folder, the same functions
//! the WinUI template calls. Every engine package builds a `nativescript.dll` with these exports
//! (classic V8, QuickJS, Hermes), so this one exe hosts any of them: the package decides which DLL
//! sits next to it. `raw-dylib` binds by name at load, with no import library.
use std::ffi::c_char;

#[link(name = "nativescript", kind = "raw-dylib")]
extern "C" {
    #[link_name = "runtime_set_local_folder"]
    fn set_local_folder(path: *const c_char);
    #[link_name = "runtime_init"]
    fn init(app_root: *const c_char) -> i64;
    #[link_name = "runtime_runscript"]
    fn runscript(runtime: i64, script: *const c_char, filename: *const c_char);
    #[link_name = "runtime_pump_timers"]
    fn pump_timers();
    #[link_name = "runtime_get_last_js_error"]
    fn get_last_js_error() -> *mut c_char;
    #[link_name = "runtime_free_js_error"]
    fn free_js_error(ptr: *mut c_char);
}

pub fn runtime_set_local_folder(path: *const c_char) {
    unsafe { set_local_folder(path) }
}

pub fn runtime_init(app_root: *const c_char) -> i64 {
    unsafe { init(app_root) }
}

pub fn runtime_runscript(runtime: i64, script: *const c_char, filename: *const c_char) {
    unsafe { runscript(runtime, script, filename) }
}

pub fn runtime_pump_timers() {
    unsafe { pump_timers() }
}

pub fn runtime_get_last_js_error() -> *mut c_char {
    unsafe { get_last_js_error() }
}

pub fn runtime_free_js_error(ptr: *mut c_char) {
    unsafe { free_js_error(ptr) }
}

// Exports only some builds have, looked up at run time so the exe still loads with every engine:
// the protected-bundle and debug-build functions are newer than some runtime builds.
mod optional {
    use std::ffi::{c_char, CStr};
    use windows::core::{w, PCSTR};
    use windows::Win32::System::LibraryLoader::{GetModuleHandleW, GetProcAddress};

    pub fn find(name: &CStr) -> Option<unsafe extern "system" fn() -> isize> {
        let module = unsafe { GetModuleHandleW(w!("nativescript.dll")) }.ok()?;
        unsafe { GetProcAddress(module, PCSTR(name.as_ptr() as *const u8)) }
    }

    /// Takes a runtime-allocated string and frees it with `free`.
    pub fn take_string(ptr: *mut c_char, free: &CStr) -> Option<String> {
        if ptr.is_null() {
            return None;
        }
        let s = unsafe { CStr::from_ptr(ptr) }.to_string_lossy().into_owned();
        if let Some(f) = find(free) {
            let f: unsafe extern "C" fn(*mut c_char) = unsafe { std::mem::transmute(f) };
            unsafe { f(ptr) };
        }
        Some(s)
    }
}

/// `runtime_set_bundle_key`: the key a sealed `app.nsbundle` was packed with. Call before
/// `runtime_init`, which opens the bundle.
pub fn runtime_set_bundle_key(hex: &str) -> bool {
    let Some(f) = optional::find(c"runtime_set_bundle_key") else { return false };
    let f: unsafe extern "C" fn(*const c_char) -> i32 = unsafe { std::mem::transmute(f) };
    let hex = std::ffi::CString::new(hex).unwrap_or_default();
    unsafe { f(hex.as_ptr()) != 0 }
}

/// `runtime_set_debug_build`: dev-server modules always load. Call before `runtime_init`. False
/// when the runtime predates the export.
pub fn runtime_set_debug_build(debug: bool) -> bool {
    let Some(f) = optional::find(c"runtime_set_debug_build") else { return false };
    let f: unsafe extern "C" fn(i32) = unsafe { std::mem::transmute(f) };
    unsafe { f(debug as i32) };
    true
}

/// A file from the sealed `app.nsbundle` (None when there's no bundle or it isn't in it).
pub fn runtime_read_protected_file(path: &str) -> Option<String> {
    let f = optional::find(c"runtime_read_protected_file")?;
    let f: unsafe extern "C" fn(*const c_char) -> *mut c_char = unsafe { std::mem::transmute(f) };
    let path = std::ffi::CString::new(path).ok()?;
    let ptr = unsafe { f(path.as_ptr()) };
    optional::take_string(ptr, c"runtime_free_protected_string")
}
