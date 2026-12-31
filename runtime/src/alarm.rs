use std::time::Duration;

use windows::core::PCWSTR;
use windows::Win32::Foundation::HANDLE;
use windows::Win32::System::Threading::{
    CreateEventW, CreateWaitableTimerExW, SetEvent, SetWaitableTimer, WaitForMultipleObjects,
    WaitForSingleObject, CREATE_WAITABLE_TIMER_HIGH_RESOLUTION, INFINITE, TIMER_ALL_ACCESS,
};

pub(crate) struct Alarm {
    event: isize,
    timer: Option<isize>,
}

impl Alarm {
    pub(crate) fn new() -> Self {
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

    pub(crate) fn signal(&self) {
        let _ = unsafe { SetEvent(HANDLE(self.event as *mut _)) };
    }

    pub(crate) fn wait(&self, duration: Option<Duration>) {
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
