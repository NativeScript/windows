//! Installs `dotnet_interop`'s `NSWinRT.dotnet` with what only Windows has: WinRT objects passed to
//! .NET, JS subclasses of WinRT classes, and the dispatcher of the UI thread.

use std::ffi::c_void;
use std::mem::ManuallyDrop;

use dotnet_interop::napi::{as_unknown, js_to_rust_string, JsHost};
use napi::{CallContext, Env, JsBigInt, JsFunction, JsNumber, JsObject, JsUnknown, ValueType};
use windows::core::{IUnknown, Interface};

struct WindowsHost;

impl JsHost for WindowsHost {
    fn is_ui_thread(&self) -> bool {
        crate::ui_dispatcher::is_ui_thread()
    }

    fn post_to_ui_thread(&self, f: Box<dyn FnOnce() + Send>) {
        crate::ui_dispatcher::post_to_ui_thread(f)
    }

    fn run_on_ui_thread_sync(&self, f: Box<dyn FnOnce() + Send + '_>) -> bool {
        crate::ui_dispatcher::run_on_ui_thread_sync(f).is_some()
    }

    fn report_error(&self, message: String) {
        crate::store_last_js_error(message)
    }

    fn compile(&self, env: &Env, source: &str) -> napi::Result<JsFunction> {
        crate::napi_engine::value::compile_function(env, &[], source)
    }

    /// The wrapper (host object or proxy) keeps the instance alive while the bridge wraps it, and
    /// the managed wrapper takes its own reference.
    fn native_object(&self, env: &Env, object: &JsObject) -> Option<u64> {
        if let Ok(dec) = env.unwrap::<crate::DeclarationFFI>(object) {
            return dec.instance.as_ref().map(|i| i.as_raw() as u64);
        }
        let handle = object.get_named_property::<JsUnknown>("handle").ok()?;
        let ptr = crate::napi_engine::value::ptr_from_external(env, &handle)?;
        (!ptr.is_null()).then_some(ptr as u64)
    }

    unsafe fn retain_native_object(&self, object: u64) {
        let unknown = ManuallyDrop::new(IUnknown::from_raw(object as usize as *mut c_void));
        let vtable = unknown.vtable();
        ((*vtable).AddRef)(unknown.as_raw());
    }
}

/// `__nsWrapWinRTPointer(ptr, typeName)`: the WinRT wrapper for the composed instance behind a JS
/// subclass of a WinRT class (created by the bridge). Takes its own reference. Mirrors the classic
/// engine's `handle_wrap_winrt_pointer`.
fn native_wrap_winrt_pointer(ctx: &CallContext) -> napi::Result<JsUnknown> {
    let env = &ctx.env;
    let ptr_val = ctx.get::<JsUnknown>(0)?;
    let ptr = match ptr_val.get_type()? {
        ValueType::BigInt => {
            let b: JsBigInt = unsafe { ptr_val.cast() };
            b.get_u64()?.0 as usize
        }
        ValueType::Number => {
            let n: JsNumber = unsafe { ptr_val.cast() };
            n.get_double()? as usize
        }
        _ => 0,
    };
    if ptr == 0 {
        return Err(napi::Error::from_reason("__nsWrapWinRTPointer: null pointer"));
    }
    let type_name = js_to_rust_string(env, &ctx.get::<JsUnknown>(1)?);
    let declaration = metadata::meta_data_reader::MetadataReader::find_by_name(&type_name)
        .ok_or_else(|| napi::Error::from_reason(format!("__nsWrapWinRTPointer: unknown WinRT type {type_name}")))?;
    let instance: IUnknown = unsafe {
        let borrowed = ManuallyDrop::new(IUnknown::from_raw(ptr as *mut c_void));
        (*borrowed).clone()
    };
    let obj = crate::napi_engine::ns_proxy::create_instance_proxy(env, &type_name, declaration, instance.clone())?;
    crate::napi_engine::ns_proxy::mark_js_subclass_instance(&instance);
    Ok(as_unknown(env, obj))
}

/// Installs the .NET functions + the `NSWinRT.dotnet` JS layer, shared by the Node addon and every
/// standalone engine. Idempotent.
pub fn install_dotnet(env: &Env) -> napi::Result<()> {
    crate::dotnet::init();
    let wrap_winrt_pointer_fn = env.create_function_from_closure(
        "__nsWrapWinRTPointer",
        |ctx: CallContext| native_wrap_winrt_pointer(&ctx),
    )?;
    env.get_global()?.set_named_property("__nsWrapWinRTPointer", wrap_winrt_pointer_fn)?;

    // Without .NET (jitless hosts) the NSWinRT.dotnet layer stays out, so `Microsoft` /
    // `System` remain plain WinRT namespaces.
    let enabled = crate::dotnet::get_dotnet_mode() != crate::dotnet::DotnetMode::Disabled;
    dotnet_interop::napi::install(env, &WindowsHost, enabled)
}
