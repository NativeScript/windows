//! V8 fast API overloads for WinRT methods (static and instance) with simple signatures:
//! numbers, booleans, strings and runtime objects in, a number, boolean or nothing out.
//!
//! The overload has no fallback, so a method qualifies only when every parameter is one of
//! those, decided from metadata when the function template is built. A method that returns a
//! string or an object can't have one (a fast call can't allocate), but its slow callback takes
//! the same short path through [`call_slow`], as does a fast method called from unoptimized code.
//! Both try [`lean`] first, which makes an ordinary call without a handle scope, and leave the rest
//! to [`run`].

use crate::method_call::{MethodCall, PointerPlan, PreparedCall};
use crate::ns_proxy::attached_state;
use crate::value::{ffi_parse_query_interface_arg, StringRef};
use crate::win32_call::{call_registers, Kind, MAX_ARGS};
use crate::{DeclarationFFI, ReturnKind};
use metadata::declarations::method_declaration::MethodDeclaration;
use metadata::declarations::parameter_declaration::ParameterDeclaration;
use metadata::signature::Signature;
use smallvec::SmallVec;
use std::cell::{Cell, OnceCell};
use std::collections::HashMap;
use std::ffi::c_void;
use std::sync::{Mutex, OnceLock};
use v8::fast_api::{CFunction, CFunctionInfo, CTypeInfo, FastApiCallbackOptions, Int64Representation, Type as CType};
use windows::core::GUID;
use windows::Win32::System::WinRT::{WindowsCreateStringReference, HSTRING_HEADER};

#[derive(Clone, Copy)]
enum Param {
    Number(Kind),
    Bool,
    Str,
    Object(GUID),
}

enum Ret {
    Void,
    Bool,
    I32,
    U32,
    F32,
    F64,
    Str,
    Object(ReturnKind),
}

impl Ret {
    /// The fast overload's return type, or `None` when only the slow callback can return it.
    fn ctype(&self) -> Option<CType> {
        Some(match self {
            Ret::Void => CType::Void,
            Ret::Bool => CType::Bool,
            Ret::I32 => CType::Int32,
            Ret::U32 => CType::Uint32,
            Ret::F32 | Ret::F64 => CType::Float64,
            Ret::Str | Ret::Object(_) => return None,
        })
    }
}

/// One method's fast path.
pub(crate) struct FastMethod {
    method: MethodDeclaration,
    /// Called on the receiver (`this`) rather than the class factory.
    instance: bool,
    params: SmallVec<[Param; 6]>,
    kinds: SmallVec<[Kind; MAX_ARGS]>,
    /// At most four words, none of them a float: any such call fits one function type.
    plain_words: bool,
    ret: Ret,
    slot: Cell<Option<(GUID, usize)>>,
    /// Static methods: the call resolved on the class factory.
    prepared: OnceCell<PreparedCall>,
}

/// The fast paths of a JS function, kept in its `DeclarationFFI`: one per argument count, since
/// V8 picks the overload whose arity matches the call.
pub(crate) struct FastSet(SmallVec<[FastMethod; 2]>);

impl FastSet {
    pub(crate) fn single(method: FastMethod) -> Self {
        Self(smallvec::smallvec![method])
    }

    #[inline]
    fn for_arity(&self, arity: usize) -> Option<&FastMethod> {
        self.0.iter().find(|f| f.params.len() == arity)
    }
}

/// Fast paths for `bound` and its same-name overloads. An argument count that more than one
/// overload could mean is left to the slow path, which picks by argument type.
pub(crate) fn plan_overloads(bound: &MethodDeclaration, instance: bool) -> Option<FastSet> {
    let Some(siblings) = crate::class_helpers::overload_siblings(bound) else {
        return plan(bound, instance).map(FastSet::single);
    };
    let set: SmallVec<[FastMethod; 2]> = siblings
        .methods()
        .iter()
        .filter_map(|m| plan(m, instance))
        .filter(|f| siblings.matching(f.params.len()) == 1)
        .collect();
    (!set.is_empty()).then_some(FastSet(set))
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
        "String" => Ret::Str,
        _ => match crate::classify_return(signature, false) {
            kind @ (ReturnKind::Object { .. } | ReturnKind::InterfaceObject { .. } | ReturnKind::DynamicObject) => {
                Ret::Object(kind)
            }
            _ => return None,
        },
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
    if !matches!(ret, Ret::Void) {
        kinds.push(Kind::Pointer);
    }
    let plain_words = kinds.len() <= 4 && !kinds.iter().any(|k| k.is_float());
    Some(FastMethod {
        method: method.clone(),
        instance,
        params,
        kinds,
        plain_words,
        ret,
        slot: Cell::new(None),
        prepared: OnceCell::new(),
    })
}

/// Methods up to this arity take numbers as doubles and booleans as bits. Longer ones take values,
/// since every parameter doubles the number of trampolines.
const MAX_TYPED: usize = 3;

struct Info(&'static CFunctionInfo);
unsafe impl Send for Info {}
unsafe impl Sync for Info {}

/// One overload's C signature: its parameters after the receiver, then the return type.
type CSignature = SmallVec<[CType; 8]>;

impl FastMethod {
    fn c_signature(&self) -> Option<CSignature> {
        let ret = self.ret.ctype()?;
        let typed = self.params.len() <= MAX_TYPED;
        let mut signature: CSignature = self
            .params
            .iter()
            .map(|p| match p {
                Param::Number(_) if typed => CType::Float64,
                Param::Bool if typed => CType::Bool,
                _ => CType::V8Value,
            })
            .collect();
        signature.push(ret);
        Some(signature)
    }
}

fn key_of(signature: &CSignature) -> SmallVec<[u8; 8]> {
    signature.iter().map(|t| *t as u8).collect()
}

fn info(signature: &CSignature) -> &'static CFunctionInfo {
    static INFOS: OnceLock<Mutex<HashMap<SmallVec<[u8; 8]>, Info>>> = OnceLock::new();
    let mut infos = INFOS.get_or_init(Default::default).lock().unwrap();
    infos
        .entry(key_of(signature))
        .or_insert_with(|| {
            let (ret, params) = signature.split_last().unwrap();
            let mut types = vec![CType::V8Value.as_info()];
            types.extend(params.iter().map(|t| t.as_info()));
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

#[cold]
fn throw_hresult(scope: &mut v8::PinScope<'_, '_>, hr: i32) {
    throw(scope, &crate::error::format_hresult_message(windows::core::HRESULT(hr)));
}

/// Calls `fs` with `arg(i)` for each parameter: the raw return word, or `None` once a JS
/// exception is thrown.
unsafe fn run<'s, 'a>(
    scope: &mut v8::PinScope<'s, '_>,
    dec: &DeclarationFFI,
    fs: &FastMethod,
    recv: v8::Local<'a, v8::Value>,
    arg: impl Fn(usize) -> v8::Local<'a, v8::Value>,
) -> Option<u64> {
    // The interface and vtable slot: the receiver's for an instance method (as the slow
    // callback resolves them), else the static call prepared on the class factory.
    let _call: Option<MethodCall>;
    let (interface, func) = if fs.instance {
        let Ok(this) = v8::Local::<v8::Object>::try_from(recv) else {
            throw(scope, "Illegal invocation");
            return None;
        };
        // A wrapper receiver once the slot is known: the interface pointer is borrowed from
        // the wrapper's QI cache (alive while `this` is), the function read from its vtable.
        let wrapper = fs.slot.get().and_then(|slot| Some((crate::ns_proxy::this_wrapper(scope, this)?, slot)));
        if let Some((ffi, (iid, index))) = wrapper {
            _call = None;
            let instance = ffi.instance.as_ref()?;
            let Some(ptr) = ffi.qi.interface(instance, &iid) else {
                throw(scope, "The object does not implement this method's interface");
                return None;
            };
            let vtable = unsafe { *(ptr as *const *const *mut c_void) };
            (ptr, unsafe { *vtable.add(index) })
        } else {
            let method = &fs.method;
            let call = crate::ns_proxy::receiver_method_call(scope, this, dec, method, method.is_sealed())?;
            if call.init_failed() {
                throw(scope, "The object does not implement this method's interface");
                return None;
            }
            fs.slot.set(call.slot());
            let target = (call.raw_interface(), call.vtable_func());
            _call = Some(call);
            target
        }
    } else {
        _call = None;
        let prepared = match fs.prepared.get() {
            Some(p) => p,
            None => {
                let method = &fs.method;
                let factory = match crate::resolve_class_factory_from_parent(dec) {
                    Ok(f) => f,
                    Err(e) => {
                        throw(scope, &format!("Failed to resolve WinRT static method factory: {}", e.message()));
                        return None;
                    }
                };
                let Some(prepared) = MethodCall::prepare(method, method.is_sealed(), factory, false) else {
                    throw(scope, "Failed to prepare WinRT static method");
                    return None;
                };
                fs.prepared.get_or_init(|| prepared)
            }
        };
        (prepared.raw_interface(), prepared.func())
    };
    let mut words = [0u64; MAX_ARGS];
    words[0] = interface as u64;
    let mut refs: SmallVec<[StringRef; 2]> = SmallVec::new();
    let mut guards: SmallVec<[windows::core::IUnknown; 2]> = SmallVec::new();
    for (i, p) in fs.params.iter().enumerate() {
        let v = arg(i);
        words[i + 1] = match p {
            Param::Number(kind) => kind.word_from_f64(v.number_value(scope).unwrap_or(0.0)),
            Param::Bool => v.boolean_value(scope) as u64,
            Param::Str => {
                let s = v.to_string(scope)?;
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
                    return None;
                }
            },
        };
    }
    let mut out = 0u64;
    let arity = fs.kinds.len();
    if !matches!(fs.ret, Ret::Void) {
        words[arity - 1] = &mut out as *mut u64 as u64;
    }
    let hr = unsafe { call_registers(func as usize, &fs.kinds, &words, false) } as i32;
    drop(guards);
    if hr < 0 {
        throw_hresult(scope, hr);
        return None;
    }
    Some(out)
}

/// Where a call's arguments come from. `None` leaves the argument, and so the call, to [`run`] or
/// the generic path.
trait Args {
    fn number(&self, i: usize) -> Option<f64>;
    fn boolean(&self, i: usize) -> Option<bool>;
    fn value(&self, i: usize) -> v8::Local<'_, v8::Value>;
}

/// A fast call's argument registers, `typed` as [`FastMethod::c_signature`] says.
struct Registers<'a> {
    raw: &'a [u64],
    typed: bool,
}

impl Args for Registers<'_> {
    #[inline(always)]
    fn number(&self, i: usize) -> Option<f64> {
        if self.typed { Some(f64::from_bits(self.raw[i])) } else { plain_number(self.value(i)) }
    }
    #[inline(always)]
    fn boolean(&self, i: usize) -> Option<bool> {
        if self.typed { Some(self.raw[i] as u8 != 0) } else { plain_boolean(self.value(i)) }
    }
    #[inline(always)]
    fn value(&self, i: usize) -> v8::Local<'_, v8::Value> {
        unsafe { local_from_raw(self.raw[i]) }
    }
}

impl Args for v8::FunctionCallbackArguments<'_> {
    #[inline(always)]
    fn number(&self, i: usize) -> Option<f64> {
        plain_number(self.get(i as i32))
    }
    #[inline(always)]
    fn boolean(&self, i: usize) -> Option<bool> {
        plain_boolean(self.get(i as i32))
    }
    #[inline(always)]
    fn value(&self, i: usize) -> v8::Local<'_, v8::Value> {
        self.get(i as i32)
    }
}

#[inline(always)]
fn plain_number(v: v8::Local<v8::Value>) -> Option<f64> {
    v.is_number().then(|| unsafe { v8::Local::<v8::Number>::cast_unchecked(v) }.value())
}

#[inline(always)]
fn plain_boolean(v: v8::Local<v8::Value>) -> Option<bool> {
    v.is_boolean().then(|| v.is_true())
}

/// Fast-pass HSTRINGs over short strings copied to the stack. They must not move once made.
struct Strings {
    slots: [std::mem::MaybeUninit<(HSTRING_HEADER, [u16; Self::LEN])>; 2],
    used: usize,
}

impl Strings {
    const LEN: usize = 64;

    #[inline(always)]
    fn new() -> Self {
        Self { slots: [const { std::mem::MaybeUninit::uninit() }; 2], used: 0 }
    }

    #[inline]
    fn reference(&mut self, isolate: &v8::Isolate, v: v8::Local<v8::Value>) -> Option<u64> {
        if !v.is_string() {
            return None;
        }
        let s = unsafe { v8::Local::<v8::String>::cast_unchecked(v) };
        let len = s.length();
        if len == 0 {
            return Some(0);
        }
        if len >= Self::LEN {
            return None;
        }
        let slot = self.slots.get_mut(self.used)?.as_mut_ptr();
        self.used += 1;
        let mut handle = std::mem::MaybeUninit::<windows::core::HSTRING>::zeroed();
        unsafe {
            let text = &raw mut (*slot).1 as *mut u16;
            s.write_v2(isolate, 0, std::slice::from_raw_parts_mut(text, len), v8::WriteFlags::empty());
            text.add(len).write(0);
            let header = &raw mut (*slot).0;
            WindowsCreateStringReference(windows::core::PCWSTR(text), len as u32, header, handle.as_mut_ptr()).ok()?;
            // A reference is never released, so the owning wrapper is not kept.
            Some(handle.as_ptr().cast::<u64>().read())
        }
    }
}

/// How a call without a handle scope ended.
enum Lean {
    /// Something needs the full path; nothing was called.
    Skip,
    /// The raw return word.
    Done(u64),
    Failed(i32),
}

/// The call when nothing about it needs V8 handles: a method that was called before, on a wrapper,
/// with plain arguments. Everything else is left to [`run`].
#[inline(always)]
unsafe fn lean(isolate: &mut v8::Isolate, fs: &FastMethod, this: v8::Local<v8::Object>, args: &impl Args) -> Lean {
    let (interface, func) = if fs.instance {
        let Some((iid, index)) = fs.slot.get() else { return Lean::Skip };
        let Some(ffi) = attached_state(isolate, this) else { return Lean::Skip };
        let Some(ptr) = ffi.instance.as_ref().and_then(|instance| ffi.qi.interface(instance, &iid)) else {
            return Lean::Skip;
        };
        let vtable = unsafe { *(ptr as *const *const *mut c_void) };
        (ptr, unsafe { *vtable.add(index) })
    } else {
        let Some(prepared) = fs.prepared.get() else { return Lean::Skip };
        (prepared.raw_interface(), prepared.func())
    };
    let mut words = [0u64; MAX_ARGS];
    words[0] = interface as u64;
    let mut strings = Strings::new();
    for (i, p) in fs.params.iter().enumerate() {
        let word = match p {
            Param::Number(kind) => args.number(i).map(|n| kind.word_from_f64(n)),
            Param::Bool => args.boolean(i).map(|b| b as u64),
            Param::Str => strings.reference(isolate, args.value(i)),
            Param::Object(iid) => borrowed_interface(isolate, args.value(i), iid),
        };
        let Some(word) = word else { return Lean::Skip };
        words[i + 1] = word;
    }
    let mut out = 0u64;
    if !matches!(fs.ret, Ret::Void) {
        words[fs.kinds.len() - 1] = &mut out as *mut u64 as u64;
    }
    let hr = if fs.plain_words {
        let call: unsafe extern "system" fn(u64, u64, u64, u64) -> i32 = unsafe { std::mem::transmute(func) };
        unsafe { call(words[0], words[1], words[2], words[3]) }
    } else {
        unsafe { call_registers(func as usize, &fs.kinds, &words, false) as i32 }
    };
    if hr < 0 { Lean::Failed(hr) } else { Lean::Done(out) }
}

/// An object argument's interface, borrowed from its wrapper's QI cache: the caller's frame keeps
/// the wrapper alive for the call.
#[inline]
fn borrowed_interface(isolate: &mut v8::Isolate, v: v8::Local<v8::Value>, iid: &GUID) -> Option<u64> {
    if v.is_null_or_undefined() {
        return Some(0);
    }
    let ffi = attached_state(isolate, v8::Local::<v8::Object>::try_from(v).ok()?)?;
    Some(ffi.qi.interface(ffi.instance.as_ref()?, iid)? as u64)
}

/// The raw return word as V8 takes it from a fast call.
#[inline(always)]
fn fast_return(ret: &Ret, out: u64) -> u64 {
    match ret {
        Ret::Void | Ret::Str | Ret::Object(_) => 0,
        Ret::Bool => (out as u8 != 0) as u64,
        Ret::I32 | Ret::U32 => out as u32 as u64,
        Ret::F32 => (f32::from_bits(out as u32) as f64).to_bits(),
        Ret::F64 => out,
    }
}

#[inline(always)]
unsafe fn invoke(recv: u64, opts: *mut FastApiCallbackOptions, raw: &[u64], typed: bool) -> u64 {
    let opts = unsafe { &mut *opts };
    let ext = unsafe { v8::Local::<v8::External>::cast_unchecked(opts.data) };
    let dec = unsafe { &*(ext.value() as *const DeclarationFFI) };
    let Some(fs) = dec.fast.as_deref().and_then(|set| set.for_arity(raw.len())) else { return 0 };
    let this = v8::Local::<v8::Object>::try_from(unsafe { local_from_raw(recv) });
    if let Ok(this) = this {
        match unsafe { lean(opts.isolate_unchecked_mut(), fs, this, &Registers { raw, typed }) } {
            Lean::Done(out) => return fast_return(&fs.ret, out),
            Lean::Failed(hr) => return unsafe { fast_failure(opts, hr) },
            Lean::Skip => {}
        }
    }
    unsafe { invoke_full(recv, opts, dec, fs, raw, typed) }
}

#[cold]
#[inline(never)]
unsafe fn fast_failure(opts: &FastApiCallbackOptions, hr: i32) -> u64 {
    v8::callback_scope!(unsafe scope, opts);
    throw_hresult(scope, hr);
    0
}

#[inline(never)]
unsafe fn invoke_full(
    recv: u64,
    opts: &FastApiCallbackOptions,
    dec: &DeclarationFFI,
    fs: &FastMethod,
    raw: &[u64],
    typed: bool,
) -> u64 {
    v8::callback_scope!(unsafe scope, opts);
    let mut values: SmallVec<[v8::Local<v8::Value>; 6]> = SmallVec::new();
    for (p, &word) in fs.params.iter().zip(raw) {
        values.push(match p {
            Param::Number(_) if typed => v8::Number::new(scope, f64::from_bits(word)).into(),
            Param::Bool if typed => v8::Boolean::new(scope, word as u8 != 0).into(),
            _ => unsafe { local_from_raw(word) },
        });
    }
    let recv = unsafe { local_from_raw(recv) };
    match unsafe { run(scope, dec, fs, recv, |i| values[i]) } {
        Some(out) => fast_return(&fs.ret, out),
        None => 0,
    }
}

/// `callback`, tried after a [`lean`] call that opens no scope. Only for callbacks whose data is a
/// `DeclarationFFI`.
pub(crate) fn lean_first<F: v8::MapFnTo<v8::FunctionCallback>>(_callback: F) -> v8::FunctionCallback {
    extern "C" fn callback<F: v8::MapFnTo<v8::FunctionCallback>>(info: *const v8::FunctionCallbackInfo) {
        if !call_lean(unsafe { &*info }) {
            unsafe { F::mapping()(info) }
        }
    }
    callback::<F>
}

/// A slow callback's call as a [`lean`] one: false when nothing was called.
#[inline(always)]
pub(crate) fn call_lean(info: &v8::FunctionCallbackInfo) -> bool {
    let mut parts = info.get_parts();
    let args = v8::FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let ext = unsafe { v8::Local::<v8::External>::cast_unchecked(parts.data) };
    let dec = unsafe { &*(ext.value() as *const DeclarationFFI) };
    let Some(fs) = dec.fast.as_deref().and_then(|set| set.for_arity(parts.length as usize)) else { return false };
    // Making a string or a wrapper needs a scope.
    if matches!(fs.ret, Ret::Str | Ret::Object(_)) {
        return false;
    }
    // Not `args.get_isolate()`: v8 158 casts the isolate's address to a reference to its `Isolate`.
    let isolate = unsafe { v8::Isolate::ref_from_raw_isolate_ptr_mut(&mut parts.isolate) };
    match unsafe { lean(isolate, fs, args.this(), &args) } {
        Lean::Skip => return false,
        Lean::Failed(hr) => {
            v8::callback_scope!(unsafe scope, info);
            throw_hresult(scope, hr);
        }
        Lean::Done(out) => set_plain_return(&mut parts.return_value, &fs.ret, out),
    }
    true
}

#[inline(always)]
fn set_plain_return(retval: &mut v8::ReturnValue<'_>, ret: &Ret, out: u64) {
    match ret {
        Ret::Void | Ret::Str | Ret::Object(_) => {}
        Ret::Bool => retval.set_bool(out as u8 != 0),
        Ret::I32 => retval.set_int32(out as u32 as i32),
        Ret::U32 => retval.set_uint32(out as u32),
        Ret::F32 => retval.set_double(f32::from_bits(out as u32) as f64),
        Ret::F64 => retval.set_double(f64::from_bits(out)),
    }
}

/// The slow callback's short path: a call with exactly the planned arguments runs like a fast
/// one, whatever it returns. False when the generic path has to take the call.
pub(crate) fn call_slow(
    scope: &mut v8::PinScope<'_, '_>,
    args: &v8::FunctionCallbackArguments<'_>,
    retval: &mut v8::ReturnValue<'_>,
    dec: &DeclarationFFI,
) -> bool {
    let arity = args.length() as usize;
    let Some(fs) = dec.fast.as_deref().and_then(|set| set.for_arity(arity)) else { return false };
    match unsafe { lean(scope, fs, args.this(), args) } {
        Lean::Done(out) => {
            set_return(scope, retval, dec, fs, out);
            return true;
        }
        Lean::Failed(hr) => {
            throw_hresult(scope, hr);
            return true;
        }
        Lean::Skip => {}
    }
    // Anything the generic path would convert differently, or reject, stays there.
    let plain = fs.params.iter().enumerate().all(|(i, p)| {
        let v = args.get(i as i32);
        match p {
            Param::Number(_) => v.is_number(),
            Param::Bool => v.is_boolean(),
            Param::Str => v.is_string(),
            Param::Object(_) => v.is_object(),
        }
    });
    if !plain || (fs.instance && crate::ns_proxy::this_wrapper(scope, args.this()).is_none()) {
        return false;
    }
    let Some(out) = (unsafe { run(scope, dec, fs, args.this().into(), |i| args.get(i as i32)) }) else {
        return true;
    };
    set_return(scope, retval, dec, fs, out);
    true
}

fn set_return(
    scope: &mut v8::PinScope<'_, '_>,
    retval: &mut v8::ReturnValue<'_>,
    dec: &DeclarationFFI,
    fs: &FastMethod,
    out: u64,
) {
    match &fs.ret {
        // The slot holds a new HSTRING, which the conversion takes and frees.
        Ret::Str => retval.set(unsafe {
            crate::value::read_value_from_ptr(&out as *const u64 as *const c_void, scope, crate::value::NativeType::String)
        }),
        Ret::Object(kind) => retval.set(crate::return_value_from_kind(kind, out as *mut c_void, dec.parent.clone(), scope)),
        ret => set_plain_return(retval, ret, out),
    }
}

trait Register {
    fn word(self) -> u64;
}
impl Register for u64 {
    #[inline(always)]
    fn word(self) -> u64 {
        self
    }
}
impl Register for f64 {
    #[inline(always)]
    fn word(self) -> u64 {
        self.to_bits()
    }
}

// One pair per arity and choice of floating-point parameters (`doubles` has a bit for each): the
// variant returning in an integer register and the one returning a double.
macro_rules! trampolines {
    ($($int:ident, $float:ident ($typed:literal, $doubles:literal; $($a:ident: $t:ty),*);)*) => {
        $(
            unsafe extern "C" fn $int(recv: u64, $($a: $t,)* opts: *mut FastApiCallbackOptions) -> u64 {
                unsafe { invoke(recv, opts, &[$($a.word()),*], $typed) }
            }
            unsafe extern "C" fn $float(recv: u64, $($a: $t,)* opts: *mut FastApiCallbackOptions) -> f64 {
                f64::from_bits(unsafe { invoke(recv, opts, &[$($a.word()),*], $typed) })
            }
        )*
        fn trampoline(arity: usize, doubles: usize, float: bool) -> *const c_void {
            $({
                const ARITY: usize = <[&str]>::len(&[$(stringify!($a)),*]);
                if (arity, doubles) == (ARITY, $doubles) {
                    return if float { $float as *const c_void } else { $int as *const c_void };
                }
            })*
            unreachable!("no trampoline for {arity} parameters")
        }
    };
}

trampolines! {
    int_, float_ (true, 0;);
    int_i, float_i (true, 0b0; a: u64);
    int_d, float_d (true, 0b1; a: f64);
    int_ii, float_ii (true, 0b00; a: u64, b: u64);
    int_di, float_di (true, 0b01; a: f64, b: u64);
    int_id, float_id (true, 0b10; a: u64, b: f64);
    int_dd, float_dd (true, 0b11; a: f64, b: f64);
    int_iii, float_iii (true, 0b000; a: u64, b: u64, c: u64);
    int_dii, float_dii (true, 0b001; a: f64, b: u64, c: u64);
    int_idi, float_idi (true, 0b010; a: u64, b: f64, c: u64);
    int_ddi, float_ddi (true, 0b011; a: f64, b: f64, c: u64);
    int_iid, float_iid (true, 0b100; a: u64, b: u64, c: f64);
    int_did, float_did (true, 0b101; a: f64, b: u64, c: f64);
    int_idd, float_idd (true, 0b110; a: u64, b: f64, c: f64);
    int_ddd, float_ddd (true, 0b111; a: f64, b: f64, c: f64);
    int4, float4 (false, 0; a: u64, b: u64, c: u64, d: u64);
    int5, float5 (false, 0; a: u64, b: u64, c: u64, d: u64, e: u64);
    int6, float6 (false, 0; a: u64, b: u64, c: u64, d: u64, e: u64, f: u64);
}

struct Overloads(&'static [CFunction]);
unsafe impl Send for Overloads {}

/// The fast overloads of a planned function, one per arity; the template's data stays its
/// `DeclarationFFI`. V8 keeps a pointer to a template's overloads, so they must be `'static`: one
/// leaked slice per combination of signatures, like `info`. V8 only takes an overload whose arity
/// matches the call, so the methods that can't be fast are just left out.
pub(crate) fn overloads(set: &FastSet) -> Option<&'static [CFunction]> {
    static OVERLOADS: OnceLock<Mutex<HashMap<Vec<SmallVec<[u8; 8]>>, Overloads>>> = OnceLock::new();
    let signatures: SmallVec<[CSignature; 2]> = set.0.iter().filter_map(FastMethod::c_signature).collect();
    if signatures.is_empty() {
        return None;
    }
    let key = signatures.iter().map(key_of).collect();
    let mut all = OVERLOADS.get_or_init(Default::default).lock().unwrap();
    let overloads = all.entry(key).or_insert_with(|| {
        let functions: Vec<CFunction> = signatures
            .iter()
            .map(|signature| {
                let (ret, params) = signature.split_last().unwrap();
                let doubles = params
                    .iter()
                    .enumerate()
                    .fold(0, |bits, (i, t)| bits | (matches!(t, CType::Float64) as usize) << i);
                let address = trampoline(params.len(), doubles, matches!(ret, CType::Float64));
                CFunction::new(address, info(signature))
            })
            .collect();
        Overloads(Box::leak(functions.into_boxed_slice()))
    });
    Some(overloads.0)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Building a template panics on a signature without one.
    #[test]
    fn every_signature_has_a_trampoline() {
        for arity in 0..=MAX_ARGS - 2 {
            let choices = if arity <= MAX_TYPED { 1 << arity } else { 1 };
            for doubles in 0..choices {
                assert!(!trampoline(arity, doubles, false).is_null());
                assert!(!trampoline(arity, doubles, true).is_null());
            }
        }
    }
}
