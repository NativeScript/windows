//! Xbox builds (`xbox` feature): delay-load the desktop-only DLLs the runtime imports from.
//!
//! user32 (message windows), dwmapi (DwmFlush frame pacing) and dbghelp (stack traces) exist on
//! Xbox but lack some exports, so a static import would fail the whole DLL at load. Delay-loaded,
//! only a code path that calls a missing export fails. Every other DLL the runtime imports exists
//! on Xbox with all its exports (checked on a console).
//!
//! Keep this list to DLLs imported under one name spelling. advapi32 is imported as both
//! `advapi32.dll` and `ADVAPI32.dll` (V8's ETW code); delay-loading it made link.exe pair V8's
//! `EventRegister` thunk with the other spelling's descriptor, and `__delayLoadHelper2` crashed in
//! `runtime_init`.
fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    let xbox = std::env::var_os("CARGO_FEATURE_XBOX").is_some();
    if xbox && std::env::var("CARGO_CFG_TARGET_ENV").as_deref() == Ok("msvc") {
        for dll in ["user32.dll", "dwmapi.dll", "dbghelp.dll"] {
            println!("cargo:rustc-link-arg-cdylib=/DELAYLOAD:{dll}");
        }
        println!("cargo:rustc-link-arg-cdylib=delayimp.lib");
    }
}
