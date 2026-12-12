//! Last-chance native crash reporter for the napi engine. Same technique used to root-cause
//! the standalone QuickJS host (see `packages/demo/src/crash.rs`). Windows calls the top-level
//! unhandled-exception filter on the *faulting* thread with its stack still intact, so
//! `backtrace::Backtrace::new()` from inside the filter captures the frames that led to the
//! fault. Symbolizes well only against a `debug = true` build (`npm run build:debug`); release
//! builds strip symbols.
//!
//! The filter it replaces (a host's own crash reporter, say) still sees each crash, first.

use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use windows::Win32::System::Diagnostics::Debug::EXCEPTION_POINTERS;

type TopLevelFilter = Option<unsafe extern "system" fn(*const EXCEPTION_POINTERS) -> i32>;
#[link(name = "kernel32")]
extern "system" {
    fn SetUnhandledExceptionFilter(f: TopLevelFilter) -> TopLevelFilter;
}

static IN_HANDLER: AtomicBool = AtomicBool::new(false);
static INSTALLED: AtomicBool = AtomicBool::new(false);
/// The filter `install` replaced, as an address; 0 for none.
static PREVIOUS: AtomicUsize = AtomicUsize::new(0);

const EXCEPTION_EXECUTE_HANDLER: i32 = 1;
const EXCEPTION_CONTINUE_EXECUTION: i32 = -1;

/// The previous filter's verdict stands: it runs before the report, which allocates and walks the
/// stack in a faulted process and could itself fault or hang. An exception it resumes is no crash,
/// so it is not reported. With no previous filter, EXCEPTION_EXECUTE_HANDLER: the process ends
/// without the system's error reporting.
///
/// A fault inside the previous filter or the report re-enters this filter, which then ends the
/// process without calling the previous filter again: a previous filter that faults would
/// otherwise recurse until the stack overflows.
unsafe extern "system" fn handler(info: *const EXCEPTION_POINTERS) -> i32 {
    if IN_HANDLER.swap(true, Ordering::SeqCst) {
        return EXCEPTION_EXECUTE_HANDLER;
    }
    let verdict = match PREVIOUS.load(Ordering::SeqCst) {
        0 => EXCEPTION_EXECUTE_HANDLER,
        previous => {
            let previous: unsafe extern "system" fn(*const EXCEPTION_POINTERS) -> i32 =
                std::mem::transmute(previous);
            previous(info)
        }
    };
    if verdict == EXCEPTION_CONTINUE_EXECUTION {
        IN_HANDLER.store(false, Ordering::SeqCst);
        return verdict;
    }
    let (code, addr, access, data_addr) = if !info.is_null() {
        let rec = (*info).ExceptionRecord;
        if !rec.is_null() {
            let (acc, da) = if (*rec).NumberParameters >= 2 {
                ((*rec).ExceptionInformation[0], (*rec).ExceptionInformation[1])
            } else {
                (usize::MAX, 0)
            };
            ((*rec).ExceptionCode.0 as u32, (*rec).ExceptionAddress as usize, acc, da)
        } else {
            (0, 0, usize::MAX, 0)
        }
    } else {
        (0, 0, usize::MAX, 0)
    };
    let kind = match access {
        0 => "READ",
        1 => "WRITE",
        8 => "DEP/EXEC",
        _ => "?",
    };
    eprintln!(
        "\n=== NATIVE CRASH: code=0x{code:08X} instr=0x{addr:X} {kind} of data_addr=0x{data_addr:X} ==="
    );
    eprintln!("faulting module: {}", module_containing(addr));
    let bt = backtrace::Backtrace::new();
    eprintln!("{bt:?}");
    use std::io::Write;
    std::io::stderr().flush().ok();
    verdict
}

/// Resolve the loaded module (DLL/EXE) containing `addr`, by file path: `backtrace`'s symbol
/// names fall back to "nearest export in some module" when the faulting DLL ships no PDB, which
/// reads as nonsense; the module path alone is unambiguous.
fn module_containing(addr: usize) -> String {
    use windows::core::PCWSTR;
    use windows::Win32::Foundation::HMODULE;
    use windows::Win32::System::LibraryLoader::{
        GetModuleFileNameW, GetModuleHandleExW, GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS,
    };
    unsafe {
        let mut h = HMODULE::default();
        let ok = GetModuleHandleExW(
            GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS,
            PCWSTR(addr as *const u16),
            &mut h,
        );
        if ok.is_err() || h.is_invalid() {
            return "<unknown module>".to_string();
        }
        let mut buf = [0u16; 512];
        let len = GetModuleFileNameW(Some(h), &mut buf);
        if len == 0 {
            return "<GetModuleFileNameW failed>".to_string();
        }
        String::from_utf16_lossy(&buf[..len as usize])
    }
}

/// Install the top-level filter, chained to the one it replaces. Idempotent; safe to call from
/// every `init()`.
pub fn install() {
    if INSTALLED.swap(true, Ordering::SeqCst) {
        return;
    }
    unsafe {
        if let Some(previous) = SetUnhandledExceptionFilter(Some(handler)) {
            PREVIOUS.store(previous as usize, Ordering::SeqCst);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicI32;

    static PREVIOUS_VERDICT: AtomicI32 = AtomicI32::new(0);
    static PREVIOUS_CALLS: AtomicUsize = AtomicUsize::new(0);

    unsafe extern "system" fn previous(_: *const EXCEPTION_POINTERS) -> i32 {
        PREVIOUS_CALLS.fetch_add(1, Ordering::SeqCst);
        PREVIOUS_VERDICT.load(Ordering::SeqCst)
    }

    #[test]
    fn the_replaced_filter_runs_first_and_its_verdict_stands() {
        const EXCEPTION_CONTINUE_SEARCH: i32 = 0;
        unsafe {
            let original = SetUnhandledExceptionFilter(Some(previous));
            install();

            PREVIOUS_VERDICT.store(EXCEPTION_CONTINUE_EXECUTION, Ordering::SeqCst);
            assert_eq!(handler(std::ptr::null()), EXCEPTION_CONTINUE_EXECUTION);
            assert!(!IN_HANDLER.load(Ordering::SeqCst), "a resumed exception is not reported");

            PREVIOUS_VERDICT.store(EXCEPTION_CONTINUE_SEARCH, Ordering::SeqCst);
            assert_eq!(handler(std::ptr::null()), EXCEPTION_CONTINUE_SEARCH);
            assert!(IN_HANDLER.load(Ordering::SeqCst));
            assert_eq!(PREVIOUS_CALLS.load(Ordering::SeqCst), 2);

            // A fault while handling one: ends the process, the previous filter isn't re-run.
            assert_eq!(handler(std::ptr::null()), EXCEPTION_EXECUTE_HANDLER);
            assert_eq!(PREVIOUS_CALLS.load(Ordering::SeqCst), 2);

            SetUnhandledExceptionFilter(original);
        }
    }
}
