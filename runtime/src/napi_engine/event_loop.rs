//! The standalone host event loop: the piece that turns a bare engine + napi_env into an app
//! runtime. One iteration: drain engine microtasks, pump the Windows message queue (STA WinRT
//! async completions and cross-apartment delegate invokes arrive as messages), fire due timers,
//! then sleep until the next timer or message.
//!
//! The loop exits when it goes idle: no registered timers and a zero keep-alive count. The
//! keep-alive counter is exposed to JS as `__nsLoopRetain` / `__nsLoopRelease`; the prelude's
//! `NSWinRT.toPromise` retains while a WinRT async operation is outstanding and releases when it
//! settles, so `await`ing WinRT keeps the process alive exactly as long as needed (the same
//! ref-counted-pump contract as the Node package's nswinrt.js).
//!
//! Microtask draining is the only per-engine piece (`js_execute_pending_jobs` on the QuickJS/V8/
//! JSC shims, `jsr_drain_microtasks` on Hermes, a no-op on JSC which drains on VM exit), so the
//! host passes it in as a closure.

use std::cell::{Cell, RefCell};
use std::time::{Duration, Instant};

use napi::{Env, JsUnknown, ValueType};
use windows::Win32::UI::WindowsAndMessaging::{
    MsgWaitForMultipleObjectsEx, MWMO_INPUTAVAILABLE, QS_ALLINPUT,
};

use crate::napi_engine::timers;

thread_local! {
    /// The engine's microtask pump, for natives that drive the loop from inside JS.
    static DRAIN: RefCell<Option<Box<dyn FnMut()>>> = const { RefCell::new(None) };
    static KEEP_ALIVE: Cell<i64> = const { Cell::new(0) };
    /// `__nsRequestFrame()` was called: run the prelude's animation-frame callbacks at the next pump.
    static FRAME_REQUESTED: Cell<bool> = const { Cell::new(false) };
}

pub(crate) fn retain() {
    KEEP_ALIVE.with(|k| k.set(k.get() + 1));
}

pub(crate) fn release() {
    KEEP_ALIVE.with(|k| k.set((k.get() - 1).max(0)));
}

/// Install `__nsLoopRetain` / `__nsLoopRelease` on the global object (install-if-missing; on
/// Node these are never consulted because nswinrt.js manages its own pump lifecycle).
pub fn install_loop_natives(env: &Env) -> napi::Result<()> {
    let mut global = env.get_global()?;
    let request_frame = env.create_function_from_closure("__nsRequestFrame", |_ctx| {
        FRAME_REQUESTED.with(|r| r.set(true));
        Ok(())
    })?;
    global.set_named_property("__nsRequestFrame", request_frame)?;
    let present = matches!(
        global
            .get_named_property::<JsUnknown>("__nsLoopRetain")
            .and_then(|v| v.get_type()),
        Ok(ValueType::Function)
    );
    if present {
        return Ok(());
    }
    let retain_fn = env.create_function_from_closure("__nsLoopRetain", |_ctx| {
        retain();
        Ok(())
    })?;
    global.set_named_property("__nsLoopRetain", retain_fn)?;
    let release_fn = env.create_function_from_closure("__nsLoopRelease", |_ctx| {
        release();
        Ok(())
    })?;
    global.set_named_property("__nsLoopRelease", release_fn)?;
    Ok(())
}

/// Register the engine's microtask pump (the closure hosts pass to `pump_once`) so
/// `createPumpingRequire` can drive the loop from inside a JS call.
pub fn set_microtask_drain(drain: impl FnMut() + 'static) {
    DRAIN.with(|d| *d.borrow_mut() = Some(Box::new(drain)));
}

/// Runs the registered drain. Hosts drain through this too, so a nested call (from a microtask)
/// is a no-op, as a V8 microtask checkpoint is.
pub fn drain_microtasks() {
    let Some(mut drain) = DRAIN.with(|d| d.borrow_mut().take()) else {
        return;
    };
    drain();
    DRAIN.with(|d| {
        let mut slot = d.borrow_mut();
        if slot.is_none() {
            *slot = Some(drain);
        }
    });
}

/// `__nsRunLoopTurn(pumpTasks, pumpRunLoop)`: drain microtasks and, when pumping, run one loop
/// iteration (Win32 messages only with `pump_run_loop`), then wait briefly for more work.
pub(crate) fn run_loop_turn(env: &Env, pump_tasks: bool, pump_run_loop: bool) {
    drain_microtasks();
    if !pump_tasks {
        return;
    }
    let mut drain = drain_microtasks;
    pump_iteration(env, &mut drain, pump_run_loop);
    let wait_ms = if timers::has_immediates() {
        0
    } else {
        timers::next_due()
            .map(|due| due.saturating_duration_since(Instant::now()).as_millis() as u32)
            .unwrap_or(1)
            .min(1)
    };
    unsafe {
        MsgWaitForMultipleObjectsEx(None, wait_ms, QS_ALLINPUT, MWMO_INPUTAVAILABLE);
    }
}

/// Run one iteration of the loop: drain microtasks, pump the Windows message queue, fire due
/// timers and immediates (draining microtasks between each). This is the unit the blocking
/// `run_event_loop` repeats; hosts that own their own frame loop (e.g. the WinUI 3 DLL, driven
/// from `CompositionTarget.Rendering`) call it directly once per frame instead.
pub fn pump_once<F: FnMut()>(env: &Env, drain_microtasks: &mut F) {
    pump_iteration(env, drain_microtasks, true);
}

/// `pump_once` for a host that calls it from its own message loop: Win32 messages are left to that
/// loop when it is XAML's (see `ui_dispatcher::host_pumps_messages`).
pub fn pump_once_from_host<F: FnMut()>(env: &Env, drain_microtasks: &mut F) {
    pump_iteration(env, drain_microtasks, !crate::ui_dispatcher::host_pumps_messages());
}

fn pump_iteration<F: FnMut()>(env: &Env, drain_microtasks: &mut F, pump_messages: bool) {
    // Native addons' threadsafe-function calls and async-work completions (node_api's job queue).
    #[cfg(feature = "node_api")]
    crate::node_api::drain();
    drain_microtasks();
    if pump_messages {
        crate::pump_messages();
    }
    drain_microtasks();
    crate::napi_engine::websocket::pump(env);
    drain_microtasks();
    timers::run_due_timers(env);
    drain_microtasks();
    // Check phase: immediates queued so far (including by this iteration's timer callbacks)
    // fire now; ones they queue themselves wait for the next iteration.
    timers::run_due_immediates(env);
    drain_microtasks();
    run_animation_frames(env);
    drain_microtasks();
}

/// `requestAnimationFrame` (the prelude queues the callbacks): as in the classic runtime
/// (`animation_frames.rs`), they run once per host pump, which a XAML host drives once per
/// compositor frame. Callbacks requested during a frame run in the next.
fn run_animation_frames(env: &Env) {
    if !FRAME_REQUESTED.with(|r| r.replace(false)) {
        return;
    }
    let run = env
        .get_global()
        .and_then(|g| g.get_named_property::<napi::JsFunction>("__nsRunAnimationFrames"));
    if let Ok(run) = run {
        let _ = run.call_without_args(None);
    }
}

/// True when the loop has no more work: no registered timers and a zero keep-alive count.
pub fn is_idle() -> bool {
    !timers::has_pending() && KEEP_ALIVE.with(|k| k.get()) <= 0
}

/// Run the event loop until idle (no timers pending, keep-alive count zero). Returns `true` on a
/// clean idle exit, `false` if `deadline` elapsed first (used by demos/tests as a hang guard;
/// pass `None` for a real app).
pub fn run_event_loop<F: FnMut()>(
    env: &Env,
    mut drain_microtasks: F,
    deadline: Option<Duration>,
) -> bool {
    let start = Instant::now();
    loop {
        pump_once(env, &mut drain_microtasks);

        if is_idle() {
            return true;
        }
        if let Some(limit) = deadline {
            if start.elapsed() >= limit {
                return false;
            }
        }

        // Sleep until the next timer is due or input arrives, capped so DispatcherQueue work
        // (pumped inside pump_messages, not signaled through the message queue) never starves.
        // Pending immediates run on the very next iteration, so don't sleep at all.
        let wait_ms = if timers::has_immediates() {
            0
        } else {
            timers::next_due()
                .map(|due| due.saturating_duration_since(Instant::now()).as_millis() as u32)
                .unwrap_or(50)
                .min(50)
        };
        unsafe {
            MsgWaitForMultipleObjectsEx(None, wait_ms, QS_ALLINPUT, MWMO_INPUTAVAILABLE);
        }
    }
}
