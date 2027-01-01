/// BCL / arbitrary .NET hosting via the .NET hostfxr API.
///
/// On the first call into .NET the runtime locates hostfxr.dll, initialises a CLR context from the
/// bridge project's runtimeconfig.json, loads DotNetBridge.dll, and binds its entry points.
/// The calls themselves are in the `dotnet-interop` crate.
use std::ffi::c_void;
use std::path::PathBuf;
use std::sync::OnceLock;

use dotnet_interop::{EntryPoints, Platform};
use windows::core::{HRESULT, PCSTR, PCWSTR};
use windows::Win32::System::LibraryLoader::{GetModuleHandleW, GetProcAddress, LoadLibraryW};

/// Mode for initializing .NET host. Controlled by `NS_DOTNET_MODE` env var.
#[derive(PartialEq, Eq)]
pub(crate) enum DotnetMode {
    Auto,
    InProc,
    OutProc,
    Disabled,
}

pub(crate) fn get_dotnet_mode() -> DotnetMode {
    // CoreCLR needs a JIT: where V8 must run jitless (Xbox, Arbitrary Code Guard) .NET can't load.
    if crate::jit_policy::jitless_required() {
        return DotnetMode::Disabled;
    }
    match std::env::var("NS_DOTNET_MODE") {
        Ok(s) => match s.to_ascii_lowercase().as_str() {
            "inproc" => DotnetMode::InProc,
            "outproc" => DotnetMode::OutProc,
            "disabled" | "none" | "0" => DotnetMode::Disabled,
            _ => DotnetMode::Auto,
        },
        Err(_) => DotnetMode::Auto,
    }
}

type FnInitForRuntimeConfig = unsafe extern "C" fn(
    runtime_config_path: *const u16,
    parameters: *const c_void,
    host_context_handle: *mut *mut c_void,
) -> i32;

type FnGetRuntimeDelegate = unsafe extern "C" fn(
    host_context_handle: *mut c_void,
    delegate_type: i32,
    delegate: *mut *mut c_void,
) -> i32;

type FnClose = unsafe extern "C" fn(host_context_handle: *mut c_void) -> i32;

type FnLoadAsmAndGetFnPtr = unsafe extern "C" fn(
    assembly_path: *const u16,
    type_name: *const u16,
    method_name: *const u16,
    delegate_type_name: *const u16,
    reserved: *const c_void,
    delegate: *mut *mut c_void,
) -> i32;

static DOTNET_APP_ROOT: OnceLock<String> = OnceLock::new();

pub(crate) fn set_app_root(app_root: &str) {
    init();
    let _ = DOTNET_APP_ROOT.get_or_init(|| app_root.to_string());
}

static PLATFORM: Platform = Platform {
    load: load_bridge,
    describe_error: |code| crate::error::format_hresult_message(HRESULT(code)),
    debug_output: crate::debug_output,
};

/// Has to run before anything calls into .NET.
pub(crate) fn init() {
    dotnet_interop::set_platform(&PLATFORM);
}

fn to_wide_null(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

fn find_hostfxr() -> Option<PathBuf> {
    if let Ok(root) = std::env::var("DOTNET_ROOT") {
        if let Some(p) = scan_fxr_dir(&PathBuf::from(root).join("host").join("fxr")) {
            return Some(p);
        }
    }
    for base in [
        r"C:\Program Files\dotnet\host\fxr",
        r"C:\Program Files (x86)\dotnet\host\fxr",
    ] {
        if let Some(p) = scan_fxr_dir(&PathBuf::from(base)) {
            return Some(p);
        }
    }
    if let Ok(home) = std::env::var("USERPROFILE") {
        let p = PathBuf::from(home).join(".dotnet").join("host").join("fxr");
        if let Some(found) = scan_fxr_dir(&p) {
            return Some(found);
        }
    }
    None
}

fn parse_version(s: &str) -> (u64, u64, u64) {
    let mut parts = s.splitn(3, '.');
    let major = parts.next().and_then(|p| p.parse().ok()).unwrap_or(0);
    let minor = parts.next().and_then(|p| p.parse().ok()).unwrap_or(0);
    let patch = parts.next().and_then(|p| p.parse().ok()).unwrap_or(0);
    (major, minor, patch)
}

fn scan_fxr_dir(dir: &PathBuf) -> Option<PathBuf> {
    let mut versions: Vec<PathBuf> = std::fs::read_dir(dir)
        .ok()?
        .flatten()
        .filter(|e| e.file_type().map(|t| t.is_dir()).unwrap_or(false))
        .map(|e| e.path())
        .collect();

    // Sort descending by numeric version so "10.x" sorts above "8.x".
    versions.sort_by(|a, b| {
        let av = parse_version(a.file_name().and_then(|n| n.to_str()).unwrap_or(""));
        let bv = parse_version(b.file_name().and_then(|n| n.to_str()).unwrap_or(""));
        bv.cmp(&av)
    });

    versions.into_iter().find_map(|v| {
        let candidate = v.join("hostfxr.dll");
        candidate.exists().then_some(candidate)
    })
}

fn build_host(bridge_dll: &str, runtime_config: &str) -> Result<EntryPoints, String> {
    // Prefer the hostfxr.dll that is already loaded into this process (e.g. when the
    // host is itself a .NET application such as the UWP toolbox).  Using a different
    // major-version hostfxr inside an already-hosted runtime causes InvalidArgFailure.
    let hostfxr_wide = to_wide_null("hostfxr.dll");
    let hostfxr = unsafe { GetModuleHandleW(PCWSTR(hostfxr_wide.as_ptr())).ok() }
        .map(|h| Ok(h))
        .unwrap_or_else(|| {
            let path = find_hostfxr()
                .ok_or_else(|| "hostfxr.dll not found — is .NET 6+ installed?".to_string())?;
            let wide = to_wide_null(&path.to_string_lossy());
            unsafe { LoadLibraryW(PCWSTR(wide.as_ptr())) }
                .map_err(|e| format!("LoadLibraryW(hostfxr.dll): {e}"))
        })?;

    macro_rules! resolve {
        ($sym:literal, $ty:ty) => {{
            let name = concat!($sym, "\0");
            let ptr = unsafe { GetProcAddress(hostfxr, PCSTR(name.as_ptr())) }
                .ok_or_else(|| format!("GetProcAddress({}) failed", $sym))?;
            unsafe { std::mem::transmute::<_, $ty>(ptr) }
        }};
    }

    let fn_init: FnInitForRuntimeConfig = resolve!(
        "hostfxr_initialize_for_runtime_config",
        FnInitForRuntimeConfig
    );
    let fn_get_delegate: FnGetRuntimeDelegate =
        resolve!("hostfxr_get_runtime_delegate", FnGetRuntimeDelegate);
    let _fn_close: FnClose = resolve!("hostfxr_close", FnClose);

    let config_wide = to_wide_null(runtime_config);
    let mut ctx: *mut c_void = std::ptr::null_mut();
    let hr = unsafe { fn_init(config_wide.as_ptr(), std::ptr::null(), &mut ctx) };
    if hr < 0 {
        let h = HRESULT(hr);
        let os_msg = crate::error::format_hresult_message(h);
        return Err(format!("hostfxr_initialize_for_runtime_config: {}", os_msg));
    }

    let mut load_fn_ptr: *mut c_void = std::ptr::null_mut();
    let hr = unsafe { fn_get_delegate(ctx, 5, &mut load_fn_ptr) };
    if hr < 0 {
        let h = HRESULT(hr);
        let os_msg = crate::error::format_hresult_message(h);
        return Err(format!("hostfxr_get_runtime_delegate: {}", os_msg));
    }
    let load_asm: FnLoadAsmAndGetFnPtr = unsafe { std::mem::transmute(load_fn_ptr) };

    let dll_wide = to_wide_null(bridge_dll);
    let type_wide = to_wide_null("NativeScriptBridge.Bridge, DotNetBridge");

    // Sentinel defined by the .NET hosting API for [UnmanagedCallersOnly] methods.
    // Must be (const char_t*)-1, NOT null.  Passing null selects the typed-delegate
    // path which requires a matching C# delegate type and returns E_INVALIDARG for
    // [UnmanagedCallersOnly] methods.
    let unmanaged_callers_only: *const u16 = usize::MAX as *const u16;

    let bind = |method: &str| -> Result<*mut c_void, String> {
        let method_wide = to_wide_null(method);
        let mut fn_out: *mut c_void = std::ptr::null_mut();
        let hr = unsafe {
            load_asm(
                dll_wide.as_ptr(),
                type_wide.as_ptr(),
                method_wide.as_ptr(),
                unmanaged_callers_only,
                std::ptr::null(),
                &mut fn_out,
            )
        };
        if hr < 0 {
            let h = HRESULT(hr);
            let os_msg = crate::error::format_hresult_message(h);
            return Err(format!(
                "load_assembly_and_get_function_pointer({method}): {}",
                os_msg
            ));
        }
        if fn_out.is_null() {
            return Err(format!(
                "load_assembly_and_get_function_pointer({method}): returned null"
            ));
        }
        Ok(fn_out)
    };

    // SAFETY: the bridge's [UnmanagedCallersOnly] methods, with the signatures `EntryPoints` gives them
    unsafe {
        Ok(EntryPoints {
            invoke: std::mem::transmute(bind("Invoke")?),
            invoke_binary: std::mem::transmute(bind("InvokeBinary")?),
            free: std::mem::transmute(bind("Free")?),
            register_js_callback: std::mem::transmute(bind("RegisterJsCallback")?),
            register_js_callback_release: bind("RegisterJsCallbackRelease").ok().map(|p| std::mem::transmute(p)),
        })
    }
}

// Search for the bridge DLL + runtimeconfig in a set of common locations.
fn find_bridge_and_config(app_root: &str) -> Option<(PathBuf, PathBuf)> {
    let root = PathBuf::from(app_root);

    // Prefer the explicit bridge publish folder where dotnet-tool writes its outputs.
    let mut candidates = vec![
        root.join("dotnet-bridge").join("publish"),
        root.join("dotnet-bridge"),
        root.join("publish").join("dotnet-bridge"),
        root.join("bin"),
        root.clone(),
    ];

    // Add the bridge folder at repo root (useful when running from template)
    if let Some(parent) = root.parent() {
        candidates.push(parent.join("dotnet-bridge").join("publish"));
    }

    // Depth-limited DFS to avoid scanning large trees.
    for base in candidates.into_iter() {
        if !base.exists() {
            continue;
        }
        let mut stack = vec![(base.clone(), 0usize)];
        while let Some((dir, depth)) = stack.pop() {
            if depth > 6 {
                continue;
            }
            if !dir.is_dir() {
                continue;
            }

            let dll = dir.join("DotNetBridge.dll");
            let cfg = dir.join("DotNetBridge.runtimeconfig.json");
            if dll.exists() && cfg.exists() {
                return Some((dll, cfg));
            }

            if let Ok(entries) = std::fs::read_dir(&dir) {
                for e in entries.flatten() {
                    let p = e.path();
                    if p.is_dir() {
                        stack.push((p, depth + 1));
                    }
                }
            }
        }
    }
    None
}

fn load_bridge() -> Result<EntryPoints, String> {
    // A napi engine has set its own in `napi_engine::dotnet::install_dotnet`, which stays.
    #[cfg(feature = "classic")]
    dotnet_interop::set_js_callback(crate::global_fns::invoke_dotnet_js_callback);

    // Respect NS_DOTNET_MODE so embedders can disable or choose out-of-proc.
    if get_dotnet_mode() == DotnetMode::Disabled {
        return Err("DotNet disabled via NS_DOTNET_MODE".to_string());
    }
    let app_root = DOTNET_APP_ROOT.get().map(|s| s.as_str()).unwrap_or(".");
    match find_bridge_and_config(app_root) {
        Some((bridge, config)) => build_host(&bridge.to_string_lossy(), &config.to_string_lossy()),
        None => Err(format!(
            "DotNetBridge.dll and/or runtimeconfig not found under {app_root} — run `dotnet publish` in dotnet-bridge/"
        )),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::env;
    use std::fs::{create_dir_all, File};
    use std::io::Write;
    use std::time::{SystemTime, UNIX_EPOCH};

    fn make_temp_dir() -> std::path::PathBuf {
        let mut base = env::temp_dir();
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        base.push(format!("ns_dotnet_test_{}", nanos));
        base
    }

    #[test]
    fn find_bridge_in_publish() {
        let dir = make_temp_dir();
        let pubdir = dir.join("dotnet-bridge").join("publish");
        create_dir_all(&pubdir).unwrap();
        let dll = pubdir.join("DotNetBridge.dll");
        let cfg = pubdir.join("DotNetBridge.runtimeconfig.json");
        File::create(&dll).unwrap();
        let mut f = File::create(&cfg).unwrap();
        writeln!(f, "{{}}\n").unwrap();

        let found = find_bridge_and_config(dir.to_str().unwrap());
        assert!(found.is_some());
        let (found_dll, found_cfg) = found.unwrap();
        assert_eq!(found_dll, dll);
        assert_eq!(found_cfg, cfg);

        let _ = std::fs::remove_file(found_dll);
        let _ = std::fs::remove_file(found_cfg);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn find_bridge_in_publish_parent() {
        let dir = make_temp_dir();
        create_dir_all(dir.join("publish").join("dotnet-bridge")).unwrap();
        let pubdir = dir.join("publish").join("dotnet-bridge");
        let dll = pubdir.join("DotNetBridge.dll");
        let cfg = pubdir.join("DotNetBridge.runtimeconfig.json");
        File::create(&dll).unwrap();
        File::create(&cfg).unwrap();

        let found = find_bridge_and_config(dir.to_str().unwrap());
        assert!(found.is_some());
        let (found_dll, found_cfg) = found.unwrap();
        assert_eq!(found_dll, dll);
        assert_eq!(found_cfg, cfg);

        let _ = std::fs::remove_file(found_dll);
        let _ = std::fs::remove_file(found_cfg);
        let _ = std::fs::remove_dir_all(dir);
    }
}
