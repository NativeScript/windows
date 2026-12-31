use crate::method_call::MethodCall;
use crate::property_call::PropertyCall;
use crate::value::{set_ret_val, NativeType};
use crate::DeclarationFFI;
use metadata::declarations::declaration::{Declaration, DeclarationKind};
use metadata::declarations::method_declaration::MethodDeclaration;
use metadata::declarations::property_declaration::PropertyDeclaration;
use metadata::meta_data_reader::MetadataReader;
use parking_lot::RwLock;
use std::cell::RefCell;
use std::ffi::c_void;
use std::sync::Arc;
use v8::{FunctionTemplate, Local};
use windows::core::{IInspectable, IUnknown, Interface};

/// Identity of a cached wrapper template: the declaration and parent it was built for, by
/// address. Declarations are per-name singletons in the metadata cache, so the address
/// identifies them without hashing their names.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) struct TemplateKey {
    decl: usize,
    parent: usize,
}

impl TemplateKey {
    pub(crate) fn new(
        decl: &Arc<RwLock<dyn Declaration>>,
        parent: Option<&Arc<RwLock<dyn Declaration>>>,
    ) -> Self {
        Self {
            decl: Arc::as_ptr(decl) as *const () as usize,
            parent: parent.map_or(0, |p| Arc::as_ptr(p) as *const () as usize),
        }
    }
}

struct TemplateEntry {
    tmpl: v8::Global<v8::FunctionTemplate>,
    // Pin the keyed declarations so their addresses can never be recycled for another type
    // while the entry lives.
    _decl: Arc<RwLock<dyn Declaration>>,
    _parent: Option<Arc<RwLock<dyn Declaration>>>,
}

/// Per-isolate cache of instance wrapper templates. Stored in an isolate slot so the
/// `v8::Global`s die with their isolate instead of dangling in a thread_local.
pub(crate) struct InstanceTemplateCache {
    templates: RefCell<ahash::AHashMap<TemplateKey, TemplateEntry>>,
}

impl InstanceTemplateCache {
    pub(crate) fn new() -> Self {
        Self {
            templates: RefCell::new(ahash::AHashMap::new()),
        }
    }

    pub(crate) fn get<'a>(
        &self,
        scope: &mut v8::PinScope<'a, '_>,
        key: TemplateKey,
    ) -> Option<Local<'a, FunctionTemplate>> {
        self.templates
            .borrow()
            .get(&key)
            .map(|entry| v8::Local::new(scope, &entry.tmpl))
    }

    pub(crate) fn insert(
        &self,
        key: TemplateKey,
        tmpl: v8::Global<v8::FunctionTemplate>,
        decl: Arc<RwLock<dyn Declaration>>,
        parent: Option<Arc<RwLock<dyn Declaration>>>,
    ) {
        self.templates.borrow_mut().insert(
            key,
            TemplateEntry {
                tmpl,
                _decl: decl,
                _parent: parent,
            },
        );
    }
}

/// `handle` on instance wrappers: the wrapped COM pointer as an External, or null without one.
/// A template accessor serves it from internal field 0, so a wrap neither defines a property
/// (a map transition through the interceptor-aware define path) nor allocates the External.
pub(crate) fn install_handle_accessor(
    scope: &mut v8::PinScope<'_, '_>,
    object_tmpl: Local<v8::ObjectTemplate>,
) {
    if let Some(key) =
        v8::String::new_from_one_byte(scope, b"handle", v8::NewStringType::Internalized)
    {
        object_tmpl.set_accessor(key.into(), instance_handle_getter);
    }
}

fn instance_handle_getter(
    scope: &mut v8::PinScope<'_, '_>,
    _key: Local<v8::Name>,
    args: v8::PropertyCallbackArguments,
    mut rv: v8::ReturnValue<v8::Value>,
) {
    let raw = this_declaration_ffi(scope, args.holder())
        .and_then(|ffi| unsafe { &*ffi }.instance.as_ref().map(|i| i.as_raw()));
    match raw {
        Some(raw) => rv.set(v8::External::new(scope, raw).into()),
        None => rv.set_null(),
    }
}

/// The isolate's template cache. Returned by pointer because the slot borrow would otherwise
/// pin `scope` for the whole wrap; the slot lives as long as the isolate and is only used on
/// its thread.
pub(crate) fn template_cache(scope: &mut v8::PinScope<'_, '_>) -> Option<&'static InstanceTemplateCache> {
    scope
        .get_slot::<InstanceTemplateCache>()
        .map(|c| unsafe { &*(c as *const InstanceTemplateCache) })
}

/// The per-object side store in internal field 1: a `v8::Map` of JS-assigned values and cached
/// member functions. Instance wrappers create it on the first write, so wrappers that never
/// store anything do not allocate a map.
pub(crate) struct SideStore<'s> {
    object: Local<'s, v8::Object>,
    map: std::cell::Cell<Option<Local<'s, v8::Map>>>,
}

impl<'s> SideStore<'s> {
    /// `None` when `object` has no side-store field.
    #[inline]
    pub(crate) fn of(scope: &v8::PinScope<'s, '_>, object: Local<'s, v8::Object>) -> Option<Self> {
        let field = object.get_internal_field(scope, 1)?;
        let map = Local::<v8::Value>::try_from(field)
            .ok()
            .and_then(|v| Local::<v8::Map>::try_from(v).ok());
        Some(Self { object, map: std::cell::Cell::new(map) })
    }

    #[inline]
    pub(crate) fn get(
        &self,
        scope: &v8::PinScope<'s, '_>,
        key: Local<v8::Value>,
    ) -> Option<Local<'s, v8::Value>> {
        self.map.get()?.get(scope, key)
    }

    pub(crate) fn set(
        &self,
        scope: &v8::PinScope<'s, '_>,
        key: Local<v8::Value>,
        value: Local<v8::Value>,
    ) -> Option<Local<'s, v8::Map>> {
        let map = match self.map.get() {
            Some(map) => map,
            None => {
                let map = v8::Map::new(scope);
                self.object.set_internal_field(1, map.into());
                self.map.set(Some(map));
                map
            }
        };
        map.set(scope, key, value)
    }
}

/// Receiver lookup across both V8 callback argument types: property
/// interceptors expose no `this()` in these bindings, only `holder()`.
pub(crate) trait CallbackThisObject<'s> {
    fn this_object(&self) -> v8::Local<'s, v8::Object>;
}

impl<'s> CallbackThisObject<'s> for v8::FunctionCallbackArguments<'s> {
    #[inline]
    fn this_object(&self) -> v8::Local<'s, v8::Object> {
        self.this()
    }
}

impl<'s> CallbackThisObject<'s> for v8::PropertyCallbackArguments<'s> {
    #[inline]
    fn this_object(&self) -> v8::Local<'s, v8::Object> {
        self.holder()
    }
}

/// COM instance from a wrapper object's internal field 0. `None` when `this`
/// is not a WinRT wrapper, letting callers fall back to the declaration baked
/// into the callback data.
#[inline]
pub(crate) fn this_instance(
    scope: &mut v8::PinScope<'_, '_>,
    this: v8::Local<v8::Object>,
) -> Option<IUnknown> {
    let ptr = this_declaration_ffi(scope, this)?;
    unsafe { (*ptr).instance.clone() }
}

/// The per-instance `DeclarationFFI` stored on a wrapper object. The pointee
/// lives at least as long as the wrapper. None for any other object: runtime
/// wrappers have exactly two internal fields, while URL objects keep other data
/// in their one field.
#[inline]
pub(crate) fn this_declaration_ffi(
    scope: &mut v8::PinScope<'_, '_>,
    this: v8::Local<v8::Object>,
) -> Option<*mut DeclarationFFI> {
    if this.internal_field_count() != 2 {
        return None;
    }
    let field = this.get_internal_field(scope, 0)?;
    let ext = v8::Local::<v8::External>::try_from(field).ok()?;
    let ptr = ext.value() as *mut DeclarationFFI;
    if ptr.is_null() {
        return None;
    }
    Some(ptr)
}

/// What `Object::wrap` attaches to a wrapper: its state, which `Object::unwrap` hands back without
/// a handle or a scope. V8 frees this box with the wrapper. The state itself has to outlive the
/// wrapper, and does: `wrapper_cache` frees it only once V8 has collected the wrapper.
struct AttachedState(*const DeclarationFFI);

// It holds no traced pointers.
unsafe impl v8::cppgc::GarbageCollected for AttachedState {
    fn trace(&self, _visitor: &mut v8::cppgc::Visitor) {}

    fn get_name(&self) -> &'static std::ffi::CStr {
        c"WinRTWrapperState"
    }
}

/// `wrap` and `unwrap` have to agree on it.
const STATE_TAG: u16 = 1;

/// Attaches the state of `object`, a new wrapper with an instance, for [`attached_state`].
fn attach_state(scope: &mut v8::PinScope<'_, '_>, object: v8::Local<v8::Object>, state: *const DeclarationFFI) {
    if let Some(heap) = scope.get_cpp_heap() {
        let state = unsafe { v8::cppgc::make_garbage_collected(heap, AttachedState(state)) };
        unsafe { v8::Object::wrap::<STATE_TAG, AttachedState>(scope, object, &state) };
    }
}

/// The state [`attach_state`] attached to `object`, so of a wrapper with an instance; `None` for
/// every other object.
#[inline(always)]
pub(crate) fn attached_state<'a>(
    isolate: &mut v8::Isolate,
    object: v8::Local<v8::Object>,
) -> Option<&'a DeclarationFFI> {
    // Only API objects have the slot `unwrap` reads.
    if !object.is_api_wrapper() {
        return None;
    }
    let state = unsafe { v8::Object::unwrap::<STATE_TAG, AttachedState>(isolate, object) }?;
    Some(unsafe { &*state.as_ref().0 })
}

/// The wrapper state of a member callback's receiver, when `this` is a WinRT
/// wrapper that carries a COM instance. The pointee lives at least as long as
/// the wrapper, so it outlives the callback that received `this`.
#[inline]
pub(crate) fn this_wrapper<'a>(
    scope: &mut v8::PinScope<'_, '_>,
    this: v8::Local<v8::Object>,
) -> Option<&'a DeclarationFFI> {
    if let Some(ffi) = attached_state(scope, this) {
        return Some(ffi);
    }
    let ptr = this_declaration_ffi(scope, this)?;
    let ffi = unsafe { &*ptr };
    ffi.instance.as_ref().map(|_| ffi)
}

/// Build the call for `method` on a member callback's receiver. A wrapper
/// receiver borrows the interface pointer through the wrapper's QI cache, so
/// repeated calls on one wrapper pay no QueryInterface and no refcount traffic;
/// any other receiver falls back to the declaration's own instance with an
/// owned query. `None` when there is no instance to call on at all.
#[inline]
pub(crate) fn receiver_method_call(
    scope: &mut v8::PinScope<'_, '_>,
    this: v8::Local<v8::Object>,
    dec: &DeclarationFFI,
    method: &MethodDeclaration,
    is_sealed: bool,
) -> Option<MethodCall> {
    if let Some(ffi) = this_wrapper(scope, this) {
        let instance = ffi.instance.as_ref()?;
        return Some(MethodCall::new_cached(method, is_sealed, instance, &ffi.qi));
    }
    let instance = dec.instance.clone()?;
    Some(MethodCall::new(method, is_sealed, instance, false))
}

/// Property twin of [`receiver_method_call`]. `None` when there is no instance
/// or the instance does not implement the accessor's interface.
#[inline]
pub(crate) fn receiver_property_call(
    scope: &mut v8::PinScope<'_, '_>,
    this: v8::Local<v8::Object>,
    dec: &DeclarationFFI,
    property: &PropertyDeclaration,
    is_setter: bool,
) -> Option<PropertyCall> {
    if let Some(ffi) = this_wrapper(scope, this) {
        let instance = ffi.instance.as_ref()?;
        return PropertyCall::new_cached(property, is_setter, instance, &ffi.qi);
    }
    let instance = dec.instance.clone()?;
    PropertyCall::new(property, is_setter, instance, false)
}

/// Throws for a wrapper `this` without the accessor's interface, as the fast API path does,
/// once [`receiver_property_call`] gives `None`.
pub(crate) fn reject_property_receiver(scope: &mut v8::PinScope<'_, '_>, this: v8::Local<v8::Object>) {
    if this_wrapper(scope, this).is_some() {
        let msg = v8::String::new(scope, "The object does not implement this property's interface").unwrap();
        let err = v8::Exception::error(scope, msg);
        scope.throw_exception(err);
    }
}

pub(crate) fn wire_winrt_event(
    scope: &mut v8::PinScope<'_, '_>,
    name: &str,
    instance: Option<IUnknown>,
    add_method: &MethodDeclaration,
    remove_method: &MethodDeclaration,
    value: Local<v8::Value>,
) -> v8::Intercepted {
    let identity = instance.as_ref().and_then(crate::com_identity);

    if let Some(id) = identity {
        let old = crate::EVENT_REGISTRY.with(|r| {
            r.borrow_mut()
                .get_mut(&id)
                .and_then(|events| events.remove(name))
        });
        if let Some(old) = old {
            if let Some(inst) = instance.clone() {
                let mut mc =
                    MethodCall::new(remove_method, remove_method.is_sealed(), inst, false);
                let _ = mc.call_with_event_token(old.token);
            }
        }
    }

    // Assigning null/undefined just unsubscribes. Bail before the handle probe:
    // ToObject(null) would throw a TypeError into the assigning script.
    if value.is_null_or_undefined() {
        return v8::Intercepted::kYes;
    }

    let Some(inst) = instance else {
        // No COM instance to attach to (e.g. a ctor object without a factory):
        // the unsubscribe bookkeeping above is all that can be done.
        return v8::Intercepted::kYes;
    };

    let handle_ptr: Option<*mut c_void> = value.to_object(scope).and_then(|obj| {
        let key = v8::String::new(scope, "handle")?;
        let handle_val = obj.get(scope, key.into())?;
        v8::Local::<v8::External>::try_from(handle_val)
            .ok()
            .map(|ext| ext.value())
    });
    let effective_ptr: Option<*mut c_void> = handle_ptr.or_else(|| {
        let func = v8::Local::<v8::Function>::try_from(value).ok()?;
        let (guid, signature) = crate::delegate_signature_from_add_method(add_method)?;
        Some(crate::new_js_delegate(v8::Global::new(scope, func), guid, signature))
    });

    if let Some(delegate_ptr) = effective_ptr {
        let mut mc = MethodCall::new(add_method, add_method.is_sealed(), inst, false);
        let (ret, token) = mc.call_with_raw_ptr(delegate_ptr);
        if ret.is_err() {
            let detail = format!(
                "Event add '{}' failed: {} (0x{:08X})",
                name,
                ret.message(),
                ret.0 as u32
            );
            let message = v8::String::new(scope, &detail).unwrap();
            let error = v8::Exception::error(scope, message);
            scope.throw_exception(error);
            return v8::Intercepted::kYes;
        }
        if let Some(id) = identity {
            crate::EVENT_REGISTRY.with(|r| {
                r.borrow_mut().entry(id).or_default().insert(
                    name.to_string(),
                    crate::EventRegistration {
                        token,
                        handler: v8::Global::new(scope, value),
                    },
                );
            });
        }
    }
    v8::Intercepted::kYes
}

pub(crate) fn read_winrt_event<'a>(
    scope: &mut v8::PinScope<'a, '_>,
    instance: Option<&IUnknown>,
    name: &str,
) -> Local<'a, v8::Value> {
    if let Some(id) = instance.and_then(crate::com_identity) {
        let handler = crate::EVENT_REGISTRY.with(|r| {
            r.borrow()
                .get(&id)
                .and_then(|events| events.get(name))
                .map(|e| e.handler.clone())
        });
        if let Some(global) = handler {
            return v8::Local::new(scope, &global);
        }
    }
    v8::null(scope).into()
}

/// Attempts to wrap a raw COM pointer (a WinRT reference-type return value) as a full typed proxy by
/// resolving its concrete type via `GetRuntimeClassName`. Returns `None` (without releasing the ref) when
/// the pointer is null or its type can't be resolved, so the caller can fall back to a plain wrapper.
///
/// SAFETY: `value` must be a valid COM (`IUnknown`-derived) pointer. WinRT marshals array/struct returns
/// separately (out-params / value buffers), so a reference-type method return reaching here is always COM.
pub(crate) fn try_wrap_inspectable_pointer<'a>(
    value: *mut c_void,
    scope: &mut v8::PinScope<'a, '_>,
) -> Option<v8::Local<'a, v8::Value>> {
    if value.is_null() {
        return None;
    }
    let instance = unsafe { IUnknown::from_raw(value) };
    // A boxed primitive (an `Object` property such as `Tag` holding a string, a PropertySet
    // value) reads back as the JS primitive; dropping `instance` releases the box.
    if let Some(v) = try_unbox_property_value(&instance, scope) {
        return Some(v);
    }
    if let Some(local) = crate::wrapper_cache::get_for(scope, &instance) {
        return Some(local.into());
    }
    let resolved = instance
        .cast::<IInspectable>()
        .ok()
        .and_then(|insp| insp.GetRuntimeClassName().ok())
        .map(|cn| cn.to_string_lossy())
        .and_then(|n| MetadataReader::find_by_name(&n).map(|d| (n, d)))
        .filter(|(_, d)| !matches!(d.read().kind(), DeclarationKind::Struct));
    match resolved {
        Some((cname, decl)) => {
            let ret: Local<v8::Value> = create_ns_ctor_instance_object(
                cname.as_str(),
                None,
                None,
                decl,
                Some(instance),
                scope,
            )
            .into();
            Some(ret)
        }
        None => {
            // Not resolvable; keep the ref alive so the caller's raw-pointer wrapper stays valid.
            let _ = std::mem::ManuallyDrop::new(instance);
            None
        }
    }
}

/// The JS primitive for a boxed scalar (`IPropertyValue`: numbers, booleans, strings, GUIDs), or
/// `None` for anything else (arrays, structs and real objects stay wrapped).
fn try_unbox_property_value<'a>(
    instance: &IUnknown,
    scope: &mut v8::PinScope<'a, '_>,
) -> Option<v8::Local<'a, v8::Value>> {
    use windows::Foundation::{IPropertyValue, PropertyType};
    let pv: IPropertyValue = instance.cast().ok()?;
    let num = |scope: &mut v8::PinScope<'a, '_>, v: f64| Some(v8::Number::new(scope, v).into());
    match pv.Type().ok()? {
        PropertyType::UInt8 => num(scope, pv.GetUInt8().ok()? as f64),
        PropertyType::Int16 => num(scope, pv.GetInt16().ok()? as f64),
        PropertyType::UInt16 => num(scope, pv.GetUInt16().ok()? as f64),
        PropertyType::Int32 => num(scope, pv.GetInt32().ok()? as f64),
        PropertyType::UInt32 => num(scope, pv.GetUInt32().ok()? as f64),
        PropertyType::Int64 => num(scope, pv.GetInt64().ok()? as f64),
        PropertyType::UInt64 => num(scope, pv.GetUInt64().ok()? as f64),
        PropertyType::Single => num(scope, pv.GetSingle().ok()? as f64),
        PropertyType::Double => num(scope, pv.GetDouble().ok()?),
        PropertyType::Boolean => Some(v8::Boolean::new(scope, pv.GetBoolean().ok()?).into()),
        PropertyType::String => {
            let s = pv.GetString().ok()?;
            v8::String::new_from_two_byte(scope, &s, v8::NewStringType::Normal).map(Into::into)
        }
        PropertyType::Guid => {
            let g = pv.GetGuid().ok()?;
            v8::String::new(scope, &format!("{g:?}")).map(Into::into)
        }
        PropertyType::Point => boxed_struct(scope, "Windows.Foundation.Point", &pv.GetPoint().ok()?),
        PropertyType::Size => boxed_struct(scope, "Windows.Foundation.Size", &pv.GetSize().ok()?),
        PropertyType::Rect => boxed_struct(scope, "Windows.Foundation.Rect", &pv.GetRect().ok()?),
        PropertyType::TimeSpan => boxed_struct(scope, "Windows.Foundation.TimeSpan", &pv.GetTimeSpan().ok()?),
        PropertyType::DateTime => boxed_struct(scope, "Windows.Foundation.DateTime", &pv.GetDateTime().ok()?),
        kind => {
            let (kind, length, data) = crate::helpers::boxed_array(&pv, kind)?;
            Some(unsafe { crate::received_array_value(&kind, length, data, scope) })
        }
    }
}

/// A boxed struct value (`IReference<Point>` etc.) as the same object a struct return gives.
fn boxed_struct<'a, T>(
    scope: &mut v8::PinScope<'a, '_>,
    type_name: &str,
    value: &T,
) -> Option<v8::Local<'a, v8::Value>> {
    let decl = MetadataReader::find_by_name(type_name)?;
    Some(crate::create_struct_object_from_raw(decl, value as *const T as *mut c_void, scope).into())
}

/// Sets a method/property return value, resolving `Object`/IInspectable returns to a full typed
/// proxy via GetRuntimeClassName so property/event interceptors work (e.g. the WebView2 returned by
/// `XamlReader.Load`). Any other signature defers to `set_ret_val`. A non-resolvable Object falls
/// back to the generic pointer wrapper without releasing the COM ref.
pub(crate) fn set_ret_val_resolving_object(
    result: *mut c_void,
    return_sig: &str,
    scope: &mut v8::PinScope<'_, '_>,
    mut retval: v8::ReturnValue,
) {
    if return_sig == "Object" && !result.is_null() {
        let instance = unsafe { IUnknown::from_raw(result) };
        if let Some(local) = crate::wrapper_cache::get_for(scope, &instance) {
            retval.set(local.into());
            return;
        }
        let resolved = instance
            .cast::<IInspectable>()
            .ok()
            .and_then(|insp| insp.GetRuntimeClassName().ok())
            .map(|cn| cn.to_string_lossy())
            .and_then(|n| MetadataReader::find_by_name(&n).map(|d| (n, d)))
            .filter(|(_, d)| !matches!(d.read().kind(), DeclarationKind::Struct));
        match resolved {
            Some((cname, decl)) => {
                let ret: Local<v8::Value> = create_ns_ctor_instance_object(
                    cname.as_str(),
                    None,
                    None,
                    decl,
                    Some(instance),
                    scope,
                )
                .into();
                retval.set(ret.into());
                return;
            }
            None => {
                // Keep the ref alive; fall through to the generic pointer wrapper.
                let _ = std::mem::ManuallyDrop::new(instance);
            }
        }
    }
    if let Ok(return_type) = NativeType::try_from(return_sig) {
        unsafe { set_ret_val(result, scope, retval, return_type) };
    }
}

/// The metadata class named by `instance`'s GetRuntimeClassName, when it differs from
/// `declared` and neither name is a generic instance.
///
/// An interface name only replaces a declared interface (or an undeclared type), never a declared
/// class. A type authored outside WinMD, like the app template's C# `App : Application`, can't
/// name itself, so CsWinRT reports one of its interfaces, e.g.
/// `Microsoft.UI.Xaml.IApplicationOverrides`. Wrapping `Application.Current` as that interface
/// would drop every `Application` member, such as `Exit`, `Resources` and `RequestedTheme`.
pub(crate) fn resolve_runtime_class(
    instance: &IUnknown,
    declared: &str,
) -> Option<(String, Arc<RwLock<dyn Declaration>>)> {
    if declared.contains('<') {
        return None;
    }
    instance
        .cast::<IInspectable>()
        .ok()
        .and_then(|insp| insp.GetRuntimeClassName().ok())
        .map(|cn| cn.to_string_lossy())
        .filter(|cn| !cn.is_empty() && cn != declared && !cn.contains('<'))
        .and_then(|cn| MetadataReader::find_by_name(&cn).map(|d| (cn, d)))
        .filter(|(_, d)| match d.read().kind() {
            DeclarationKind::Struct => false,
            DeclarationKind::Interface | DeclarationKind::GenericInterfaceInstance => {
                !declared_is_class(declared)
            }
            _ => true,
        })
}

fn declared_is_class(declared: &str) -> bool {
    MetadataReader::find_by_name(declared)
        .is_some_and(|d| matches!(d.read().kind(), DeclarationKind::Class))
}

/// The wrapper for a COM object of declared type `name` (an out-parameter's, or a member's of
/// one): its runtime class's when it reports one, built by the crate's wrapper builder.
pub(crate) fn create_ns_ctor_instance_object<'a>(
    name: &str,
    factory: Option<IUnknown>,
    parent: Option<Arc<RwLock<dyn Declaration>>>,
    declaration: Arc<RwLock<dyn Declaration>>,
    instance: Option<IUnknown>,
    scope: &mut v8::PinScope<'a, '_>,
) -> Local<'a, v8::Value> {
    if let Some(local) = instance.as_ref().and_then(|i| crate::wrapper_cache::get_for(scope, i)) {
        return local.into();
    }
    match instance.as_ref().and_then(|unk| resolve_runtime_class(unk, name)) {
        Some((class_name, class)) => {
            crate::create_ns_ctor_instance_object(&class_name, factory, None, class, instance, scope)
        }
        None => crate::create_ns_ctor_instance_object(name, factory, parent, declaration, instance, scope),
    }
}

/// Instantiate a wrapper from a (possibly cached) class template and attach the
/// per-instance state: internal fields, the `handle` property, and the
/// identity-cache entry with its weak finalizer.
pub(crate) fn finish_instance_object<'a>(
    tmpl: Local<'a, FunctionTemplate>,
    declaration: Arc<RwLock<dyn Declaration>>,
    instance: Option<IUnknown>,
    identity_key: Option<usize>,
    scope: &mut v8::PinScope<'a, '_>,
) -> Local<'a, v8::Value> {
    let object_tmpl = tmpl.instance_template(scope);
    let object = match object_tmpl.new_instance(scope) {
        Some(o) => o,
        None => {
            let msg = v8::String::new(scope, "Failed to create instance object").unwrap();
            let err = v8::Exception::error(scope, msg.into());
            scope.throw_exception(err);
            return v8::null(scope).into();
        }
    };

    let has_instance = instance.is_some();
    let declaration_ffi = DeclarationFFI::new_with_instance(declaration, instance);
    // Internal field 0 owns the `DeclarationFFI` (and through it an AddRef'd IUnknown). Cached
    // wrappers keep it in their cache slot, which is freed once V8 collects the wrapper.
    let declaration_ffi = match identity_key {
        Some(key) => crate::wrapper_cache::insert(scope, object, declaration_ffi, key),
        None => Box::into_raw(Box::new(declaration_ffi)),
    };
    let ext = v8::External::new(scope, declaration_ffi as _);
    object.set_internal_field(0, ext.into());
    if has_instance {
        attach_state(scope, object, declaration_ffi);
    }
    // Internal field 1 (the side store) stays undefined until `SideStore::set` needs it, and
    // `handle` comes from the template accessor (`install_handle_accessor`).

    object.into()
}
