//! CommonJS natives for webpack `target: 'node'` bundles: NativeScript apps are built expecting
//! `require`/`module`/`exports`/`__dirname`/`__filename` as globals (Node normally provides these
//! via its module wrapper; this runtime is not Node). This module provides the two natives that
//! back that shim — `__nsResolveModulePath` and `__nsReadTextFile` — plus a read-only
//! `__nsAppRoot` string (the classic rusty_v8 runtime supplies the equivalent JS shim from
//! `global_fns::HELPER_SOURCE`). The JS-side `require`/`module`/`exports` shim itself lives in
//! `packages/common/src/prelude.rs` so it runs unchanged on every napi engine.
//!
//! Without this, every chunk a webpack "node" build produces (`runtime.js`/`vendor.js`/the app
//! bundle) throws `ReferenceError: require/module/exports is not defined` on evaluation — silently,
//! since a top-level throw here is caught by the host and never reaches the JS error/console
//! surfaces a real app would show. See [[project_engine_framework_parity]] for how this was found.

use std::path::{Path, PathBuf};

use napi::{CallContext, Env, JsUnknown, NapiRaw, NapiValue, ValueType};

use crate::napi_engine::value::as_unknown;

fn arg_string(ctx: &CallContext, index: usize) -> napi::Result<Option<String>> {
    if ctx.length <= index {
        return Ok(None);
    }
    let v = ctx.get::<JsUnknown>(index)?;
    if matches!(v.get_type(), Ok(ValueType::Null) | Ok(ValueType::Undefined)) {
        return Ok(None);
    }
    let s = v.coerce_to_string()?.into_utf8()?.as_str()?.to_owned();
    Ok(Some(s))
}

/// Evaluates `code` as a script named `filename`, returning its completion value (on failure the
/// engine's exception is left pending).
pub type ScriptEval = fn(env: &Env, code: &str, filename: &str) -> Result<napi::sys::napi_value, ()>;

thread_local! {
    static SCRIPT_EVAL: std::cell::Cell<Option<ScriptEval>> = const { std::cell::Cell::new(None) };
}

/// Installs `__nsCompileScript(code, filename)`, which runs `code` as a script named `filename`.
/// `require` compiles modules through it instead of `new Function`, so engines cache them.
pub fn install_script_compiler(env: &Env, eval: ScriptEval) -> napi::Result<()> {
    SCRIPT_EVAL.with(|e| e.set(Some(eval)));
    let compile = env.create_function_from_closure("__nsCompileScript", |ctx: CallContext| {
        let code = arg_string(&ctx, 0)?.unwrap_or_default();
        let filename = arg_string(&ctx, 1)?.unwrap_or_default();
        let Some(eval) = SCRIPT_EVAL.with(std::cell::Cell::get) else {
            return Err(napi::Error::from_reason("no script compiler installed"));
        };
        let value = eval(ctx.env, &code, &filename)
            .map_err(|()| napi::Error::new(napi::Status::PendingException, String::new()))?;
        Ok(unsafe { JsUnknown::from_raw_unchecked(ctx.env.raw(), value) })
    })?;
    env.get_global()?.set_named_property("__nsCompileScript", compile)
}

/// Install `__nsAppRoot` (read-only string), `__nsReadTextFile`, `__nsResolveModulePath` —
/// install-if-missing, matching the rest of `install_globals`.
pub fn install_module_natives(env: &Env, app_root: &str) -> napi::Result<()> {
    let mut global = env.get_global()?;

    let has_app_root = matches!(
        global
            .get_named_property::<JsUnknown>("__nsAppRoot")
            .and_then(|v| v.get_type()),
        Ok(ValueType::String)
    );
    if !has_app_root {
        global.set_named_property("__nsAppRoot", env.create_string(app_root)?)?;
    }

    let read_text_file =
        env.create_function_from_closure("__nsReadTextFile", |ctx: CallContext| {
            let env = &ctx.env;
            let Some(path) = arg_string(&ctx, 0)? else {
                return Err(napi::Error::from_reason(
                    "__nsReadTextFile: path is null, undefined, or missing",
                ));
            };
            if path.is_empty() {
                return Err(napi::Error::from_reason("__nsReadTextFile: path is empty"));
            }
            if let Some(content) = crate::source_protect::read_text(&path) {
                return Ok(env.create_string(&content)?);
            }
            match std::fs::read_to_string(Path::new(&path)) {
                Ok(content) => Ok(env.create_string(&content)?),
                Err(err) => Err(napi::Error::from_reason(format!(
                    "Failed to read module file: {err}"
                ))),
            }
        })?;
    global.set_named_property("__nsReadTextFile", read_text_file)?;

    let resolve_module_path =
        env.create_function_from_closure("__nsResolveModulePath", |ctx: CallContext| {
            let env = &ctx.env;
            let Some(specifier) = arg_string(&ctx, 0)? else {
                return Err(napi::Error::from_reason(
                    "__nsResolveModulePath: module specifier is null, undefined, or missing",
                ));
            };
            if specifier.is_empty() {
                return Err(napi::Error::from_reason(
                    "__nsResolveModulePath: module specifier is empty",
                ));
            }
            let parent_path = arg_string(&ctx, 1)?;
            let app_root = arg_string(&ctx, 2)?.unwrap_or_default();

            let mut candidate = if specifier.starts_with("./") || specifier.starts_with("../") {
                let parent = parent_path
                    .map(|v| crate::normalize_js_path(&v))
                    .unwrap_or_else(|| std::env::current_dir().unwrap_or_else(|_| PathBuf::from(".")));
                // A packed (virtual, no-plaintext-on-disk) referrer never satisfies `.is_file()`,
                // so also check the sealed bundle's table — otherwise a relative require() from a
                // bundle-only file would wrongly treat the referrer as the base dir, not its parent.
                // A referrer that doesn't exist but names a file (the `app/bundle.js` fallback the
                // top-level `require` uses when the entry script is not a bundle) is a file too.
                let base = if parent.is_file()
                    || crate::source_protect::contains(&parent.to_string_lossy())
                    || (!parent.exists() && parent.extension().is_some())
                {
                    parent.parent().map(Path::to_path_buf).unwrap_or(parent)
                } else {
                    parent
                };
                base.join(&specifier)
            } else {
                let direct = crate::normalize_js_path(&specifier);
                if direct.is_absolute() {
                    direct
                } else {
                    let app_base = if app_root.is_empty() {
                        std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."))
                    } else {
                        let lower = PathBuf::from(&app_root).join("app");
                        if lower.exists() {
                            lower
                        } else {
                            PathBuf::from(&app_root).join("App")
                        }
                    };
                    app_base.join(direct)
                }
            };

            candidate = crate::try_resolve_with_known_extensions(candidate);
            let resolved = candidate.canonicalize().unwrap_or(candidate);
            match resolved.to_str() {
                Some(p) => Ok(as_unknown(env, env.create_string(p)?)),
                None => Ok(as_unknown(env, env.get_null()?)),
            }
        })?;
    global.set_named_property("__nsResolveModulePath", resolve_module_path)?;

    #[cfg(feature = "node_api")]
    let load_native_addon =
        env.create_function_from_closure("__nsLoadNativeAddon", |ctx: CallContext| {
            let specifier = arg_string(&ctx, 0)?.unwrap_or_default();
            let caller = arg_string(&ctx, 1)?.unwrap_or_default();
            let app_root = arg_string(&ctx, 2)?.unwrap_or_default();
            let value = native_addon::load(ctx.env, &specifier, &caller, &app_root)?;
            Ok(unsafe { JsUnknown::from_raw_unchecked(ctx.env.raw(), value) })
        })?;
    #[cfg(feature = "node_api")]
    global.set_named_property("__nsLoadNativeAddon", load_native_addon)?;

    Ok(())
}

/// Node-API addons: `require('system_lib://x.node')` (the form NativeScript plugins use) and
/// `require('./x.node')`, as the classic runtime's `native_addons` loads them. The engine has one
/// `napi_env`, and an addon initialises against it: napi-rs addons look `napi_*` up in the host
/// executable, so the host has to export them (the Xbox host forwards them to this DLL). The Node
/// half (threadsafe functions, async work, buffers, …) is `crate::node_api`. Each addon is
/// initialised once.
#[cfg(feature = "node_api")]
mod native_addon {
    use std::cell::RefCell;
    use std::path::{Path, PathBuf};

    use napi::{sys, Env};
    use windows::core::{PCSTR, PCWSTR};
    use windows::Win32::System::LibraryLoader::{
        GetProcAddress, LoadLibraryExW, LOAD_LIBRARY_SEARCH_DEFAULT_DIRS,
        LOAD_LIBRARY_SEARCH_DLL_LOAD_DIR,
    };

    const SYSTEM_LIB: &str = "system_lib://";

    thread_local! {
        /// Loaded addons: lowercased canonical path → a strong reference to the exports.
        static ADDONS: RefCell<Vec<(String, sys::napi_ref)>> = const { RefCell::new(Vec::new()) };
    }

    /// Where `system_lib://name` looks, in order: next to the host executable (where the app's
    /// native libraries are deployed), then the app root.
    fn resolve(specifier: &str, caller_file: &str, app_root: &str) -> Option<PathBuf> {
        let candidates: Vec<PathBuf> = if let Some(name) = specifier.strip_prefix(SYSTEM_LIB) {
            let mut dirs = Vec::new();
            if let Some(dir) = std::env::current_exe().ok().and_then(|p| p.parent().map(Path::to_path_buf)) {
                dirs.push(dir);
            }
            if !app_root.is_empty() {
                dirs.push(PathBuf::from(app_root));
            }
            dirs.into_iter().map(|d| d.join(name)).collect()
        } else {
            let path = crate::normalize_js_path(specifier);
            if path.is_absolute() {
                vec![path]
            } else {
                let base = Path::new(caller_file)
                    .parent()
                    .map(Path::to_path_buf)
                    .unwrap_or_else(|| PathBuf::from(app_root));
                vec![base.join(path)]
            }
        };
        candidates.into_iter().find(|p| p.is_file())
    }

    fn pending() -> napi::Error {
        napi::Error::new(napi::Status::PendingException, String::new())
    }

    pub fn load(env: &Env, specifier: &str, caller: &str, app_root: &str) -> napi::Result<sys::napi_value> {
        let Some(path) = resolve(specifier, caller, app_root) else {
            return Err(napi::Error::from_reason(format!("Cannot find native module: {specifier}")));
        };
        let path = path.canonicalize().unwrap_or(path);
        let key = path.to_string_lossy().to_lowercase();
        let raw = env.raw();

        if let Some(r) = ADDONS.with(|a| a.borrow().iter().find(|(k, _)| *k == key).map(|(_, r)| *r)) {
            let mut value = std::ptr::null_mut();
            if unsafe { sys::napi_get_reference_value(raw, r, &mut value) } == sys::Status::napi_ok {
                return Ok(value);
            }
        }

        let display = path.display().to_string();
        crate::node_api::register_env(raw as _);
        // A static-constructor `napi_module_register` call happens inside LoadLibrary.
        let _ = crate::node_api::take_legacy_module();
        use std::os::windows::ffi::OsStrExt;
        let wide: Vec<u16> = path.as_os_str().encode_wide().chain(std::iter::once(0)).collect();
        let module = unsafe {
            LoadLibraryExW(
                PCWSTR(wide.as_ptr()),
                None,
                LOAD_LIBRARY_SEARCH_DLL_LOAD_DIR | LOAD_LIBRARY_SEARCH_DEFAULT_DIRS,
            )
        }
        .map_err(|e| napi::Error::from_reason(format!("Failed to load native module {display}: {e}")))?;
        type Init = unsafe extern "C" fn(sys::napi_env, sys::napi_value) -> sys::napi_value;
        let init: Init = match unsafe { GetProcAddress(module, PCSTR(c"napi_register_module_v1".as_ptr() as *const u8)) } {
            Some(f) => unsafe { std::mem::transmute(f) },
            None => match crate::node_api::take_legacy_module() {
                Some(f) => unsafe { std::mem::transmute(f) },
                None => {
                    return Err(napi::Error::from_reason(format!(
                        "{display} is not a Node-API module (no napi_register_module_v1)"
                    )))
                }
            },
        };
        crate::node_api::set_module_file_name(raw as _, &format!("file:///{}", display.replace('\\', "/")));

        let mut exports = std::ptr::null_mut();
        if unsafe { sys::napi_create_object(raw, &mut exports) } != sys::Status::napi_ok {
            return Err(napi::Error::from_reason("napi_create_object failed"));
        }
        let result = unsafe { init(raw, exports) };
        let mut throwing = false;
        unsafe { sys::napi_is_exception_pending(raw, &mut throwing) };
        if throwing {
            return Err(pending());
        }
        let exports = if result.is_null() { exports } else { result };

        let mut r = std::ptr::null_mut();
        if unsafe { sys::napi_create_reference(raw, exports, 1, &mut r) } == sys::Status::napi_ok {
            ADDONS.with(|a| a.borrow_mut().push((key, r)));
        }
        Ok(exports)
    }
}
