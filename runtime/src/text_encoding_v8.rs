//! The `TextEncoder` / `TextDecoder` globals on the classic engine: native classes over
//! `text_encoding`. A decoder's streaming state lives in an ArrayBuffer held by its internal
//! field, so it needs no finalizer.

use crate::text_encoding::{self as te, Decoder};

const ENCODER_TAG: i32 = 0x7E5C;

fn throw(scope: &mut v8::PinScope<'_, '_>, msg: &str, range: bool) {
    if let Some(s) = v8::String::new(scope, msg) {
        let err = if range { v8::Exception::range_error(scope, s) } else { v8::Exception::type_error(scope, s) };
        scope.throw_exception(err);
    }
}

fn internal_value<'s>(scope: &mut v8::PinScope<'s, '_>, this: v8::Local<v8::Object>) -> Option<v8::Local<'s, v8::Value>> {
    if this.internal_field_count() < 1 {
        return None;
    }
    v8::Local::<v8::Value>::try_from(this.get_internal_field(scope, 0)?).ok()
}

fn is_encoder(scope: &mut v8::PinScope<'_, '_>, this: v8::Local<v8::Object>) -> bool {
    internal_value(scope, this)
        .and_then(|v| v8::Local::<v8::Int32>::try_from(v).ok())
        .is_some_and(|i| i.value() == ENCODER_TAG)
}

fn state_buffer<'s>(scope: &mut v8::PinScope<'s, '_>, this: v8::Local<v8::Object>) -> Option<v8::Local<'s, v8::ArrayBuffer>> {
    let ab = v8::Local::<v8::ArrayBuffer>::try_from(internal_value(scope, this)?).ok()?;
    (ab.byte_length() == te::STATE_SIZE && ab.data().is_some()).then_some(ab)
}

fn state_bytes<'s>(ab: v8::Local<'s, v8::ArrayBuffer>) -> &'s mut [u8] {
    let ptr = ab.data().map_or(std::ptr::null_mut(), |p| p.as_ptr() as *mut u8);
    unsafe { std::slice::from_raw_parts_mut(ptr, te::STATE_SIZE) }
}

fn load_decoder(scope: &mut v8::PinScope<'_, '_>, args: &v8::FunctionCallbackArguments) -> Option<(Decoder, *mut u8)> {
    let this = args.this();
    let Some(ab) = state_buffer(scope, this) else {
        throw(scope, te::ILLEGAL_INVOCATION, false);
        return None;
    };
    let bytes = state_bytes(ab);
    Some((Decoder::from_bytes(bytes)?, bytes.as_mut_ptr()))
}

fn to_units(scope: &mut v8::PinScope<'_, '_>, value: v8::Local<v8::Value>) -> Option<Vec<u16>> {
    let s = value.to_string(scope)?;
    let mut units = vec![0u16; s.length()];
    s.write_v2(scope, 0, &mut units, v8::WriteFlags::empty());
    Some(units)
}

/// Bytes of an ArrayBuffer / SharedArrayBuffer / view, `Some(&[])` for undefined, `None` otherwise.
fn byte_source<'s>(value: v8::Local<'s, v8::Value>) -> Option<&'s [u8]> {
    let (ptr, len) = if value.is_undefined() {
        return Some(&[]);
    } else if let Ok(view) = v8::Local::<v8::ArrayBufferView>::try_from(value) {
        (view.data() as *const u8, view.byte_length())
    } else if let Ok(ab) = v8::Local::<v8::ArrayBuffer>::try_from(value) {
        (ab.data().map_or(std::ptr::null(), |p| p.as_ptr() as *const u8), ab.byte_length())
    } else if let Ok(sab) = v8::Local::<v8::SharedArrayBuffer>::try_from(value) {
        let store = sab.get_backing_store();
        let ptr: *const u8 = store.data().map_or(std::ptr::null(), |p| p.as_ptr() as *const u8);
        (ptr, sab.byte_length())
    } else {
        return None;
    };
    if ptr.is_null() || len == 0 {
        return Some(&[]);
    }
    Some(unsafe { std::slice::from_raw_parts(ptr, len) })
}

/// WebIDL dictionary conversion: undefined/null are the defaults; otherwise an object.
fn dictionary<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    value: v8::Local<v8::Value>,
) -> Result<Option<v8::Local<'s, v8::Object>>, ()> {
    if value.is_null_or_undefined() {
        return Ok(None);
    }
    if !value.is_object() {
        throw(scope, te::OPTIONS_TYPE_MESSAGE, false);
        return Err(());
    }
    Ok(value.to_object(scope))
}

fn flag(scope: &mut v8::PinScope<'_, '_>, dict: Option<v8::Local<v8::Object>>, name: &str) -> Option<bool> {
    let Some(dict) = dict else {
        return Some(false);
    };
    let key = v8::String::new(scope, name)?;
    Some(dict.get(scope, key.into())?.boolean_value(scope))
}

fn require_new(scope: &mut v8::PinScope<'_, '_>, args: &v8::FunctionCallbackArguments, name: &str) -> bool {
    if args.new_target().is_undefined() {
        throw(
            scope,
            &format!("Failed to construct '{name}': Please use the 'new' operator, this DOM object constructor cannot be called as a function."),
            false,
        );
        return false;
    }
    true
}

fn encoder_ctor(scope: &mut v8::PinScope<'_, '_>, args: v8::FunctionCallbackArguments, _rv: v8::ReturnValue) {
    if !require_new(scope, &args, "TextEncoder") {
        return;
    }
    let tag = v8::Integer::new(scope, ENCODER_TAG);
    args.this().set_internal_field(0, tag.into());
}

fn decoder_ctor(scope: &mut v8::PinScope<'_, '_>, args: v8::FunctionCallbackArguments, _rv: v8::ReturnValue) {
    if !require_new(scope, &args, "TextDecoder") {
        return;
    }
    let label_arg = args.get(0);
    let label = if label_arg.is_undefined() {
        "utf-8".to_string()
    } else {
        match label_arg.to_string(scope) {
            Some(s) => s.to_rust_string_lossy(scope),
            None => return,
        }
    };
    let Ok(dict) = dictionary(scope, args.get(1)) else {
        return;
    };
    let (Some(fatal), Some(ignore_bom)) = (flag(scope, dict, "fatal"), flag(scope, dict, "ignoreBOM")) else {
        return;
    };
    let Some(encoding) = te::encoding_for_label(&label) else {
        throw(scope, &te::unsupported_label_message(&label), true);
        return;
    };
    let state = Decoder::new(encoding, fatal, ignore_bom).to_bytes().to_vec();
    let store = v8::ArrayBuffer::new_backing_store_from_vec(state).make_shared();
    let ab = v8::ArrayBuffer::with_backing_store(scope, &store);
    args.this().set_internal_field(0, ab.into());
}

fn encoder_encoding(scope: &mut v8::PinScope<'_, '_>, args: v8::FunctionCallbackArguments, mut rv: v8::ReturnValue) {
    if !is_encoder(scope, args.this()) {
        return throw(scope, te::ILLEGAL_INVOCATION, false);
    }
    if let Some(s) = v8::String::new(scope, "utf-8") {
        rv.set(s.into());
    }
}

fn uint8_array<'s>(scope: &mut v8::PinScope<'s, '_>, bytes: Vec<u8>) -> Option<v8::Local<'s, v8::Value>> {
    let len = bytes.len();
    let store = v8::ArrayBuffer::new_backing_store_from_vec(bytes).make_shared();
    let ab = v8::ArrayBuffer::with_backing_store(scope, &store);
    v8::Uint8Array::new(scope, ab, 0, len).map(Into::into)
}

fn encode(scope: &mut v8::PinScope<'_, '_>, args: v8::FunctionCallbackArguments, mut rv: v8::ReturnValue) {
    if !is_encoder(scope, args.this()) {
        return throw(scope, te::ILLEGAL_INVOCATION, false);
    }
    let input = args.get(0);
    let units = if input.is_undefined() {
        Vec::new()
    } else {
        match to_units(scope, input) {
            Some(u) => u,
            None => return,
        }
    };
    if let Some(array) = uint8_array(scope, te::encode(&units)) {
        rv.set(array);
    }
}

fn encode_into(scope: &mut v8::PinScope<'_, '_>, args: v8::FunctionCallbackArguments, mut rv: v8::ReturnValue) {
    if !is_encoder(scope, args.this()) {
        return throw(scope, te::ILLEGAL_INVOCATION, false);
    }
    let Some(units) = to_units(scope, args.get(0)) else {
        return;
    };
    let Ok(dest) = v8::Local::<v8::Uint8Array>::try_from(args.get(1)) else {
        return throw(scope, te::DESTINATION_TYPE_MESSAGE, false);
    };
    let (ptr, len) = (dest.data() as *mut u8, dest.byte_length());
    let (read, written) = if ptr.is_null() || len == 0 {
        te::encode_into(&units, &mut [])
    } else {
        te::encode_into(&units, unsafe { std::slice::from_raw_parts_mut(ptr, len) })
    };
    let result = v8::Object::new(scope);
    for (name, n) in [("read", read), ("written", written)] {
        if let Some(key) = v8::String::new(scope, name) {
            let value = v8::Number::new(scope, n as f64);
            result.set(scope, key.into(), value.into());
        }
    }
    rv.set(result.into());
}

fn decoder_encoding(scope: &mut v8::PinScope<'_, '_>, args: v8::FunctionCallbackArguments, mut rv: v8::ReturnValue) {
    if let Some((d, _)) = load_decoder(scope, &args) {
        if let Some(s) = v8::String::new(scope, d.encoding.name()) {
            rv.set(s.into());
        }
    }
}

fn decoder_fatal(scope: &mut v8::PinScope<'_, '_>, args: v8::FunctionCallbackArguments, mut rv: v8::ReturnValue) {
    if let Some((d, _)) = load_decoder(scope, &args) {
        rv.set_bool(d.fatal);
    }
}

fn decoder_ignore_bom(scope: &mut v8::PinScope<'_, '_>, args: v8::FunctionCallbackArguments, mut rv: v8::ReturnValue) {
    if let Some((d, _)) = load_decoder(scope, &args) {
        rv.set_bool(d.ignore_bom);
    }
}

fn decode(scope: &mut v8::PinScope<'_, '_>, args: v8::FunctionCallbackArguments, mut rv: v8::ReturnValue) {
    let Some((mut decoder, state)) = load_decoder(scope, &args) else {
        return;
    };
    let Ok(dict) = dictionary(scope, args.get(1)) else {
        return;
    };
    let Some(stream) = flag(scope, dict, "stream") else {
        return;
    };
    let Some(input) = byte_source(args.get(0)) else {
        return throw(scope, te::INPUT_TYPE_MESSAGE, false);
    };
    // Copied out first: the input may alias the state buffer only in pathological code, never the
    // other way round, but decoding must not hold a borrow into JS memory across allocation.
    let input = input.to_vec();
    let result = decoder.decode(&input, stream);
    unsafe { std::ptr::copy_nonoverlapping(decoder.to_bytes().as_ptr(), state, te::STATE_SIZE) };
    match result {
        Ok(units) => {
            if let Some(s) = v8::String::new_from_two_byte(scope, &units, v8::NewStringType::Normal) {
                rv.set(s.into());
            }
        }
        Err(_) => throw(scope, te::DECODE_ERROR_MESSAGE, false),
    }
}

fn class<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    name: &str,
    ctor: impl v8::MapFnTo<v8::FunctionCallback>,
    getters: &[(&str, v8::FunctionCallback)],
    methods: &[(&str, v8::FunctionCallback, i32)],
) -> Option<v8::Local<'s, v8::Function>> {
    let tmpl = v8::FunctionTemplate::new(scope, ctor);
    tmpl.set_class_name(v8::String::new(scope, name)?);
    tmpl.instance_template(scope).set_internal_field_count(1);
    let proto = tmpl.prototype_template(scope);
    for (getter_name, getter) in getters {
        let key = v8::String::new(scope, getter_name)?;
        let getter = v8::FunctionTemplate::new_raw(scope, *getter);
        proto.set_accessor_property(key.into(), Some(getter), None, v8::PropertyAttribute::NONE);
    }
    for (method_name, method, length) in methods {
        let key = v8::String::new(scope, method_name)?;
        let f = v8::FunctionTemplate::builder_raw(*method).length(*length).build(scope);
        proto.set_with_attr(key.into(), f.into(), v8::PropertyAttribute::NONE);
    }
    let tag = v8::Symbol::get_to_string_tag(scope);
    let tag_value = v8::String::new(scope, name)?;
    proto.set_with_attr(tag.into(), tag_value.into(), v8::PropertyAttribute::READ_ONLY | v8::PropertyAttribute::DONT_ENUM);
    tmpl.get_function(scope)
}

/// Define `TextEncoder` and `TextDecoder` on `global` (writable, configurable, non-enumerable, as
/// WebIDL interface objects are).
pub(crate) fn install(scope: &mut v8::ContextScope<v8::HandleScope<v8::Context>>, global: v8::Local<v8::Object>) {
    use v8::MapFnTo;
    let encoder = class(
        scope,
        "TextEncoder",
        encoder_ctor,
        &[("encoding", encoder_encoding.map_fn_to())],
        &[("encode", encode.map_fn_to(), 0), ("encodeInto", encode_into.map_fn_to(), 2)],
    );
    let decoder = class(
        scope,
        "TextDecoder",
        decoder_ctor,
        &[
            ("encoding", decoder_encoding.map_fn_to()),
            ("fatal", decoder_fatal.map_fn_to()),
            ("ignoreBOM", decoder_ignore_bom.map_fn_to()),
        ],
        &[("decode", decode.map_fn_to(), 0)],
    );
    for (name, f) in [("TextEncoder", encoder), ("TextDecoder", decoder)] {
        if let (Some(key), Some(f)) = (v8::String::new(scope, name), f) {
            global.define_own_property(scope, key.into(), f.into(), v8::PropertyAttribute::DONT_ENUM);
        }
    }
}
