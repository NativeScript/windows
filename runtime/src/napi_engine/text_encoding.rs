//! The `TextEncoder` / `TextDecoder` globals on the napi engines: native classes
//! (`napi_define_class`) over `crate::text_encoding`. A decoder's state is `napi_wrap`ped onto it.

use std::ffi::c_void;
use std::ptr;

use napi::{sys, Env, JsObject, NapiRaw, NapiValue, Property, PropertyAttributes};

use crate::text_encoding::{self as te, Decoder};

struct EncoderBrand;

/// A pending exception: the callback returns NULL and the engine throws it.
struct Thrown;

type CallResult = Result<sys::napi_value, Thrown>;

fn ok(status: sys::napi_status) -> Result<(), Thrown> {
    if status == sys::Status::napi_ok {
        Ok(())
    } else {
        Err(Thrown)
    }
}

unsafe fn throw(env: sys::napi_env, msg: &str, range: bool) -> Thrown {
    let mut message = ptr::null_mut();
    let mut error = ptr::null_mut();
    if sys::napi_create_string_utf8(env, msg.as_ptr() as *const _, msg.len(), &mut message) == sys::Status::napi_ok {
        let made = if range {
            sys::napi_create_range_error(env, ptr::null_mut(), message, &mut error)
        } else {
            sys::napi_create_type_error(env, ptr::null_mut(), message, &mut error)
        };
        if made == sys::Status::napi_ok {
            sys::napi_throw(env, error);
        }
    }
    Thrown
}

struct Call {
    env: sys::napi_env,
    this: sys::napi_value,
    args: [sys::napi_value; 2],
    constructed: bool,
}

unsafe fn call_info(env: sys::napi_env, info: sys::napi_callback_info) -> Result<Call, Thrown> {
    let mut argc = 2usize;
    let mut args = [ptr::null_mut(); 2];
    let mut this = ptr::null_mut();
    ok(sys::napi_get_cb_info(env, info, &mut argc, args.as_mut_ptr(), &mut this, ptr::null_mut()))?;
    let mut undefined = ptr::null_mut();
    ok(sys::napi_get_undefined(env, &mut undefined))?;
    for arg in args.iter_mut().skip(argc.min(2)) {
        *arg = undefined;
    }
    let mut new_target = ptr::null_mut();
    // An engine without new.target support is assumed to have constructed.
    let constructed = sys::napi_get_new_target(env, info, &mut new_target) != sys::Status::napi_ok || !new_target.is_null();
    Ok(Call { env, this, args, constructed })
}

unsafe fn run(env: sys::napi_env, info: sys::napi_callback_info, f: impl FnOnce(&Call) -> CallResult) -> sys::napi_value {
    match call_info(env, info).and_then(|call| f(&call)) {
        Ok(v) => v,
        Err(Thrown) => ptr::null_mut(),
    }
}

unsafe fn type_of(env: sys::napi_env, v: sys::napi_value) -> sys::napi_valuetype {
    let mut t = sys::ValueType::napi_undefined;
    sys::napi_typeof(env, v, &mut t);
    t
}

unsafe fn unwrap_ref<T: 'static>(call: &Call) -> Option<&'static mut T> {
    let env = Env::from_raw(call.env);
    if type_of(call.env, call.this) != sys::ValueType::napi_object {
        return None;
    }
    let this = JsObject::from_raw_unchecked(call.env, call.this);
    env.unwrap::<T>(&this).ok().map(|r| &mut *(r as *mut T))
}

unsafe fn decoder(call: &Call) -> Result<&'static mut Decoder, Thrown> {
    unwrap_ref::<Decoder>(call).ok_or_else(|| throw(call.env, te::ILLEGAL_INVOCATION, false))
}

unsafe fn check_encoder(call: &Call) -> Result<(), Thrown> {
    unwrap_ref::<EncoderBrand>(call).map(|_| ()).ok_or_else(|| throw(call.env, te::ILLEGAL_INVOCATION, false))
}

unsafe fn string(env: sys::napi_env, s: &str) -> CallResult {
    let mut v = ptr::null_mut();
    ok(sys::napi_create_string_utf8(env, s.as_ptr() as *const _, s.len(), &mut v))?;
    Ok(v)
}

unsafe fn boolean(env: sys::napi_env, b: bool) -> CallResult {
    let mut v = ptr::null_mut();
    ok(sys::napi_get_boolean(env, b, &mut v))?;
    Ok(v)
}

/// ToString, as UTF-16 code units.
unsafe fn to_units(env: sys::napi_env, v: sys::napi_value) -> Result<Vec<u16>, Thrown> {
    let mut s = ptr::null_mut();
    ok(sys::napi_coerce_to_string(env, v, &mut s))?;
    let mut len = 0usize;
    ok(sys::napi_get_value_string_utf16(env, s, ptr::null_mut(), 0, &mut len))?;
    let mut units = vec![0u16; len + 1];
    let mut written = 0usize;
    ok(sys::napi_get_value_string_utf16(env, s, units.as_mut_ptr(), units.len(), &mut written))?;
    units.truncate(written);
    Ok(units)
}

/// Bytes of an ArrayBuffer or view; `Some(empty)` for undefined, `None` for anything else.
unsafe fn byte_source(env: sys::napi_env, v: sys::napi_value) -> Result<Option<Vec<u8>>, Thrown> {
    if type_of(env, v) == sys::ValueType::napi_undefined {
        return Ok(Some(Vec::new()));
    }
    let (mut data, mut len): (*mut c_void, usize) = (ptr::null_mut(), 0);
    let mut flag = false;
    if sys::napi_is_typedarray(env, v, &mut flag) == sys::Status::napi_ok && flag {
        let (mut ty, mut count, mut ab, mut offset) = (0, 0usize, ptr::null_mut(), 0usize);
        ok(sys::napi_get_typedarray_info(env, v, &mut ty, &mut count, &mut data, &mut ab, &mut offset))?;
        len = count * typed_array_element_size(ty);
    } else if sys::napi_is_dataview(env, v, &mut flag) == sys::Status::napi_ok && flag {
        let (mut ab, mut offset) = (ptr::null_mut(), 0usize);
        ok(sys::napi_get_dataview_info(env, v, &mut len, &mut data, &mut ab, &mut offset))?;
    } else if sys::napi_is_arraybuffer(env, v, &mut flag) == sys::Status::napi_ok && flag {
        ok(sys::napi_get_arraybuffer_info(env, v, &mut data, &mut len))?;
    } else {
        return Ok(None);
    }
    if data.is_null() || len == 0 {
        return Ok(Some(Vec::new()));
    }
    Ok(Some(std::slice::from_raw_parts(data as *const u8, len).to_vec()))
}

fn typed_array_element_size(ty: sys::napi_typedarray_type) -> usize {
    match ty {
        sys::TypedarrayType::int16_array | sys::TypedarrayType::uint16_array => 2,
        sys::TypedarrayType::int32_array | sys::TypedarrayType::uint32_array | sys::TypedarrayType::float32_array => 4,
        sys::TypedarrayType::float64_array | sys::TypedarrayType::bigint64_array | sys::TypedarrayType::biguint64_array => 8,
        _ => 1,
    }
}

/// WebIDL dictionary: `None` for undefined/null, the object otherwise, TypeError for a primitive.
unsafe fn dictionary(env: sys::napi_env, v: sys::napi_value) -> Result<Option<sys::napi_value>, Thrown> {
    match type_of(env, v) {
        sys::ValueType::napi_undefined | sys::ValueType::napi_null => Ok(None),
        sys::ValueType::napi_object | sys::ValueType::napi_function => Ok(Some(v)),
        _ => Err(throw(env, te::OPTIONS_TYPE_MESSAGE, false)),
    }
}

unsafe fn flag(env: sys::napi_env, dict: Option<sys::napi_value>, name: &str) -> Result<bool, Thrown> {
    let Some(dict) = dict else {
        return Ok(false);
    };
    let key = std::ffi::CString::new(name).map_err(|_| Thrown)?;
    let mut value = ptr::null_mut();
    ok(sys::napi_get_named_property(env, dict, key.as_ptr(), &mut value))?;
    let mut b = ptr::null_mut();
    ok(sys::napi_coerce_to_bool(env, value, &mut b))?;
    let mut out = false;
    ok(sys::napi_get_value_bool(env, b, &mut out))?;
    Ok(out)
}

unsafe fn require_new(call: &Call, name: &str) -> Result<(), Thrown> {
    if call.constructed {
        return Ok(());
    }
    Err(throw(
        call.env,
        &format!("Failed to construct '{name}': Please use the 'new' operator, this DOM object constructor cannot be called as a function."),
        false,
    ))
}

unsafe fn wrap<T: 'static>(call: &Call, value: T) -> CallResult {
    let env = Env::from_raw(call.env);
    let mut this = JsObject::from_raw_unchecked(call.env, call.this);
    env.wrap(&mut this, value).map_err(|_| Thrown)?;
    Ok(call.this)
}

unsafe extern "C" fn encoder_ctor(env: sys::napi_env, info: sys::napi_callback_info) -> sys::napi_value {
    run(env, info, |call| {
        require_new(call, "TextEncoder")?;
        wrap(call, EncoderBrand)
    })
}

unsafe extern "C" fn encoder_encoding(env: sys::napi_env, info: sys::napi_callback_info) -> sys::napi_value {
    run(env, info, |call| {
        check_encoder(call)?;
        string(call.env, "utf-8")
    })
}

unsafe fn uint8_array(env: sys::napi_env, bytes: &[u8]) -> CallResult {
    let mut data: *mut c_void = ptr::null_mut();
    let mut ab = ptr::null_mut();
    ok(sys::napi_create_arraybuffer(env, bytes.len(), &mut data, &mut ab))?;
    if !bytes.is_empty() && !data.is_null() {
        ptr::copy_nonoverlapping(bytes.as_ptr(), data as *mut u8, bytes.len());
    }
    let mut array = ptr::null_mut();
    ok(sys::napi_create_typedarray(env, sys::TypedarrayType::uint8_array, bytes.len(), ab, 0, &mut array))?;
    Ok(array)
}

unsafe extern "C" fn encode(env: sys::napi_env, info: sys::napi_callback_info) -> sys::napi_value {
    run(env, info, |call| {
        check_encoder(call)?;
        let input = call.args[0];
        let units = if type_of(call.env, input) == sys::ValueType::napi_undefined {
            Vec::new()
        } else {
            to_units(call.env, input)?
        };
        uint8_array(call.env, &te::encode(&units))
    })
}

unsafe extern "C" fn encode_into(env: sys::napi_env, info: sys::napi_callback_info) -> sys::napi_value {
    run(env, info, |call| {
        check_encoder(call)?;
        let units = to_units(call.env, call.args[0])?;
        let dest = call.args[1];
        let mut is_typed = false;
        sys::napi_is_typedarray(call.env, dest, &mut is_typed);
        let (mut ty, mut len, mut data, mut ab, mut offset) = (0, 0usize, ptr::null_mut(), ptr::null_mut(), 0usize);
        if !is_typed
            || sys::napi_get_typedarray_info(call.env, dest, &mut ty, &mut len, &mut data, &mut ab, &mut offset)
                != sys::Status::napi_ok
            || ty != sys::TypedarrayType::uint8_array
        {
            return Err(throw(call.env, te::DESTINATION_TYPE_MESSAGE, false));
        }
        let (read, written) = if data.is_null() || len == 0 {
            te::encode_into(&units, &mut [])
        } else {
            te::encode_into(&units, std::slice::from_raw_parts_mut(data as *mut u8, len))
        };
        let mut result = ptr::null_mut();
        ok(sys::napi_create_object(call.env, &mut result))?;
        for (name, n) in [(c"read", read), (c"written", written)] {
            let mut v = ptr::null_mut();
            ok(sys::napi_create_double(call.env, n as f64, &mut v))?;
            ok(sys::napi_set_named_property(call.env, result, name.as_ptr(), v))?;
        }
        Ok(result)
    })
}

unsafe extern "C" fn decoder_ctor(env: sys::napi_env, info: sys::napi_callback_info) -> sys::napi_value {
    run(env, info, |call| {
        require_new(call, "TextDecoder")?;
        let label_arg = call.args[0];
        let label = if type_of(call.env, label_arg) == sys::ValueType::napi_undefined {
            "utf-8".to_string()
        } else {
            String::from_utf16_lossy(&to_units(call.env, label_arg)?)
        };
        let dict = dictionary(call.env, call.args[1])?;
        let fatal = flag(call.env, dict, "fatal")?;
        let ignore_bom = flag(call.env, dict, "ignoreBOM")?;
        let Some(encoding) = te::encoding_for_label(&label) else {
            return Err(throw(call.env, &te::unsupported_label_message(&label), true));
        };
        wrap(call, Decoder::new(encoding, fatal, ignore_bom))
    })
}

unsafe extern "C" fn decoder_encoding(env: sys::napi_env, info: sys::napi_callback_info) -> sys::napi_value {
    run(env, info, |call| {
        let d = decoder(call)?;
        string(call.env, d.encoding.name())
    })
}

unsafe extern "C" fn decoder_fatal(env: sys::napi_env, info: sys::napi_callback_info) -> sys::napi_value {
    run(env, info, |call| {
        let d = decoder(call)?;
        boolean(call.env, d.fatal)
    })
}

unsafe extern "C" fn decoder_ignore_bom(env: sys::napi_env, info: sys::napi_callback_info) -> sys::napi_value {
    run(env, info, |call| {
        let d = decoder(call)?;
        boolean(call.env, d.ignore_bom)
    })
}

unsafe extern "C" fn decode(env: sys::napi_env, info: sys::napi_callback_info) -> sys::napi_value {
    run(env, info, |call| {
        let d = decoder(call)?;
        let dict = dictionary(call.env, call.args[1])?;
        let stream = flag(call.env, dict, "stream")?;
        let Some(input) = byte_source(call.env, call.args[0])? else {
            return Err(throw(call.env, te::INPUT_TYPE_MESSAGE, false));
        };
        let units = d.decode(&input, stream).map_err(|_| throw(call.env, te::DECODE_ERROR_MESSAGE, false))?;
        let mut s = ptr::null_mut();
        ok(sys::napi_create_string_utf16(call.env, units.as_ptr(), units.len(), &mut s))?;
        Ok(s)
    })
}

fn class(env: &Env, name: &str, ctor: napi::Callback, getters: &[(&str, napi::Callback)], methods: &[(&str, napi::Callback)]) -> napi::Result<napi::JsFunction> {
    let mut props = Vec::new();
    for (getter_name, getter) in getters {
        props.push(
            Property::new(getter_name)?
                .with_getter(*getter)
                .with_property_attributes(PropertyAttributes::Enumerable | PropertyAttributes::Configurable),
        );
    }
    for (method_name, method) in methods {
        props.push(Property::new(method_name)?.with_method(*method).with_property_attributes(PropertyAttributes::default()));
    }
    let class = env.define_class(name, ctor, &props)?;
    // Symbol.toStringTag on the prototype, configurable and non-writable as WebIDL has it.
    let proto: JsObject = unsafe { JsObject::from_raw_unchecked(env.raw(), class.raw()) }.get_named_property("prototype")?;
    let symbol_ctor: JsObject = env.get_global()?.get_named_property_unchecked("Symbol")?;
    let tag: napi::JsUnknown = symbol_ctor.get_named_property("toStringTag")?;
    let tag_value = env.create_string(name)?;
    let descriptor = sys::napi_property_descriptor {
        utf8name: ptr::null(),
        name: unsafe { tag.raw() },
        method: None,
        getter: None,
        setter: None,
        value: unsafe { tag_value.raw() },
        attributes: sys::PropertyAttributes::configurable,
        data: ptr::null_mut(),
    };
    unsafe { sys::napi_define_properties(env.raw(), proto.raw(), 1, &descriptor) };
    Ok(class)
}

/// Define `TextEncoder` / `TextDecoder` on the global (writable, configurable, non-enumerable),
/// unless the host already has them (Node, Bun, Deno).
/// Node's own TextEncoder/TextDecoder stay; an engine's built-in ones (Hermes) are replaced so
/// every engine shares the same labels and errors.
fn running_in_node(global: &napi::JsGlobal) -> napi::Result<bool> {
    let process: napi::JsUnknown = global.get_named_property("process")?;
    if process.get_type()? != napi::ValueType::Object {
        return Ok(false);
    }
    let process: JsObject = unsafe { process.cast() };
    let versions: napi::JsUnknown = process.get_named_property("versions")?;
    if versions.get_type()? != napi::ValueType::Object {
        return Ok(false);
    }
    let versions: JsObject = unsafe { versions.cast() };
    let node: napi::JsUnknown = versions.get_named_property("node")?;
    Ok(node.get_type()? == napi::ValueType::String)
}

pub fn install(env: &Env) -> napi::Result<()> {
    let mut global = env.get_global()?;
    if running_in_node(&global)? {
        return Ok(());
    }
    let encoder = class(env, "TextEncoder", encoder_ctor, &[("encoding", encoder_encoding)], &[("encode", encode), ("encodeInto", encode_into)])?;
    let decoder = class(
        env,
        "TextDecoder",
        decoder_ctor,
        &[("encoding", decoder_encoding), ("fatal", decoder_fatal), ("ignoreBOM", decoder_ignore_bom)],
        &[("decode", decode)],
    )?;
    let attrs = PropertyAttributes::Writable | PropertyAttributes::Configurable;
    global.define_properties(&[
        Property::new("TextEncoder")?.with_value(&encoder).with_property_attributes(attrs),
        Property::new("TextDecoder")?.with_value(&decoder).with_property_attributes(attrs),
    ])
}
