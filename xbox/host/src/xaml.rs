//! Minimal `Windows.UI.Xaml` bootstrap for a UWP host. The windows crate no longer ships
//! Windows.UI.Xaml, so: the `ApplicationInitializationCallback` delegate is windows-bindgen output
//! (from the system Windows.UI.Xaml.winmd), and the four calls the host needs go through the ABI
//! vtables directly. Everything else (the actual UI) is built from JS through the runtime.
#![allow(non_snake_case, non_camel_case_types, dead_code, clippy::all)]

use std::ffi::c_void;
use windows_core::{IInspectable, Interface, Result, GUID, HRESULT, HSTRING};

const IID_APPLICATION_STATICS: GUID = GUID::from_u128(0x06499997_f7b4_45fe_b763_7577d1d3cb4a);
const IID_APPLICATION_FACTORY: GUID = GUID::from_u128(0x93bbe361_be5a_4ee3_b4a3_95118dc97a89);
const IID_WINDOW_STATICS: GUID = GUID::from_u128(0x93328409_4ea1_4afa_83dc_0c4e73e88bb1);

#[link(name = "windowsapp")]
extern "system" {
    fn RoGetActivationFactory(
        class: *mut c_void,
        iid: *const GUID,
        factory: *mut *mut c_void,
    ) -> HRESULT;
}

fn factory(class: &str, iid: &GUID) -> Result<IInspectable> {
    let name = HSTRING::from(class);
    let mut out = std::ptr::null_mut();
    unsafe {
        RoGetActivationFactory(std::mem::transmute_copy(&name), iid, &mut out).ok()?;
        Ok(IInspectable::from_raw(out))
    }
}

unsafe fn slot<T: Copy>(obj: &IInspectable, index: usize) -> T {
    let vtbl = *(obj.as_raw() as *const *const usize);
    std::mem::transmute_copy(&*vtbl.add(index))
}

/// `Application.Start(callback)`: runs the XAML app (and the CoreApplication loop) on this thread.
pub fn application_start(callback: &ApplicationInitializationCallback) -> Result<()> {
    let statics = factory("Windows.UI.Xaml.Application", &IID_APPLICATION_STATICS)?;
    unsafe {
        let start: unsafe extern "system" fn(*mut c_void, *mut c_void) -> HRESULT =
            slot(&statics, 7);
        start(statics.as_raw(), callback.as_raw()).ok()
    }
}

// `Windows.UI.Xaml.IApplicationOverrides` (IID and method order read from Windows.UI.Xaml.winmd),
// written in the shape windows-bindgen emits for implementable interfaces. Every method takes one
// activation-args interface pointer.
windows_core::imp::define_interface!(
    IApplicationOverrides,
    IApplicationOverrides_Vtbl,
    0x25f99ff7_9347_459a_9fac_b2d0e11c1a0f
);
impl windows_core::RuntimeType for IApplicationOverrides {
    const SIGNATURE: windows_core::imp::ConstBuffer =
        windows_core::imp::ConstBuffer::for_interface::<Self>();
}
windows_core::imp::interface_hierarchy!(
    IApplicationOverrides,
    windows_core::IUnknown,
    windows_core::IInspectable
);
impl windows_core::RuntimeName for IApplicationOverrides {
    const NAME: &'static str = "Windows.UI.Xaml.IApplicationOverrides";
}
pub trait IApplicationOverrides_Impl: windows_core::IUnknownImpl {
    fn OnActivated(&self, args: *mut c_void) -> HRESULT;
    fn OnLaunched(&self, args: *mut c_void) -> HRESULT;
    fn OnFileActivated(&self, args: *mut c_void) -> HRESULT;
    fn OnSearchActivated(&self, args: *mut c_void) -> HRESULT;
    fn OnShareTargetActivated(&self, args: *mut c_void) -> HRESULT;
    fn OnFileOpenPickerActivated(&self, args: *mut c_void) -> HRESULT;
    fn OnFileSavePickerActivated(&self, args: *mut c_void) -> HRESULT;
    fn OnCachedFileUpdaterActivated(&self, args: *mut c_void) -> HRESULT;
    fn OnWindowCreated(&self, args: *mut c_void) -> HRESULT;
}
impl IApplicationOverrides_Vtbl {
    pub const fn new<Identity: IApplicationOverrides_Impl, const OFFSET: isize>() -> Self {
        unsafe extern "system" fn OnActivated<
            Identity: IApplicationOverrides_Impl,
            const OFFSET: isize,
        >(
            this: *mut c_void,
            args: *mut c_void,
        ) -> HRESULT {
            unsafe {
                IApplicationOverrides_Impl::OnActivated(
                    &*((this as *const *const ()).offset(OFFSET) as *const Identity),
                    args,
                )
            }
        }
        unsafe extern "system" fn OnLaunched<
            Identity: IApplicationOverrides_Impl,
            const OFFSET: isize,
        >(
            this: *mut c_void,
            args: *mut c_void,
        ) -> HRESULT {
            unsafe {
                IApplicationOverrides_Impl::OnLaunched(
                    &*((this as *const *const ()).offset(OFFSET) as *const Identity),
                    args,
                )
            }
        }
        unsafe extern "system" fn OnFileActivated<
            Identity: IApplicationOverrides_Impl,
            const OFFSET: isize,
        >(
            this: *mut c_void,
            args: *mut c_void,
        ) -> HRESULT {
            unsafe {
                IApplicationOverrides_Impl::OnFileActivated(
                    &*((this as *const *const ()).offset(OFFSET) as *const Identity),
                    args,
                )
            }
        }
        unsafe extern "system" fn OnSearchActivated<
            Identity: IApplicationOverrides_Impl,
            const OFFSET: isize,
        >(
            this: *mut c_void,
            args: *mut c_void,
        ) -> HRESULT {
            unsafe {
                IApplicationOverrides_Impl::OnSearchActivated(
                    &*((this as *const *const ()).offset(OFFSET) as *const Identity),
                    args,
                )
            }
        }
        unsafe extern "system" fn OnShareTargetActivated<
            Identity: IApplicationOverrides_Impl,
            const OFFSET: isize,
        >(
            this: *mut c_void,
            args: *mut c_void,
        ) -> HRESULT {
            unsafe {
                IApplicationOverrides_Impl::OnShareTargetActivated(
                    &*((this as *const *const ()).offset(OFFSET) as *const Identity),
                    args,
                )
            }
        }
        unsafe extern "system" fn OnFileOpenPickerActivated<
            Identity: IApplicationOverrides_Impl,
            const OFFSET: isize,
        >(
            this: *mut c_void,
            args: *mut c_void,
        ) -> HRESULT {
            unsafe {
                IApplicationOverrides_Impl::OnFileOpenPickerActivated(
                    &*((this as *const *const ()).offset(OFFSET) as *const Identity),
                    args,
                )
            }
        }
        unsafe extern "system" fn OnFileSavePickerActivated<
            Identity: IApplicationOverrides_Impl,
            const OFFSET: isize,
        >(
            this: *mut c_void,
            args: *mut c_void,
        ) -> HRESULT {
            unsafe {
                IApplicationOverrides_Impl::OnFileSavePickerActivated(
                    &*((this as *const *const ()).offset(OFFSET) as *const Identity),
                    args,
                )
            }
        }
        unsafe extern "system" fn OnCachedFileUpdaterActivated<
            Identity: IApplicationOverrides_Impl,
            const OFFSET: isize,
        >(
            this: *mut c_void,
            args: *mut c_void,
        ) -> HRESULT {
            unsafe {
                IApplicationOverrides_Impl::OnCachedFileUpdaterActivated(
                    &*((this as *const *const ()).offset(OFFSET) as *const Identity),
                    args,
                )
            }
        }
        unsafe extern "system" fn OnWindowCreated<
            Identity: IApplicationOverrides_Impl,
            const OFFSET: isize,
        >(
            this: *mut c_void,
            args: *mut c_void,
        ) -> HRESULT {
            unsafe {
                IApplicationOverrides_Impl::OnWindowCreated(
                    &*((this as *const *const ()).offset(OFFSET) as *const Identity),
                    args,
                )
            }
        }
        Self {
            base__: windows_core::IInspectable_Vtbl::new::<Identity, IApplicationOverrides, OFFSET>(
            ),
            OnActivated: OnActivated::<Identity, OFFSET>,
            OnLaunched: OnLaunched::<Identity, OFFSET>,
            OnFileActivated: OnFileActivated::<Identity, OFFSET>,
            OnSearchActivated: OnSearchActivated::<Identity, OFFSET>,
            OnShareTargetActivated: OnShareTargetActivated::<Identity, OFFSET>,
            OnFileOpenPickerActivated: OnFileOpenPickerActivated::<Identity, OFFSET>,
            OnFileSavePickerActivated: OnFileSavePickerActivated::<Identity, OFFSET>,
            OnCachedFileUpdaterActivated: OnCachedFileUpdaterActivated::<Identity, OFFSET>,
            OnWindowCreated: OnWindowCreated::<Identity, OFFSET>,
        }
    }
    pub fn matches(iid: &GUID) -> bool {
        iid == &<IApplicationOverrides as Interface>::IID
    }
}
#[repr(C)]
pub struct IApplicationOverrides_Vtbl {
    pub base__: windows_core::IInspectable_Vtbl,
    pub OnActivated: unsafe extern "system" fn(*mut c_void, *mut c_void) -> HRESULT,
    pub OnLaunched: unsafe extern "system" fn(*mut c_void, *mut c_void) -> HRESULT,
    pub OnFileActivated: unsafe extern "system" fn(*mut c_void, *mut c_void) -> HRESULT,
    pub OnSearchActivated: unsafe extern "system" fn(*mut c_void, *mut c_void) -> HRESULT,
    pub OnShareTargetActivated: unsafe extern "system" fn(*mut c_void, *mut c_void) -> HRESULT,
    pub OnFileOpenPickerActivated: unsafe extern "system" fn(*mut c_void, *mut c_void) -> HRESULT,
    pub OnFileSavePickerActivated: unsafe extern "system" fn(*mut c_void, *mut c_void) -> HRESULT,
    pub OnCachedFileUpdaterActivated:
        unsafe extern "system" fn(*mut c_void, *mut c_void) -> HRESULT,
    pub OnWindowCreated: unsafe extern "system" fn(*mut c_void, *mut c_void) -> HRESULT,
}

const IID_APPLICATION2: GUID = GUID::from_u128(0x019104be_522a_5904_f52f_de72010429e0);

/// `Application.RequiresPointerMode = WhenRequested` (IApplication2 slot 9) on the composed
/// Application's inner object: no Xbox "mouse mode" cursor, gamepad focus navigation instead.
pub fn application_disable_pointer_mode(inner: &IInspectable) -> Result<()> {
    unsafe {
        let mut app2 = std::ptr::null_mut();
        inner.query(&IID_APPLICATION2, &mut app2).ok()?;
        let app2 = IInspectable::from_raw(app2);
        let put: unsafe extern "system" fn(*mut c_void, i32) -> HRESULT = slot(&app2, 9);
        put(app2.as_raw(), 1).ok()
    }
}

const IID_COMPOSITION_TARGET_STATICS: GUID =
    GUID::from_u128(0x2b1af03d_1ed2_4b59_bd00_7594ee92832b);

/// `CompositionTarget.Rendering += handler` (ICompositionTargetStatics slot 6): once per frame.
pub fn composition_target_on_rendering(
    handler: &windows::Foundation::EventHandler<IInspectable>,
) -> Result<i64> {
    let statics = factory(
        "Windows.UI.Xaml.Media.CompositionTarget",
        &IID_COMPOSITION_TARGET_STATICS,
    )?;
    unsafe {
        let add: unsafe extern "system" fn(*mut c_void, *mut c_void, *mut i64) -> HRESULT =
            slot(&statics, 6);
        let mut token = 0i64;
        add(statics.as_raw(), handler.as_raw(), &mut token).ok()?;
        Ok(token)
    }
}

/// The controlling (outer) object of a derived Application, the COM aggregation C++/WinRT builds
/// for `struct App : ApplicationT<App>`: it answers IApplicationOverrides itself and hands every
/// other interface to the system Application it aggregates. `Application.Current` is this object,
/// so XAML's own queries on it (IApplication for RequestedTheme, IApplication2, ...) must reach the
/// inner one; windows-rs `#[implement]` objects can't delegate like that (a RevealBrush on a default
/// ListViewItem then fails with E_NOINTERFACE and XAML fail-fasts).
#[repr(C)]
struct AppOuter {
    vtbl: *const IApplicationOverrides_Vtbl,
    refs: std::sync::atomic::AtomicU32,
    /// The inner object's non-delegating IInspectable (owned).
    inner: std::cell::Cell<*mut c_void>,
    on_launched: fn(),
}

const S_OK: HRESULT = HRESULT(0);
const E_NOINTERFACE: HRESULT = HRESULT(0x80004002u32 as i32);

impl AppOuter {
    const VTBL: IApplicationOverrides_Vtbl = IApplicationOverrides_Vtbl {
        base__: windows_core::IInspectable_Vtbl {
            base: windows_core::IUnknown_Vtbl {
                QueryInterface: Self::query,
                AddRef: Self::add_ref,
                Release: Self::release,
            },
            GetIids: Self::get_iids,
            GetRuntimeClassName: Self::get_runtime_class_name,
            GetTrustLevel: Self::get_trust_level,
        },
        OnActivated: Self::ignore,
        OnLaunched: Self::launched,
        OnFileActivated: Self::ignore,
        OnSearchActivated: Self::ignore,
        OnShareTargetActivated: Self::ignore,
        OnFileOpenPickerActivated: Self::ignore,
        OnFileSavePickerActivated: Self::ignore,
        OnCachedFileUpdaterActivated: Self::ignore,
        OnWindowCreated: Self::ignore,
    };

    unsafe fn get<'a>(this: *mut c_void) -> &'a Self {
        unsafe { &*(this as *const Self) }
    }
    /// A slot of the inner object's IInspectable vtable.
    unsafe fn inner_slot<T: Copy>(&self, index: usize) -> T {
        unsafe {
            let vtbl = *(self.inner.get() as *const *const usize);
            std::mem::transmute_copy(&*vtbl.add(index))
        }
    }

    unsafe extern "system" fn query(
        this: *mut c_void,
        iid: *const GUID,
        out: *mut *mut c_void,
    ) -> HRESULT {
        unsafe {
            if iid.is_null() || out.is_null() {
                return HRESULT(0x80004003u32 as i32); // E_POINTER
            }
            let iid = &*iid;
            if *iid == windows_core::IUnknown::IID
                || *iid == IInspectable::IID
                || *iid == IApplicationOverrides::IID
                || *iid == <windows_core::imp::IAgileObject as Interface>::IID
            {
                *out = this;
                Self::add_ref(this);
                return S_OK;
            }
            let me = Self::get(this);
            if me.inner.get().is_null() {
                *out = std::ptr::null_mut();
                return E_NOINTERFACE;
            }
            let qi: unsafe extern "system" fn(
                *mut c_void,
                *const GUID,
                *mut *mut c_void,
            ) -> HRESULT = me.inner_slot(0);
            qi(me.inner.get(), iid, out)
        }
    }
    unsafe extern "system" fn add_ref(this: *mut c_void) -> u32 {
        unsafe {
            Self::get(this)
                .refs
                .fetch_add(1, std::sync::atomic::Ordering::Relaxed)
                + 1
        }
    }
    unsafe extern "system" fn release(this: *mut c_void) -> u32 {
        unsafe {
            let left = Self::get(this)
                .refs
                .fetch_sub(1, std::sync::atomic::Ordering::AcqRel)
                - 1;
            if left == 0 {
                let me = Box::from_raw(this as *mut Self);
                if !me.inner.get().is_null() {
                    let rel: unsafe extern "system" fn(*mut c_void) -> u32 = me.inner_slot(2);
                    rel(me.inner.get());
                }
            }
            left
        }
    }
    unsafe extern "system" fn get_iids(
        this: *mut c_void,
        count: *mut u32,
        iids: *mut *mut GUID,
    ) -> HRESULT {
        unsafe {
            let f: unsafe extern "system" fn(*mut c_void, *mut u32, *mut *mut GUID) -> HRESULT =
                Self::get(this).inner_slot(3);
            f(Self::get(this).inner.get(), count, iids)
        }
    }
    unsafe extern "system" fn get_runtime_class_name(
        this: *mut c_void,
        name: *mut *mut c_void,
    ) -> HRESULT {
        unsafe {
            let f: unsafe extern "system" fn(*mut c_void, *mut *mut c_void) -> HRESULT =
                Self::get(this).inner_slot(4);
            f(Self::get(this).inner.get(), name)
        }
    }
    unsafe extern "system" fn get_trust_level(this: *mut c_void, level: *mut i32) -> HRESULT {
        unsafe {
            let f: unsafe extern "system" fn(*mut c_void, *mut i32) -> HRESULT =
                Self::get(this).inner_slot(5);
            f(Self::get(this).inner.get(), level)
        }
    }
    unsafe extern "system" fn launched(this: *mut c_void, _args: *mut c_void) -> HRESULT {
        unsafe { (Self::get(this).on_launched)() };
        S_OK
    }
    unsafe extern "system" fn ignore(_this: *mut c_void, _args: *mut c_void) -> HRESULT {
        S_OK
    }
}

/// Creates the app's derived Application (see `AppOuter`); `on_launched` runs from OnLaunched.
/// Returns the inner (system) Application, for the setters the host calls on it. The composed
/// object lives for the process, as `Application.Current`.
pub fn application_compose(on_launched: fn()) -> Result<IInspectable> {
    let f = factory("Windows.UI.Xaml.Application", &IID_APPLICATION_FACTORY)?;
    let outer = Box::into_raw(Box::new(AppOuter {
        vtbl: &AppOuter::VTBL,
        refs: std::sync::atomic::AtomicU32::new(1),
        inner: std::cell::Cell::new(std::ptr::null_mut()),
        on_launched,
    }));
    unsafe {
        let create: unsafe extern "system" fn(
            *mut c_void,
            *mut c_void,
            *mut *mut c_void,
            *mut *mut c_void,
        ) -> HRESULT = slot(&f, 6);
        let (mut inner, mut app) = (std::ptr::null_mut(), std::ptr::null_mut());
        create(f.as_raw(), outer as *mut c_void, &mut inner, &mut app).ok()?;
        (*outer).inner.set(inner);
        // `app` (the composed IApplication, counted on the outer) keeps the object alive.
        std::mem::forget(IInspectable::from_raw(app));
        Ok(IInspectable::from_raw_borrowed(&inner).unwrap().clone())
    }
}

/// `Window.Current` (its default IWindow interface).
pub fn window_current() -> Result<IInspectable> {
    let statics = factory("Windows.UI.Xaml.Window", &IID_WINDOW_STATICS)?;
    unsafe {
        let get: unsafe extern "system" fn(*mut c_void, *mut *mut c_void) -> HRESULT =
            slot(&statics, 6);
        let mut w = std::ptr::null_mut();
        get(statics.as_raw(), &mut w).ok()?;
        Ok(IInspectable::from_raw(w))
    }
}

/// `IWindow.Activate()`.
pub fn window_activate(window: &IInspectable) -> Result<()> {
    unsafe {
        let activate: unsafe extern "system" fn(*mut c_void) -> HRESULT = slot(window, 20);
        activate(window.as_raw()).ok()
    }
}

windows_core::imp::define_interface!(
    ApplicationInitializationCallback,
    ApplicationInitializationCallback_Vtbl,
    0xb6351c55_c284_46e4_8310_fb0967fab76f
);
impl windows_core::RuntimeType for ApplicationInitializationCallback {
    const SIGNATURE: windows_core::imp::ConstBuffer =
        windows_core::imp::ConstBuffer::for_interface::<Self>();
}
impl ApplicationInitializationCallback {
    pub fn new<
        F: FnMut(windows_core::Ref<'_, windows_core::IInspectable>) -> windows_core::Result<()>
            + Send
            + 'static,
    >(
        invoke: F,
    ) -> Self {
        let com = ApplicationInitializationCallbackBox {
            vtable: &ApplicationInitializationCallbackBox::<F>::VTABLE,
            count: windows_core::imp::RefCount::new(1),
            invoke,
        };
        unsafe { core::mem::transmute(windows_core::imp::Box::new(com)) }
    }
    pub fn Invoke<P0>(&self, p: P0) -> windows_core::Result<()>
    where
        P0: windows_core::Param<windows_core::IInspectable>,
    {
        let this = self;
        unsafe {
            (windows_core::Interface::vtable(this).Invoke)(
                windows_core::Interface::as_raw(this),
                p.param().abi(),
            )
            .ok()
        }
    }
}
#[repr(C)]
#[doc(hidden)]
pub struct ApplicationInitializationCallback_Vtbl {
    base__: windows_core::IUnknown_Vtbl,
    Invoke: unsafe extern "system" fn(
        this: *mut core::ffi::c_void,
        p: *mut core::ffi::c_void,
    ) -> windows_core::HRESULT,
}
#[repr(C)]
struct ApplicationInitializationCallbackBox<
    F: FnMut(windows_core::Ref<'_, windows_core::IInspectable>) -> windows_core::Result<()>
        + Send
        + 'static,
> {
    vtable: *const ApplicationInitializationCallback_Vtbl,
    invoke: F,
    count: windows_core::imp::RefCount,
}
impl<
        F: FnMut(windows_core::Ref<'_, windows_core::IInspectable>) -> windows_core::Result<()>
            + Send
            + 'static,
    > ApplicationInitializationCallbackBox<F>
{
    const VTABLE: ApplicationInitializationCallback_Vtbl = ApplicationInitializationCallback_Vtbl {
        base__: windows_core::IUnknown_Vtbl {
            QueryInterface: Self::QueryInterface,
            AddRef: Self::AddRef,
            Release: Self::Release,
        },
        Invoke: Self::Invoke,
    };
    unsafe extern "system" fn QueryInterface(
        this: *mut core::ffi::c_void,
        iid: *const windows_core::GUID,
        interface: *mut *mut core::ffi::c_void,
    ) -> windows_core::HRESULT {
        unsafe {
            let this = this as *mut *mut core::ffi::c_void as *mut Self;
            if iid.is_null() || interface.is_null() {
                return windows_core::HRESULT(-2147467261);
            }
            *interface = if *iid
                == <ApplicationInitializationCallback as windows_core::Interface>::IID
                || *iid == <windows_core::IUnknown as windows_core::Interface>::IID
                || *iid == <windows_core::imp::IAgileObject as windows_core::Interface>::IID
            {
                &mut (*this).vtable as *mut _ as _
            } else if *iid == <windows_core::imp::IMarshal as windows_core::Interface>::IID {
                (*this).count.add_ref();
                return windows_core::imp::marshaler(
                    core::mem::transmute(&mut (*this).vtable as *mut _ as *mut core::ffi::c_void),
                    interface,
                );
            } else {
                core::ptr::null_mut()
            };
            if (*interface).is_null() {
                windows_core::HRESULT(-2147467262)
            } else {
                (*this).count.add_ref();
                windows_core::HRESULT(0)
            }
        }
    }
    unsafe extern "system" fn AddRef(this: *mut core::ffi::c_void) -> u32 {
        unsafe {
            let this = this as *mut *mut core::ffi::c_void as *mut Self;
            (*this).count.add_ref()
        }
    }
    unsafe extern "system" fn Release(this: *mut core::ffi::c_void) -> u32 {
        unsafe {
            let this = this as *mut *mut core::ffi::c_void as *mut Self;
            let remaining = (*this).count.release();
            if remaining == 0 {
                let _ = windows_core::imp::Box::from_raw(this);
            }
            remaining
        }
    }
    unsafe extern "system" fn Invoke(
        this: *mut core::ffi::c_void,
        p: *mut core::ffi::c_void,
    ) -> windows_core::HRESULT {
        unsafe {
            let this = &mut *(this as *mut *mut core::ffi::c_void as *mut Self);
            (this.invoke)(core::mem::transmute_copy(&p)).into()
        }
    }
}
