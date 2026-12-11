//! Classic engine: the COM identity to JS wrapper cache, and the wrappers' weak finalization.
//!
//! Each cached wrapper owns one heap [`WrapperSlot`]: its `DeclarationFFI` (internal field 0
//! points at it) plus a raw weak global handle whose V8 callbacks free the slot. Using the raw
//! handle directly avoids `v8::Weak`'s per-wrap closure box and finalizer map entry.

use std::ffi::c_void;
use std::ptr::NonNull;

use crate::{DeclarationFFI, INSTANCE_CACHE};

#[repr(C)]
struct WeakCallbackInfo {
    _opaque: [u8; 0],
}

// rusty_v8's C++ bindings (`src/binding.cc` of the pinned `v8` crate), linked from its static
// library. These are the calls `v8::Weak` itself is built on.
unsafe extern "C" {
    fn v8__Global__NewWeak(
        isolate: *mut c_void,
        data: *const v8::Data,
        parameter: *const c_void,
        callback: unsafe extern "C" fn(*const WeakCallbackInfo),
    ) -> *const v8::Data;
    fn v8__Global__Reset(data: *const v8::Data);
    fn v8__Local__New(isolate: *mut c_void, other: *const v8::Data) -> *const v8::Data;
    fn v8__WeakCallbackInfo__GetParameter(this: *const WeakCallbackInfo) -> *mut c_void;
    fn v8__WeakCallbackInfo__SetSecondPassCallback(
        this: *const WeakCallbackInfo,
        callback: unsafe extern "C" fn(*const WeakCallbackInfo),
    );
}

thread_local! {
    /// Slots of collected wrappers, released by [`release_collected`] rather than in the weak
    /// callback: releasing a COM object from another apartment pumps messages, and an incoming
    /// call can run JS, which V8 forbids inside its callbacks.
    static COLLECTED: std::cell::RefCell<Vec<Box<WrapperSlot>>> = const { std::cell::RefCell::new(Vec::new()) };
    static RELEASE_QUEUED: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// [`release_collected`] as a UI-thread work item, so no XAML callback is on the stack while a
/// release pumps messages; inline on threads without a XAML dispatcher.
pub(crate) fn schedule_release() {
    if RELEASE_QUEUED.with(|queued| queued.get()) || COLLECTED.with(|collected| collected.borrow().is_empty()) {
        return;
    }
    let scheduled = crate::ui_dispatcher::defer_on_ui_thread(|| {
        RELEASE_QUEUED.with(|queued| queued.set(false));
        if std::panic::catch_unwind(release_collected).is_err() {
            crate::store_last_js_error("panic while releasing collected wrappers".to_string());
        }
    });
    if scheduled {
        RELEASE_QUEUED.with(|queued| queued.set(true));
    } else {
        release_collected();
    }
}

/// Releases the state of wrappers V8 has collected. Call where JS may run.
pub(crate) fn release_collected() {
    loop {
        // Taken out first: a release can re-enter JS, which can collect and release again.
        let Ok(slots) = COLLECTED.try_with(|collected| std::mem::take(&mut *collected.borrow_mut())) else {
            return;
        };
        if slots.is_empty() {
            return;
        }
        for slot in slots {
            crate::global_fns::drop_unless_com_teardown(slot);
        }
    }
}

/// Agile objects can't re-enter JS on Release, so they needn't wait for the next pump.
fn release_collected_agile() {
    use windows::core::Interface;
    if crate::global_fns::is_com_teardown() {
        return;
    }
    let Ok(mut slots) = COLLECTED.try_with(|collected| std::mem::take(&mut *collected.borrow_mut())) else {
        return;
    };
    slots.retain(|slot| {
        slot.ffi.instance.as_ref().is_some_and(|instance| {
            instance.cast::<windows::Win32::System::Com::IAgileObject>().is_err()
        })
    });
    if !slots.is_empty() {
        COLLECTED.with(|collected| collected.borrow_mut().append(&mut slots));
    }
}

#[cfg(test)]
pub(crate) fn collected_len() -> usize {
    COLLECTED.with(|collected| collected.borrow().len())
}

/// Per-wrapper state, freed once V8 collects the wrapper (see [`release_collected`]).
pub(crate) struct WrapperSlot {
    ffi: DeclarationFFI,
    /// The weak global handle; null once the first-pass callback has reset it.
    handle: std::cell::Cell<*const v8::Data>,
    key: usize,
}

#[inline]
fn raw_isolate(isolate: &v8::Isolate) -> *mut c_void {
    // `UnsafeRawIsolatePtr` is a transparent wrapper around the `v8::Isolate*`.
    unsafe { std::mem::transmute::<v8::UnsafeRawIsolatePtr, *mut c_void>(isolate.as_raw_isolate_ptr()) }
}

/// The live wrapper cached for COM identity `key`.
#[inline]
pub(crate) fn get<'s>(scope: &v8::PinScope<'s, '_, ()>, key: usize) -> Option<v8::Local<'s, v8::Object>> {
    let handle = INSTANCE_CACHE.with(|cache| {
        cache
            .borrow()
            .get(&key)
            .map(|slot| unsafe { slot.as_ref() }.handle.get())
    })?;
    if handle.is_null() {
        return None;
    }
    let isolate: &v8::Isolate = scope;
    let local = unsafe { v8__Local__New(raw_isolate(isolate), handle) };
    // `Local` is a `#[repr(C)]` non-null handle pointer bound to the current handle scope,
    // which is where `v8__Local__New` allocated it.
    NonNull::new(local as *mut v8::Object)
        .map(|ptr| unsafe { std::mem::transmute::<NonNull<v8::Object>, v8::Local<'s, v8::Object>>(ptr) })
}

/// The live wrapper of the COM object behind `instance`, keyed by its IUnknown identity.
#[inline]
pub(crate) fn get_for<'s>(
    scope: &v8::PinScope<'s, '_, ()>,
    instance: &windows::core::IUnknown,
) -> Option<v8::Local<'s, v8::Object>> {
    use windows::core::Interface;
    let identity = instance.cast::<windows::core::IUnknown>().ok()?;
    get(scope, identity.as_raw() as usize)
}

/// `get_for` on an owned (+1) return pointer: on a hit the reference is released, on a miss
/// the caller still owns it.
#[inline]
pub(crate) fn take_cached<'s>(
    scope: &v8::PinScope<'s, '_, ()>,
    owned: *mut c_void,
) -> Option<v8::Local<'s, v8::Object>> {
    use windows::core::Interface;
    let instance = std::mem::ManuallyDrop::new(unsafe { windows::core::IUnknown::from_raw(owned) });
    let local = get_for(scope, &instance)?;
    drop(std::mem::ManuallyDrop::into_inner(instance));
    Some(local)
}

/// Cache `object` as the wrapper of COM identity `key` and hand it `ffi`. Returns the address
/// of the stored `DeclarationFFI` for internal field 0; it lives until V8 collects `object`.
pub(crate) fn insert(
    scope: &mut v8::PinScope<'_, '_>,
    object: v8::Local<v8::Object>,
    ffi: DeclarationFFI,
    key: usize,
) -> *mut DeclarationFFI {
    if COLLECTED.with(|collected| !collected.borrow().is_empty()) {
        release_collected_agile();
    }
    let slot = Box::into_raw(Box::new(WrapperSlot {
        ffi,
        handle: std::cell::Cell::new(std::ptr::null()),
        key,
    }));
    let isolate: &mut v8::Isolate = scope.as_mut();
    let handle = unsafe {
        v8__Global__NewWeak(
            raw_isolate(isolate),
            &*object as *const v8::Object as *const v8::Data,
            slot as *const c_void,
            first_pass,
        )
    };
    unsafe { (*slot).handle.set(handle) };
    let size = INSTANCE_CACHE.with(|cache| {
        let mut cache = cache.borrow_mut();
        // A replaced entry is a collected wrapper still waiting for its second pass, which
        // then sees it is no longer the cached slot and only frees itself.
        cache.insert(key, unsafe { NonNull::new_unchecked(slot) });
        cache.len()
    });
    crate::maybe_request_gc_nudge(size, isolate);
    unsafe { &mut (*slot).ffi }
}

/// Drop every cache entry before the isolate goes away. Live wrappers get their weak handle
/// reset so V8 never calls back into a slot, and their state is left alive rather than released
/// during teardown. Collected wrappers still waiting
/// for their second pass keep their slot, which that pass frees if it runs.
pub(crate) fn clear() {
    release_collected();
    let slots: Vec<NonNull<WrapperSlot>> =
        INSTANCE_CACHE.with(|cache| cache.borrow_mut().drain().map(|(_, slot)| slot).collect());
    for slot in slots {
        let slot = unsafe { slot.as_ref() };
        let handle = slot.handle.replace(std::ptr::null());
        if !handle.is_null() {
            unsafe { v8__Global__Reset(handle) };
        }
    }
}

unsafe extern "C" fn first_pass(info: *const WeakCallbackInfo) {
    // Only resetting the handle is allowed here; the slot is freed in the second pass.
    unsafe {
        let slot = &*(v8__WeakCallbackInfo__GetParameter(info) as *const WrapperSlot);
        let handle = slot.handle.replace(std::ptr::null());
        if !handle.is_null() {
            v8__Global__Reset(handle);
        }
        v8__WeakCallbackInfo__SetSecondPassCallback(info, second_pass);
    }
}

unsafe extern "C" fn second_pass(info: *const WeakCallbackInfo) {
    let slot = unsafe { v8__WeakCallbackInfo__GetParameter(info) } as *mut WrapperSlot;
    let key = unsafe { (*slot).key };
    // Unlinked (or never linked, after `clear`) means nothing else can reach the slot. If the
    // cache is unavailable the slot is leaked instead: a dangling entry would be worse.
    let unlinked = INSTANCE_CACHE
        .try_with(|cache| {
            let Ok(mut cache) = cache.try_borrow_mut() else {
                return false;
            };
            if cache.get(&key).is_some_and(|s| s.as_ptr() == slot) {
                cache.remove(&key);
            }
            true
        })
        .unwrap_or(false);
    if unlinked {
        let slot = unsafe { Box::from_raw(slot) };
        if crate::global_fns::is_com_teardown() {
            std::mem::forget(slot);
            return;
        }
        // Fails only while the thread exits.
        let _ = COLLECTED.try_with(|collected| collected.borrow_mut().push(slot));
    }
}
