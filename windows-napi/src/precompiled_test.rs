//! Hooks for `precompiled-test.js`: a stand-in for an embedder's ahead-of-time compiled functions.
//! Test-only surface.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Mutex;

use napi::{sys, Env, JsFunction, NapiRaw, NapiValue};
use napi_derive::napi;

static SOURCES: Mutex<Vec<String>> = Mutex::new(Vec::new());
static ANSWER: AtomicBool = AtomicBool::new(true);

/// What an embedder would run from bytecode, compiled here from the source it was handed instead, and
/// wrapped to count its calls in `globalThis.__precompiledCalls`.
fn lookup(env: &Env, source: &str) -> napi::Result<Option<JsFunction>> {
    SOURCES.lock().unwrap().push(source.to_owned());
    if !ANSWER.load(Ordering::SeqCst) {
        return Ok(None);
    }
    let wrapped = format!(
        "(function (f) {{ return function () {{ globalThis.__precompiledCalls = (globalThis.__precompiledCalls | 0) + 1; return f.apply(this, arguments); }}; }})({source})"
    );
    let script = env.create_string(&wrapped)?;
    let mut result: sys::napi_value = std::ptr::null_mut();
    let status = unsafe { sys::napi_run_script(env.raw(), script.raw(), &mut result) };
    if status != sys::Status::napi_ok {
        return Err(napi::Error::new(
            napi::Status::from(status),
            "napi_run_script failed".to_owned(),
        ));
    }
    Ok(Some(unsafe {
        JsFunction::from_raw_unchecked(env.raw(), result)
    }))
}

/// Registers the stand-in lookup; false if one was already registered.
#[napi]
pub fn use_precompiled_functions() -> bool {
    runtime::napi_engine::value::set_precompiled(lookup)
}

/// Whether the lookup returns functions (true) or leaves every source to be compiled (false).
#[napi]
pub fn answer_precompiled(answer: bool) {
    ANSWER.store(answer, Ordering::SeqCst);
}

/// Every source the lookup was handed, in order.
#[napi]
pub fn precompiled_sources() -> Vec<String> {
    SOURCES.lock().unwrap().clone()
}
