//! UWP host for the NativeScript runtime on Xbox (Developer Mode).
//!
//! System XAML (`Windows.UI.Xaml`; Xbox runs neither WinUI 3 nor .NET hosts) bootstrapped with
//! `Application.Start`. In OnLaunched the runtime boots from the package's `app\` folder and runs
//! the bundle named by `app\package.json`'s `main` on the XAML UI thread. Host progress and JS
//! errors go to `LocalState\host.log`, console output to `LocalState\console.log`; Device Portal
//! (and `ns run xbox`) reads both.
#![windows_subsystem = "windows"]

use std::ffi::{c_char, CStr, CString};
use std::io::Write;
use std::sync::Mutex;

use windows::core::Result;
use windows::ApplicationModel::Package;
use windows::Storage::ApplicationData;
use windows::Win32::System::WinRT::{RoInitialize, RO_INIT_MULTITHREADED};

mod xaml;
mod ns;

static LOG: Mutex<Option<std::fs::File>> = Mutex::new(None);

/// The key a source-protected release build's `app.nsbundle` is sealed with. The exe ships with
/// zeros after the marker; `ns build xbox --release` writes the build's key into its copy of the
/// exe (the WinUI template compiles it in instead, which a prebuilt host can't). Zeros: no key.
#[used]
static BUNDLE_KEY_SLOT: [u8; 48] = {
    let marker = *b"NSXBOX:BUNDLEKEY";
    let mut slot = [0u8; 48];
    let mut i = 0;
    while i < marker.len() {
        slot[i] = marker[i];
        i += 1;
    }
    slot
};

fn bundle_key() -> Option<String> {
    // Volatile: the slot's contents are only known once the CLI has patched the file.
    let slot = unsafe { std::ptr::read_volatile(&BUNDLE_KEY_SLOT) };
    let key = &slot[16..];
    if key.iter().all(|b| *b == 0) {
        return None;
    }
    Some(key.iter().map(|b| format!("{b:02x}")).collect())
}

/// Whether this is a debug build's host, which loads the app from the Vite dev server. The exe
/// ships as a release host (a zero after the marker); `ns run xbox` and debug `ns build xbox` set
/// the byte in their copy of the exe, the way the WinUI template picks its devtools DLL for Debug.
#[used]
static DEBUG_HOST_SLOT: [u8; 17] = {
    let marker = *b"NSXBOX:DEBUGHOST";
    let mut slot = [0u8; 17];
    let mut i = 0;
    while i < marker.len() {
        slot[i] = marker[i];
        i += 1;
    }
    slot
};

fn marks_debug_host(slot: &[u8; 17]) -> bool {
    slot[16] == 1
}

fn debug_host() -> bool {
    // Volatile: the slot's contents are only known once the CLI has patched the file.
    marks_debug_host(&unsafe { std::ptr::read_volatile(&DEBUG_HOST_SLOT) })
}

/// A file from the sealed `app.nsbundle` if the app has one, else from disk.
fn read_app_file(path: &str) -> Option<String> {
    ns::runtime_read_protected_file(path).or_else(|| std::fs::read_to_string(path).ok())
}

fn log(msg: &str) {
    if let Some(f) = LOG.lock().unwrap().as_mut() {
        let _ = writeln!(f, "{msg}");
        let _ = f.flush();
    }
}

fn c(s: &str) -> CString {
    CString::new(s).unwrap_or_default()
}

fn take_js_error() -> Option<String> {
    let p = ns::runtime_get_last_js_error();
    if p.is_null() {
        return None;
    }
    let s = unsafe { CStr::from_ptr(p as *const c_char) }
        .to_string_lossy()
        .into_owned();
    ns::runtime_free_js_error(p);
    Some(s)
}

fn open_log() -> Result<()> {
    let local = ApplicationData::Current()?
        .LocalFolder()?
        .Path()?
        .to_string();
    *LOG.lock().unwrap() = std::fs::File::create(format!("{local}\\host.log")).ok();
    // The runtime's console goes to OutputDebugString and stderr. A UWP app has no stderr, so
    // send it to LocalState\console.log (Rust's stderr looks the handle up on every write).
    if let Ok(file) = std::fs::File::create(format!("{local}\\console.log")) {
        use std::os::windows::io::IntoRawHandle;
        use windows::Win32::Foundation::HANDLE;
        use windows::Win32::System::Console::{SetStdHandle, STD_ERROR_HANDLE};
        let handle = HANDLE(file.into_raw_handle());
        if let Err(e) = unsafe { SetStdHandle(STD_ERROR_HANDLE, handle) } {
            log(&format!("[host] console.log redirect: {e:?}"));
        }
    }
    Ok(())
}

fn boot() -> Result<()> {
    let local = ApplicationData::Current()?
        .LocalFolder()?
        .Path()?
        .to_string();
    let install = Package::Current()?.InstalledLocation()?.Path()?.to_string();
    log(&format!("[host] install={install}"));
    log(&format!("[host] local={local}"));

    // As on desktop, where the current directory is the exe's folder (a UWP process starts
    // elsewhere): the runtime falls back to it for paths it gets without a base.
    if let Err(e) = std::env::set_current_dir(&install) {
        log(&format!("[host] set_current_dir: {e}"));
    }
    ns::runtime_set_local_folder(c(&local).as_ptr());
    if let Some(key) = bundle_key() {
        let ok = ns::runtime_set_bundle_key(&key);
        log(&format!("[host] bundle key set={ok}"));
    }
    if debug_host() {
        let ok = ns::runtime_set_debug_build(true);
        log(&format!("[host] debug host set={ok}"));
    }
    // The runtime's app root is the package folder, as the WinUI template passes it (its exe's
    // folder): it adds `app\` itself, e.g. resolving a webpack bundle's top-level
    // `require("./runtime.js")` against `<root>\app\bundle.js`.
    let rt = ns::runtime_init(c(&install).as_ptr());
    let app_root = format!("{install}\\app");
    log(&format!("[host] runtime_init ok={}", rt != 0));
    if rt == 0 {
        return Ok(());
    }
    match resolve_bundle_entry(&app_root) {
        Some(entry) => run_bundle(rt, &entry),
        None => log(&format!(
            "[host] no bundle in {app_root} (package.json main)"
        )),
    }
    Ok(())
}

/// The app bundle, as the Windows host finds it: `app\package.json`'s `main` (default `bundle`),
/// preferring the ES-module build Vite emits (`.mjs`) over a classic webpack script (`.js`).
fn resolve_bundle_entry(app_root: &str) -> Option<String> {
    // Read through the sealed bundle when there is one: a protected build keeps no JS on disk.
    let main = read_app_file(&format!("{app_root}\\package.json"))
        .and_then(|json| {
            let after = json.split("\"main\"").nth(1)?;
            let value = after.split('"').nth(1)?;
            Some(value.trim_start_matches("./").replace('/', "\\"))
        })
        .unwrap_or_else(|| "bundle".into());
    let base = main.trim_end_matches(".mjs").trim_end_matches(".js");
    [
        format!("{app_root}\\{base}.mjs"),
        format!("{app_root}\\{base}.js"),
    ]
    .into_iter()
    .find(|p| std::path::Path::new(p).is_file() || ns::runtime_read_protected_file(p).is_some())
}

/// Runs a core app bundle. Core's Windows code opens its own `Window`, which UWP doesn't allow,
/// but adopts a host-supplied one (`__nsOwnedWindow`): hand it the app's only window.
fn run_bundle(rt: i64, entry: &str) {
    log(&format!("[host] bundle {entry}"));
    let prelude = "globalThis.__nsOwnedWindow = Windows.UI.Xaml.Window.Current;";
    ns::runtime_runscript(rt, c(prelude).as_ptr(), c("ns-xbox-prelude.js").as_ptr());
    if let Some(err) = take_js_error() {
        log(&format!("[host] js (prelude): {err}"));
    }
    let Some(src) = read_app_file(entry) else {
        return log(&format!("[host] read {entry} failed"));
    };
    // Modules resolve their imports (chunks) relative to their own path, so pass the full path;
    // a classic script keeps its short name, as on Windows.
    let name = if entry.ends_with(".mjs") {
        entry.to_string()
    } else {
        entry.rsplit('\\').next().unwrap_or(entry).to_string()
    };
    ns::runtime_runscript(rt, c(&src).as_ptr(), c(&name).as_ptr());
    if let Some(err) = take_js_error() {
        log(&format!("[host] js: {err}"));
    }
    log("[host] bundle returned");
}

fn main() -> Result<()> {
    std::panic::set_hook(Box::new(|info| log(&format!("[host] panic: {info}"))));
    // Application.Start must be called from the multi-threaded apartment; the view thread XAML
    // creates is the ASTA the runtime and XAML run on.
    unsafe { RoInitialize(RO_INIT_MULTITHREADED)? };
    let _ = open_log();
    log("[host] main");
    xaml::application_start(&xaml::ApplicationInitializationCallback::new(|_| {
        let r = init_xaml();
        if let Err(e) = &r {
            log(&format!("[host] xaml init error: {e:?}"));
        }
        r
    }))
}

/// The app's OnLaunched (see `xaml::application_compose`): XAML calls it once the main window
/// exists, the point where a XAML app sets Window.Content and activates.
fn on_launched() {
    log("[host] launched");
    if let Err(e) = boot() {
        log(&format!("[host] boot error: {e:?}"));
    }
    match xaml::window_current() {
        Ok(w) => window_activate_logged(&w),
        Err(e) => log(&format!("[host] Window.Current error: {e:?}")),
    }
    if let Err(e) = keep_back_button() {
        log(&format!("[host] BackRequested error: {e:?}"));
    }
    if let Err(e) = start_pump() {
        log(&format!("[host] pump error: {e:?}"));
    }
}

/// Drives the runtime like the WinUI template (App.xaml.cs StartPump): JS timers, rAF callbacks,
/// native-addon completions and microtasks run from `runtime_pump_timers`, scheduled once per frame
/// by CompositionTarget.Rendering plus a 100 ms DispatcherQueueTimer heartbeat for when frames stop.
/// The heartbeat stays quiet while frames arrive, so rAF callbacks only run on the vsync.
/// The pump itself runs as a separate dispatcher work item, never inside XAML's render walk (JS
/// mutating the tree there trips XAML's re-entrancy fail-fast), and at most one is queued at a time.
fn start_pump() -> Result<()> {
    use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
    use std::time::Instant;
    use windows::System::{DispatcherQueue, DispatcherQueueHandler};
    static QUEUED: AtomicBool = AtomicBool::new(false);
    static LAST_FRAME_MS: AtomicU64 = AtomicU64::new(0);
    let start = Instant::now();

    let queue = DispatcherQueue::GetForCurrentThread()?;
    let schedule = {
        let queue = queue.clone();
        move || {
            if QUEUED.swap(true, Ordering::AcqRel) {
                return;
            }
            let ok = queue.TryEnqueue(&DispatcherQueueHandler::new(|| {
                QUEUED.store(false, Ordering::Release);
                ns::runtime_pump_timers();
                Ok(())
            }));
            if !matches!(ok, Ok(true)) {
                QUEUED.store(false, Ordering::Release);
            }
        }
    };

    let on_frame = schedule.clone();
    xaml::composition_target_on_rendering(&windows::Foundation::EventHandler::new(move |_, _| {
        LAST_FRAME_MS.store(start.elapsed().as_millis() as u64, Ordering::Relaxed);
        on_frame();
        Ok(())
    }))?;

    let timer = queue.CreateTimer()?;
    timer.SetInterval(windows::Foundation::TimeSpan {
        Duration: 100 * 10_000,
    })?;
    timer.SetIsRepeating(true)?;
    timer.Tick(&windows::Foundation::TypedEventHandler::new(move |_, _| {
        let since_frame = start.elapsed().as_millis() as u64 - LAST_FRAME_MS.load(Ordering::Relaxed);
        if since_frame >= 100 {
            schedule();
        }
        Ok(())
    }))?;
    timer.Start()?;
    std::mem::forget(timer);
    log("[host] pump started");
    Ok(())
}

/// On Xbox, B raises SystemNavigationManager.BackRequested, and an unhandled one sends the app
/// back to Home. The app reads B itself (gamepad API / key events), so the host claims every one.
fn keep_back_button() -> Result<()> {
    use windows::UI::Core::{BackRequestedEventArgs, SystemNavigationManager};
    let nav = SystemNavigationManager::GetForCurrentView()?;
    nav.BackRequested(
        &windows::Foundation::EventHandler::<BackRequestedEventArgs>::new(|_, args| {
            if let Some(args) = args.as_ref() {
                args.SetHandled(true)?;
            }
            Ok(())
        }),
    )?;
    Ok(())
}

fn init_xaml() -> Result<()> {
    let inner = xaml::application_compose(on_launched)?;
    if let Err(e) = xaml::application_disable_pointer_mode(&inner) {
        log(&format!("[host] RequiresPointerMode: {e:?}"));
    }
    Ok(())
}

fn window_activate_logged(window: &windows_core::IInspectable) {
    match xaml::window_activate(window) {
        Ok(()) => log("[host] window activated"),
        Err(e) => log(&format!("[host] activate error: {e:?}")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_shipped_exe_is_a_release_host() {
        assert!(!marks_debug_host(&DEBUG_HOST_SLOT));
        assert_eq!(&DEBUG_HOST_SLOT[..16], b"NSXBOX:DEBUGHOST");
    }

    #[test]
    fn a_patched_exe_is_a_debug_host() {
        let mut slot = DEBUG_HOST_SLOT;
        slot[16] = 1;
        assert!(marks_debug_host(&slot));
        slot[16] = 2;
        assert!(!marks_debug_host(&slot));
    }
}
