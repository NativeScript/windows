//! V8 fast API overloads for WinRT methods (static and instance) with simple signatures:
//! numbers, booleans, strings and runtime objects in, a number, boolean or nothing out.
//!
//! The overload has no fallback, so a method qualifies only when every parameter is one of
//! those, decided from metadata when the function template is built.

use crate::method_call::{MethodCall, PointerPlan};
use crate::value::{ffi_parse_query_interface_arg, StringRef};
use crate::win32_call::{call_registers, Kind, MAX_ARGS};
use crate::DeclarationFFI;
use metadata::declarations::method_declaration::MethodDeclaration;
use metadata::declarations::parameter_declaration::ParameterDeclaration;
use metadata::signature::Signature;
use smallvec::SmallVec;
use std::cell::Cell;
use std::collections::HashMap;
use std::ffi::c_void;
use std::sync::{Mutex, OnceLock};
use v8::fast_api::{CFunction, CFunctionInfo, CTypeInfo, FastApiCallbackOptions, Int64Representation, Type as CType};
use windows::core::GUID;

#[derive(Clone, Copy)]
enum Param {
    Number(Kind),
    Bool,
    Str,
    Object(GUID),
}

#[derive(Clone, Copy, PartialEq)]
enum Ret {
    Void,
    Bool,
    I32,
    U32,
    F32,
    F64,
}

impl Ret {
    fn ctype(self) -> CType {
        match self {
            Ret::Void => CType::Void,
            Ret::Bool => CType::Bool,
            Ret::I32 => CType::Int32,
            Ret::U32 => CType::Uint32,
            Ret::F32 | Ret::F64 => CType::Float64,
        }
    }
}

/// One method's fast path, kept in its `DeclarationFFI`.
pub(crate) struct FastMethod {
    /// Called on the receiver (`this`) rather than the class factory.
    instance: bool,
    params: SmallVec<[Param; 6]>,
    kinds: SmallVec<[Kind; MAX_ARGS]>,
    ret: Ret,
    slot: Cell<Option<(GUID, usize)>>,
}

fn param_of(signature: &str, parameter: &ParameterDeclaration) -> Option<Param> {
    Some(match signature {
        "Int32" => Param::Number(Kind::I32),
        "UInt32" => Param::Number(Kind::U32),
        "Single" => Param::Number(Kind::F32),
        "Double" => Param::Number(Kind::F64),
        "Boolean" => Param::Bool,
        "String" => Param::Str,
        _ => match PointerPlan::for_parameter(signature, parameter, &[], true) {
            PointerPlan::Interface(iid) => Param::Object(iid),
            _ => return None,
        },
    })
}

fn ret_of(signature: &str) -> Option<Ret> {
    Some(match signature {
        "Void" | "" => Ret::Void,
        "Boolean" => Ret::Bool,
        "Int32" => Ret::I32,
        "UInt32" => Ret::U32,
        "Single" => Ret::F32,
        "Double" => Ret::F64,
        _ => return None,
    })
}

/// The fast path for `method`, when its signature qualifies.
pub(crate) fn plan(method: &MethodDeclaration, instance: bool) -> Option<FastMethod> {
    let parameters = method.parameters();
    // The words are `this`, the parameters and the return slot.
    if parameters.len() + 2 > MAX_ARGS {
        return None;
    }
    let mut params = SmallVec::new();
    for parameter in parameters.iter() {
        if parameter.is_out() {
            return None;
        }
        let metadata = parameter.metadata()?;
        let signature = Signature::to_string(metadata, &parameter.type_());
        params.push(param_of(signature.trim(), parameter)?);
    }
    let return_type = Signature::to_string(method.metadata()?, &method.return_type());
    let ret = ret_of(return_type.trim())?;
    let mut kinds: SmallVec<[Kind; MAX_ARGS]> = SmallVec::new();
    kinds.push(Kind::Pointer);
    for p in &params {
        kinds.push(match p {
            Param::Number(kind) => *kind,
            Param::Bool => Kind::U8,
            Param::Str | Param::Object(_) => Kind::Pointer,
        });
    }
    if ret != Ret::Void {
        kinds.push(Kind::Pointer);
    }
    Some(FastMethod { instance, params, kinds, ret, slot: Cell::new(None) })
}

struct Info(&'static CFunctionInfo);
unsafe impl Send for Info {}
unsafe impl Sync for Info {}

fn info(arity: usize, ret: CType) -> &'static CFunctionInfo {
    static INFOS: OnceLock<Mutex<HashMap<(usize, u8), Info>>> = OnceLock::new();
    let mut infos = INFOS.get_or_init(Default::default).lock().unwrap();
    infos
        .entry((arity, ret as u8))
        .or_insert_with(|| {
            let mut types = vec![CType::V8Value.as_info()];
            types.extend((0..arity).map(|_| CType::V8Value.as_info()));
            types.push(CType::CallbackOptions.as_info());
            let types: &'static [CTypeInfo] = Box::leak(types.into_boxed_slice());
            Info(Box::leak(Box::new(CFunctionInfo::new(ret.as_info(), types, Int64Representation::Number))))
        })
        .0
}

#[inline(always)]
unsafe fn local_from_raw(raw: u64) -> v8::Local<'static, v8::Value> {
    unsafe { std::mem::transmute::<u64, v8::Local<'static, v8::Value>>(raw) }
}

fn throw(scope: &mut v8::PinScope<'_, '_>, message: &str) {
    if let Some(msg) = v8::String::new(scope, message) {
        let err = v8::Exception::error(scope, msg);
        scope.throw_exception(err);
    }
}

#[inline(never)]
unsafe fn invoke(recv: u64, opts: *mut FastApiCallbackOptions, raw: &[u64]) -> u64 {
    let opts = unsafe { &*opts };
    v8::callback_scope!(unsafe scope, opts);
    let ext = unsafe { v8::Local::<v8::External>::cast_unchecked(opts.data) };
    let dec = unsafe { &*(ext.value() as *const DeclarationFFI) };
    let Some(fs) = dec.fast.as_deref() else { return 0 };
    // The interface and vtable slot: the receiver's for an instance method (as the slow
    // callback resolves them), else the static call prepared on the class factory.
    let _call: Option<MethodCall>;
    let (interface, func) = if fs.instance {
        let recv = unsafe { local_from_raw(recv) };
        let Ok(this) = v8::Local::<v8::Object>::try_from(recv) else {
            throw(scope, "Illegal invocation");
            return 0;
        };
        // A wrapper receiver once the slot is known: the interface pointer is borrowed from
        // the wrapper's QI cache (alive while `this` is), the function read from its vtable.
        let wrapper = fs.slot.get().and_then(|slot| Some((crate::ns_proxy::this_wrapper(scope, this)?, slot)));
        if let Some((ffi, (iid, index))) = wrapper {
            _call = None;
            let Some(instance) = ffi.instance.as_ref() else { return 0 };
            let Some(ptr) = ffi.qi.interface(instance, &iid) else {
                throw(scope, "The object does not implement this method's interface");
                return 0;
            };
            let vtable = unsafe { *(ptr as *const *const *mut c_void) };
            (ptr, unsafe { *vtable.add(index) })
        } else {
            let lock = dec.read();
            let Some(method) = lock.as_any().downcast_ref::<MethodDeclaration>() else { return 0 };
            let Some(call) = crate::ns_proxy::receiver_method_call(scope, this, dec, method, method.is_sealed()) else {
                return 0;
            };
            drop(lock);
            if call.init_failed() {
                throw(scope, "The object does not implement this method's interface");
                return 0;
            }
            fs.slot.set(call.slot());
            let target = (call.raw_interface(), call.vtable_func());
            _call = Some(call);
            target
        }
    } else {
        _call = None;
        let prepared = match dec.prepared_method.get() {
            Some(p) => p,
            None => {
                let lock = dec.read();
                let Some(method) = lock.as_any().downcast_ref::<MethodDeclaration>() else { return 0 };
                let factory = match crate::resolve_class_factory_from_parent(dec) {
                    Ok(f) => f,
                    Err(e) => {
                        throw(scope, &format!("Failed to resolve WinRT static method factory: {}", e.message()));
                        return 0;
                    }
                };
                let Some(prepared) = MethodCall::prepare(method, method.is_sealed(), factory, false) else {
                    throw(scope, "Failed to prepare WinRT static method");
                    return 0;
                };
                drop(lock);
                let _ = dec.prepared_method.set(prepared);
                dec.prepared_method.get().unwrap()
            }
        };
        (prepared.raw_interface(), prepared.func())
    };
    let mut words = [0u64; MAX_ARGS];
    words[0] = interface as u64;
    let mut refs: SmallVec<[StringRef; 2]> = SmallVec::new();
    let mut guards: SmallVec<[windows::core::IUnknown; 2]> = SmallVec::new();
    for (i, p) in fs.params.iter().enumerate() {
        let v = unsafe { local_from_raw(raw[i]) };
        words[i + 1] = match p {
            Param::Number(kind) => kind.word_from_f64(v.number_value(scope).unwrap_or(0.0)),
            Param::Bool => v.boolean_value(scope) as u64,
            Param::Str => {
                let Some(s) = v.to_string(scope) else { return 0 };
                refs.push(StringRef::default());
                refs.last_mut().unwrap().reference(scope, s) as u64
            }
            Param::Object(iid) => match ffi_parse_query_interface_arg(scope, v, iid) {
                Ok((nv, guard)) => {
                    guards.extend(guard);
                    unsafe { nv.pointer as u64 }
                }
                Err(e) => {
                    throw(scope, &format!("argument {}: {e}", i + 1));
                    return 0;
                }
            },
        };
    }
    let mut out = 0u64;
    let arity = fs.kinds.len();
    if fs.ret != Ret::Void {
        words[arity - 1] = &mut out as *mut u64 as u64;
    }
    let hr = unsafe { call_registers(func as usize, &fs.kinds, &words, false) } as i32;
    drop(guards);
    if hr < 0 {
        throw(scope, &crate::error::format_hresult_message(windows::core::HRESULT(hr)));
        return 0;
    }
    match fs.ret {
        Ret::Void => 0,
        Ret::Bool => (out as u8 != 0) as u64,
        Ret::I32 | Ret::U32 => out as u32 as u64,
        Ret::F32 => (f32::from_bits(out as u32) as f64).to_bits(),
        Ret::F64 => out,
    }
}

macro_rules! trampolines {
    ($($int:ident, $float:ident ($($a:ident),*);)*) => {
        $(
            unsafe extern "C" fn $int(recv: u64, $($a: u64,)* opts: *mut FastApiCallbackOptions) -> u64 {
                unsafe { invoke(recv, opts, &[$($a),*]) }
            }
            unsafe extern "C" fn $float(recv: u64, $($a: u64,)* opts: *mut FastApiCallbackOptions) -> f64 {
                f64::from_bits(unsafe { invoke(recv, opts, &[$($a),*]) })
            }
        )*
        const INT: [*const c_void; 7] = [$($int as *const c_void),*];
        const FLOAT: [*const c_void; 7] = [$($float as *const c_void),*];
    };
}

trampolines! {
    int0, float0 ();
    int1, float1 (a);
    int2, float2 (a, b);
    int3, float3 (a, b, c);
    int4, float4 (a, b, c, d);
    int5, float5 (a, b, c, d, e);
    int6, float6 (a, b, c, d, e, f);
}

struct Overloads(&'static [CFunction]);
unsafe impl Send for Overloads {}

/// The fast overload for a planned method; the template's data stays its `DeclarationFFI`.
/// V8 keeps a pointer to a template's overloads, so they must be `'static`: one leaked slice
/// per arity and return type, like `info`.
pub(crate) fn overloads(fs: &FastMethod) -> &'static [CFunction] {
    static OVERLOADS: OnceLock<Mutex<HashMap<(usize, u8), Overloads>>> = OnceLock::new();
    let arity = fs.params.len();
    let ret = fs.ret.ctype();
    let mut all = OVERLOADS.get_or_init(Default::default).lock().unwrap();
    all.entry((arity, ret as u8))
        .or_insert_with(|| {
            let address = if matches!(ret, CType::Float64) { FLOAT[arity] } else { INT[arity] };
            Overloads(Box::leak(Box::new([CFunction::new(address, info(arity, ret))])))
        })
        .0
}
