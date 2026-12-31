use parking_lot::Mutex;
use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicBool, AtomicI32, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, OnceLock};
use std::thread;
use std::time::{Duration, Instant};

use v8;
use windows::core::PCWSTR;
use windows::Win32::Foundation::HANDLE;
use windows::Win32::System::Threading::{
    CreateEventW, CreateWaitableTimerExW, SetEvent, SetWaitableTimer, WaitForMultipleObjects,
    WaitForSingleObject, CREATE_WAITABLE_TIMER_HIGH_RESOLUTION, INFINITE, TIMER_ALL_ACCESS,
};

use crate::{ASYNC_PUMP_HOOK, DELEGATE_ISOLATE_PTR};

struct CallbackInfo {
    cb: v8::Global<v8::Function>,
    args: Vec<v8::Global<v8::Value>>,
    repeats: bool,
}

thread_local! {
    static TASKS: RefCell<HashMap<i32, CallbackInfo>> = RefCell::new(HashMap::new());
}

/// Called from `Runtime::drop` while the isolate is alive — the stored
/// `v8::Global`s must not outlive it.
pub(crate) fn clear_thread_tasks() {
    TASKS.with(|tasks| tasks.borrow_mut().clear());
}

struct TimerRef {
    due: Instant,
    id: i32,
}
thread_local! {
    // Per-thread channel used to receive fired timers targeted at this
    // thread's runtime. This prevents one thread's pump from draining timers
    // intended for another thread when tests run in parallel.
    static THREAD_QUEUE: RefCell<Option<(TimerThread, Receiver<Fired>)>> = const { RefCell::new(None) };
}

struct Fired {
    id: i32,
    at: Instant,
    queued: Arc<AtomicBool>,
}

#[derive(Clone)]
struct TimerThread {
    tx: Sender<Fired>,
    isolate: usize,
    wake_queued: Arc<AtomicBool>,
}

impl TimerThread {
    fn new(isolate: usize) -> (Self, Receiver<Fired>) {
        let (tx, rx) = mpsc::channel();
        (
            Self {
                tx,
                isolate,
                wake_queued: Arc::new(AtomicBool::new(false)),
            },
            rx,
        )
    }

    fn deliver(&self, fired: Fired) {
        if self.tx.send(fired).is_err() || self.wake_queued.swap(true, Ordering::AcqRel) {
            return;
        }
        let run = || {
            let _ = std::panic::catch_unwind(pump);
        };
        if !crate::enqueue_on_js_thread(self.isolate as *mut v8::Isolate, run) {
            self.wake_queued.store(false, Ordering::Release);
        }
    }
}

#[derive(Clone)]
struct TimerMeta {
    interval_ms: u64,
    repeats: bool,
    dest: TimerThread,
    queued: Arc<AtomicBool>,
}

struct Alarm {
    event: isize,
    timer: Option<isize>,
}

impl Alarm {
    fn new() -> Self {
        let event = unsafe { CreateEventW(None, false, false, None) }.unwrap_or_default();
        let timer = unsafe {
            CreateWaitableTimerExW(
                None,
                PCWSTR::null(),
                CREATE_WAITABLE_TIMER_HIGH_RESOLUTION,
                TIMER_ALL_ACCESS.0,
            )
        }
        .ok();
        Self {
            event: event.0 as isize,
            timer: timer.map(|timer| timer.0 as isize),
        }
    }

    fn signal(&self) {
        let _ = unsafe { SetEvent(HANDLE(self.event as *mut _)) };
    }

    fn wait(&self, duration: Option<Duration>) {
        let event = HANDLE(self.event as *mut _);
        let Some(duration) = duration else {
            unsafe { WaitForSingleObject(event, INFINITE) };
            return;
        };
        if let Some(timer) = self.timer {
            let timer = HANDLE(timer as *mut _);
            let due = -((duration.as_nanos() / 100).clamp(1, i64::MAX as u128) as i64);
            if unsafe { SetWaitableTimer(timer, &due, 0, None, None, false) }.is_ok() {
                unsafe { WaitForMultipleObjects(&[event, timer], false, INFINITE) };
                return;
            }
        }
        let millis = duration.as_millis().clamp(1, (INFINITE - 1) as u128) as u32;
        unsafe { WaitForSingleObject(event, millis) };
    }
}

struct SchedulerInner {
    timers: Vec<TimerRef>, // always sorted by due ascending
    metas: HashMap<i32, TimerMeta>,
    deleted: HashSet<i32>,
}

pub(crate) struct Scheduler {
    next_id: AtomicI32,
    inner: Mutex<SchedulerInner>,
    alarm: Alarm,
    // NOTE: the global tx/rx are removed in favor of per-thread receivers.
}

static SCHEDULER: OnceLock<Arc<Scheduler>> = OnceLock::new();

impl Scheduler {
    fn instance() -> Arc<Scheduler> {
        SCHEDULER
            .get_or_init(|| {
                let sched = Arc::new(Scheduler {
                    next_id: AtomicI32::new(1),
                    inner: Mutex::new(SchedulerInner {
                        timers: Vec::new(),
                        metas: HashMap::new(),
                        deleted: HashSet::new(),
                    }),
                    alarm: Alarm::new(),
                });

                // Spawn scheduler thread
                let runner = sched.clone();
                thread::Builder::new()
                    .name("ns-timer-scheduler".to_string())
                    .spawn(move || {
                        runner.run();
                    })
                    .ok();

                sched
            })
            .clone()
    }

    fn run(self: Arc<Self>) {
        loop {
            let mut guard = self.inner.lock();
            while guard.timers.is_empty() {
                drop(guard);
                self.alarm.wait(None);
                guard = self.inner.lock();
            }

            // Re-check in a loop to handle multiple timers becoming due
            loop {
                if guard.timers.is_empty() {
                    break;
                }
                let now = Instant::now();
                if guard.timers[0].due > now {
                    let wait_dur = guard.timers[0].due - now;
                    drop(guard);
                    self.alarm.wait(Some(wait_dur));
                    guard = self.inner.lock();
                    continue;
                }

                // Pop the first due timer
                let tr = guard.timers.remove(0);
                let id = tr.id;
                if guard.deleted.remove(&id) {
                    guard.metas.remove(&id);
                    continue;
                }

                // Grab its meta (clone) then release lock before sending
                let Some(meta) = guard.metas.get(&id).cloned() else {
                    continue;
                };
                drop(guard);

                // Only the originating thread's pump receives and handles it.
                if !meta.queued.swap(true, Ordering::AcqRel) {
                    meta.dest.deliver(Fired {
                        id,
                        at: now,
                        queued: meta.queued.clone(),
                    });
                }

                // Reschedule if repeating
                if meta.repeats {
                    let interval = Duration::from_millis(meta.interval_ms.max(1));
                    let next = tr.due + interval;
                    let new_due = if next > now { next } else { now + interval };
                    let mut g = self.inner.lock();
                    // insert keeping sorted order (binary search)
                    let idx = match g.timers.binary_search_by(|r| r.due.cmp(&new_due)) {
                        Ok(i) => i,
                        Err(i) => i,
                    };
                    g.timers.insert(idx, TimerRef { due: new_due, id });
                    guard = g;
                } else {
                    let mut g = self.inner.lock();
                    g.metas.remove(&id);
                    guard = g;
                }
            }
        }
    }

    fn add_timer(&self, id: i32, due: Instant, interval_ms: u64, repeats: bool, dest: TimerThread) {
        let mut guard = self.inner.lock();
        guard.metas.insert(
            id,
            TimerMeta {
                interval_ms,
                repeats,
                dest,
                queued: Arc::new(AtomicBool::new(false)),
            },
        );
        let idx = match guard.timers.binary_search_by(|r| r.due.cmp(&due)) {
            Ok(i) => i,
            Err(i) => i,
        };
        guard.timers.insert(idx, TimerRef { due, id });
        drop(guard);
        if idx == 0 {
            self.alarm.signal();
        }
    }

    fn clear_timer(&self, id: i32) {
        let mut guard = self.inner.lock();
        guard.deleted.insert(id);
        guard.metas.remove(&id);
    }
}

fn to_millis_from_arg(arg: &v8::Local<v8::Value>, scope: &mut v8::PinScope<'_, '_>) -> u64 {
    if let Some(n) = arg.integer_value(scope) {
        if n < 0 {
            0
        } else {
            n as u64
        }
    } else if let Some(n) = arg.number_value(scope) {
        if n.is_finite() && n >= 0.0 {
            n as u64
        } else {
            0
        }
    } else {
        0
    }
}

fn invoke_callback_by_id(id: i32) {
    // Create a V8 scope and call the stored callback for `id` from TASKS.
    let isolate_ptr = DELEGATE_ISOLATE_PTR.with(|c| c.get());
    if isolate_ptr.is_null() {
        return;
    }
    let isolate: &mut v8::Isolate = unsafe { &mut *isolate_ptr };
    v8::scope!(scope, isolate);
    let ctx_global = match scope.get_slot::<v8::Global<v8::Context>>() {
        Some(g) => g.clone(),
        None => return,
    };
    let context = v8::Local::new(scope, &ctx_global);
    let scope = &mut v8::ContextScope::new(scope, context);
    v8::tc_scope!(tc, scope);

    // Clone the persistent handles out of the thread-local storage while
    // holding an immutable borrow, then drop the borrow before invoking
    // the JS callback. This avoids nested RefCell mutable-borrow panics if
    // the callback itself calls clearTimeout/clearInterval.
    let item_opt = TASKS.with(|tasks| {
        let map = tasks.borrow();
        map.get(&id)
            .map(|info| (info.cb.clone(), info.args.clone(), info.repeats))
    });
    let Some((cb_global, args_globals, repeats)) = item_opt else {
        return;
    };

    let func = v8::Local::new(tc, &cb_global);
    let recv: v8::Local<v8::Value> = v8::undefined(tc).into();
    let argc = args_globals.len();
    let mut argv: Vec<v8::Local<v8::Value>> = Vec::with_capacity(argc);
    for a in &args_globals {
        argv.push(v8::Local::new(tc, a));
    }

    let _ = func.call(tc, recv, &argv);
    if tc.has_caught() {
        if let Some(ex) = tc.exception() {
            let s = ex.to_string(tc).and_then(|v| v.to_string(tc));
            if let Some(ss) = s {
                eprintln!(
                    "[NativeScript] timer callback error: {}",
                    ss.to_rust_string_lossy(tc)
                );
            }
        }
        tc.reset();
    }

    // The isolate runs with explicit microtasks policy, so each timer task must
    // end with a checkpoint (browser semantics). Deferred when a blocking-wait
    // pump fires this inside a XAML callout; inline otherwise.
    if !crate::defer_microtask_drain() {
        tc.perform_microtask_checkpoint();
    }

    if !repeats {
        TASKS.with(|tasks| {
            tasks.borrow_mut().remove(&id);
        });
    }
}

/// Whether this thread's runtime has timers scheduled.
pub(crate) fn has_pending() -> bool {
    TASKS.with(|t| !t.borrow().is_empty())
}

pub fn pump() {
    crate::websocket::pump();
    // If the scheduler hasn't been initialized yet, nothing to do.
    if SCHEDULER.get().is_none() {
        return;
    }

    THREAD_QUEUE.with(|cell| {
        if let Some((thread, _)) = &*cell.borrow() {
            thread.wake_queued.store(false, Ordering::Release);
        }
    });

    let started = Instant::now();
    loop {
        let fired = THREAD_QUEUE.with(|cell| cell.borrow().as_ref().and_then(|(_, rx)| rx.try_recv().ok()));
        let Some(fired) = fired else { break };
        fired.queued.store(false, Ordering::Release);
        invoke_callback_by_id(fired.id);
        if fired.at > started {
            break;
        }
    }
}

pub(crate) fn init() {
    let _ = Scheduler::instance();

    // Register pump into ASYNC_PUMP_HOOK so blocking waits will pump timers.
    ASYNC_PUMP_HOOK.with(|hook| {
        if let Ok(mut guard) = hook.try_borrow_mut() {
            *guard = Some(Box::new(|| {
                crate::timers::pump();
            }));
        }
    });
}

pub(crate) fn handle_ns_set_timeout(
    scope: &mut v8::PinScope<'_, '_>,
    args: v8::FunctionCallbackArguments,
    mut retval: v8::ReturnValue,
) {
    handle_set_timer_common(scope, args, false, &mut retval);
}

pub(crate) fn handle_ns_set_interval(
    scope: &mut v8::PinScope<'_, '_>,
    args: v8::FunctionCallbackArguments,
    mut retval: v8::ReturnValue,
) {
    handle_set_timer_common(scope, args, true, &mut retval);
}

fn handle_set_timer_common(
    scope: &mut v8::PinScope<'_, '_>,
    args: v8::FunctionCallbackArguments,
    repeatable: bool,
    retval: &mut v8::ReturnValue,
) {
    if args.length() < 1 {
        retval.set_int32(0);
        return;
    }

    let func = match v8::Local::<v8::Function>::try_from(args.get(0)) {
        Ok(f) => f,
        Err(_) => {
            retval.set_int32(0);
            return;
        }
    };

    let delay = if args.length() >= 2 {
        to_millis_from_arg(&args.get(1), scope)
    } else {
        0
    };

    // Capture additional args
    let mut extra: Vec<v8::Global<v8::Value>> = Vec::new();
    if args.length() >= 3 {
        for i in 2..args.length() {
            // args.get(i) returns Local<Value>
            let v = args.get(i);
            extra.push(v8::Global::new(scope, v));
        }
    }

    let gfunc = v8::Global::new(scope, func);

    // Allocate an id and store callback in thread-local TASKS
    let sched = Scheduler::instance();
    let id = sched.next_id.fetch_add(1, Ordering::Relaxed);

    TASKS.with(|tasks| {
        let mut map = tasks.borrow_mut();
        map.insert(
            id,
            CallbackInfo {
                cb: gfunc,
                args: extra,
                repeats: repeatable,
            },
        );
    });

    let due = Instant::now() + Duration::from_millis(delay);

    let isolate = DELEGATE_ISOLATE_PTR.with(|c| c.get()) as usize;
    let thread = THREAD_QUEUE.with(|cell| {
        let mut queue = cell.borrow_mut();
        if queue.as_ref().is_none_or(|(thread, _)| thread.isolate != isolate) {
            *queue = Some(TimerThread::new(isolate));
        }
        queue.as_ref().unwrap().0.clone()
    });

    sched.add_timer(id, due, delay, repeatable, thread);

    retval.set_int32(id);
}

pub(crate) fn handle_ns_clear_timeout(
    _scope: &mut v8::PinScope<'_, '_>,
    args: v8::FunctionCallbackArguments,
    mut retval: v8::ReturnValue,
) {
    let mut id = -1;
    if args.length() > 0 {
        if let Some(n) = args.get(0).integer_value(_scope) {
            id = n as i32;
        }
    }
    if id > 0 {
        let sched = Scheduler::instance();
        sched.clear_timer(id);
        TASKS.with(|tasks| {
            tasks.borrow_mut().remove(&id);
        });
    }
    retval.set_undefined();
}

pub(crate) fn handle_ns_clear_interval(
    scope: &mut v8::PinScope<'_, '_>,
    args: v8::FunctionCallbackArguments,
    retval: v8::ReturnValue,
) {
    handle_ns_clear_timeout(scope, args, retval);
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::Ordering;
    use std::thread;
    use std::time::Duration;
    use std::time::Instant;

    // Validate scheduler delivers fired IDs to the specified Sender and that
    // separate receivers on different threads only receive their own IDs.
    #[test]
    fn thread_local_delivery_targets_correct_receiver() {
        let sched = Scheduler::instance();

        let (tx1, rx1) = TimerThread::new(0);
        let (tx2, rx2) = TimerThread::new(0);

        let h1 = thread::spawn(move || {
            rx1.recv_timeout(Duration::from_secs(1))
                .expect("thread 1 did not receive id")
                .id
        });
        let h2 = thread::spawn(move || {
            rx2.recv_timeout(Duration::from_secs(1))
                .expect("thread 2 did not receive id")
                .id
        });

        // Allocate two ids from the scheduler's counter
        let id1 = sched.next_id.fetch_add(1, Ordering::Relaxed);
        let id2 = sched.next_id.fetch_add(1, Ordering::Relaxed);

        let due = Instant::now();

        // Schedule timers targeted at each thread's sender
        sched.add_timer(id1, due, 0, false, tx1);
        sched.add_timer(id2, due, 0, false, tx2);

        let got1 = h1.join().expect("thread 1 panicked");
        let got2 = h2.join().expect("thread 2 panicked");

        assert_eq!(got1, id1);
        assert_eq!(got2, id2);
    }

    #[test]
    fn intervals_are_finer_than_the_system_clock() {
        let sched = Scheduler::instance();
        let (thread, rx) = TimerThread::new(0);
        let id = sched.next_id.fetch_add(1, Ordering::Relaxed);
        let started = Instant::now();
        sched.add_timer(id, started, 4, true, thread);
        let mut last = started;
        let mut gaps = Vec::new();
        for _ in 0..50 {
            let fired = rx.recv_timeout(Duration::from_secs(1)).expect("the interval stopped");
            fired.queued.store(false, Ordering::Release);
            gaps.push(last.elapsed());
            last = Instant::now();
        }
        sched.clear_timer(id);
        gaps.sort();
        assert!(gaps[gaps.len() / 2] < Duration::from_millis(8), "{gaps:?}");
    }

    #[test]
    fn a_late_interval_skips_ticks() {
        let sched = Scheduler::instance();
        let (thread, rx) = TimerThread::new(0);
        let id = sched.next_id.fetch_add(1, Ordering::Relaxed);
        sched.add_timer(id, Instant::now(), 2, true, thread);
        thread::sleep(Duration::from_millis(100));
        assert_eq!(rx.try_iter().count(), 1);
        sched.clear_timer(id);
    }

    // Stress test: multiple threads each receive many timers targeted at
    // their own sender. Verifies scalability and that no receiver steals
    // another thread's fired ids under load.
    #[test]
    fn stress_many_threads_many_timers() {
        let sched = Scheduler::instance();

        let num_threads = 8usize;
        let timers_per_thread = 50usize;
        let timeout = Duration::from_secs(10);

        let mut txs: Vec<TimerThread> = Vec::new();
        let mut handles = Vec::new();

        // spawn threads that will receive their expected number of ids
        for _ in 0..num_threads {
            let (tx, rx) = TimerThread::new(0);
            txs.push(tx.clone());
            let h = thread::spawn(move || {
                let mut got = Vec::with_capacity(timers_per_thread);
                for _ in 0..timers_per_thread {
                    let id = rx.recv_timeout(timeout).expect("didn't receive id").id;
                    got.push(id);
                }
                got
            });
            handles.push(h);
        }

        // schedule timers targeted at each thread's sender and remember expected ids
        let mut scheduled: Vec<Vec<i32>> = vec![Vec::new(); num_threads];
        for t in 0..num_threads {
            for _ in 0..timers_per_thread {
                let id = sched.next_id.fetch_add(1, Ordering::Relaxed);
                scheduled[t].push(id);
                sched.add_timer(id, Instant::now(), 0, false, txs[t].clone());
            }
        }

        // join and validate each thread only received its scheduled ids
        for (t, h) in handles.into_iter().enumerate() {
            let got = h.join().expect("thread panicked");
            let mut got_sorted = got.clone();
            got_sorted.sort_unstable();
            let mut exp_sorted = scheduled[t].clone();
            exp_sorted.sort_unstable();
            assert_eq!(got_sorted, exp_sorted);
        }
    }
}
