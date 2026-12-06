//! Whether this process may generate machine code, and so whether V8 must run `--jitless`.
//!
//! Xbox UWP apps (and any process under Arbitrary Code Guard, `ProcessDynamicCodePolicy`) cannot
//! make memory executable. V8 with JIT enabled aborts at isolate setup there: on x64 it registers
//! unwind info for its code range with `VirtualProtect(.., PAGE_EXECUTE_READ)`, which fails. With
//! `--jitless` V8 runs everything in the Ignition interpreter and the regexp interpreter, uses
//! only the embedded builtins in its own image, and allocates no executable memory (WebAssembly
//! is unavailable).
//!
//! Decision order:
//! 1. `NSWIN_JITLESS=1` / `NSWIN_JITLESS=0` forces it on or off (desktop testing).
//! 2. The `jitless` cargo feature forces it on (Xbox builds).
//! 3. Otherwise, probe: allocate a read-write page and try to make it executable, which is the
//!    exact operation V8 needs. A refusal means jitless.

use std::sync::OnceLock;

static DYNAMIC_CODE_ALLOWED: OnceLock<bool> = OnceLock::new();

/// True when the process may turn memory executable (cached after the first probe).
pub fn dynamic_code_allowed() -> bool {
    *DYNAMIC_CODE_ALLOWED.get_or_init(probe_dynamic_code)
}

/// True when V8 must be initialized with `--jitless`.
pub fn jitless_required() -> bool {
    match std::env::var("NSWIN_JITLESS").as_deref() {
        Ok("1") | Ok("true") => return true,
        Ok("0") | Ok("false") => return false,
        _ => {}
    }
    cfg!(feature = "jitless") || !dynamic_code_allowed()
}

/// V8 flags the runtime adds for the current process, applied before `V8::initialize`.
pub fn v8_flags() -> Option<&'static str> {
    jitless_required().then_some("--jitless")
}

fn probe_dynamic_code() -> bool {
    use windows::Win32::System::Memory::{
        VirtualAlloc, VirtualFree, VirtualProtect, MEM_COMMIT, MEM_RELEASE, MEM_RESERVE,
        PAGE_EXECUTE_READ, PAGE_PROTECTION_FLAGS, PAGE_READWRITE,
    };
    unsafe {
        let page = VirtualAlloc(None, 4096, MEM_COMMIT | MEM_RESERVE, PAGE_READWRITE);
        if page.is_null() {
            // Can't tell; assume a normal desktop process.
            return true;
        }
        let mut old = PAGE_PROTECTION_FLAGS(0);
        let allowed = VirtualProtect(page, 4096, PAGE_EXECUTE_READ, &mut old).is_ok();
        let _ = VirtualFree(page, 0, MEM_RELEASE);
        allowed
    }
}
