//! Natives behind the shared builtin modules (runtime/src/js/builtins.js) on the napi engines:
//! `ns:runtime` config, the native-object hint `inspect` uses, the loop turn
//! `createPumpingRequire` drives, and `ns:inspector`'s source (no inspector: its stub binding).

use napi::{CallContext, Env, JsUnknown, ValueType};

fn arg_string(ctx: &CallContext, index: usize) -> napi::Result<Option<String>> {
    if ctx.length <= index {
        return Ok(None);
    }
    let v = ctx.get::<JsUnknown>(index)?;
    if v.get_type()? != ValueType::String {
        return Ok(None);
    }
    Ok(Some(v.coerce_to_string()?.into_utf8()?.as_str()?.to_owned()))
}

fn arg_bool(ctx: &CallContext, index: usize) -> napi::Result<bool> {
    if ctx.length <= index {
        return Ok(false);
    }
    ctx.get::<JsUnknown>(index)?.coerce_to_bool()?.get_value()
}

fn string_or_undefined(env: &Env, value: Option<String>) -> napi::Result<JsUnknown> {
    match value {
        Some(s) => Ok(env.create_string(&s)?.into_unknown()),
        None => Ok(env.get_undefined()?.into_unknown()),
    }
}

pub fn install_builtin_natives(env: &Env) -> napi::Result<()> {
    let mut global = env.get_global()?;

    // napi engines run no worker isolates, so every write is the main isolate's.
    let set_config = env.create_function_from_closure("__nsRuntimeSetConfig", |ctx: CallContext| {
        let key = arg_string(&ctx, 0)?.unwrap_or_default();
        let value = arg_string(&ctx, 1)?;
        string_or_undefined(ctx.env, crate::runtime_config::set(&key, value.as_deref(), false).err())
    })?;
    global.set_named_property("__nsRuntimeSetConfig", set_config)?;

    let get_config = env.create_function_from_closure("__nsRuntimeGetConfig", |ctx: CallContext| {
        let key = arg_string(&ctx, 0)?.unwrap_or_default();
        string_or_undefined(ctx.env, crate::runtime_config::get(&key))
    })?;
    global.set_named_property("__nsRuntimeGetConfig", get_config)?;

    let native_kind = env.create_function_from_closure("__nsNativeKind", |ctx: CallContext| {
        let full_name = arg_string(&ctx, 0)?.unwrap_or_default();
        string_or_undefined(ctx.env, crate::class_helpers::native_kind(&full_name).map(str::to_string))
    })?;
    global.set_named_property("__nsNativeKind", native_kind)?;

    let describe = env.create_function_from_closure("__nsDescribeNative", |ctx: CallContext| {
        let value = ctx.get::<JsUnknown>(0)?;
        let name = match value.get_type()? {
            ValueType::External => {
                let mut ptr = std::ptr::null_mut();
                unsafe { napi::sys::napi_get_value_external(ctx.env.raw(), napi::NapiRaw::raw(&value), &mut ptr) };
                Some(format!("External@0x{:x}", ptr as usize))
            }
            ValueType::Object => crate::napi_engine::console::winrt_type_name_from_object(ctx.env, &value),
            _ => None,
        };
        string_or_undefined(ctx.env, name)
    })?;
    global.set_named_property("__nsDescribeNative", describe)?;

    let turn = env.create_function_from_closure("__nsRunLoopTurn", |ctx: CallContext| {
        let pump_tasks = arg_bool(&ctx, 0)?;
        let pump_run_loop = arg_bool(&ctx, 1)?;
        crate::napi_engine::event_loop::run_loop_turn(ctx.env, pump_tasks, pump_run_loop);
        ctx.env.get_undefined()
    })?;
    global.set_named_property("__nsRunLoopTurn", turn)?;

    let inspector = env.create_function_from_closure("__nsInspectorModule", |ctx: CallContext| {
        crate::napi_engine::value::compile_function(
            ctx.env,
            &["exports", "binding", "primordials"],
            include_str!("../js/ns-inspector.js"),
        )
    })?;
    global.set_named_property("__nsInspectorModule", inspector)?;
    Ok(())
}
