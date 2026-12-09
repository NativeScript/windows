//! `ns:runtime` config keys (`setConfig` / `getConfig`): process-wide values every isolate reads
//! live. `debug` turns on the category-scoped trace lines (`trace_enabled`); Windows has no
//! released-object state, so `releasedObjectPolicy` is stored and reported only.

use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::OnceLock;

pub const DEBUG_CATEGORIES: [&str; 3] = ["esm", "fetch", "registry"];

static THROW_ON_RELEASED: AtomicBool = AtomicBool::new(false);
static DEBUG_MASK: AtomicU32 = AtomicU32::new(0);
static DEBUG_INIT: OnceLock<()> = OnceLock::new();

fn all_categories() -> String {
    DEBUG_CATEGORIES.join(", ")
}

/// Category bits for a comma-separated list, and whether it named an unknown category.
fn parse_categories(list: &str) -> (u32, bool) {
    let mut mask = 0;
    let mut unknown = false;
    for name in list.split(',').map(str::trim).filter(|n| !n.is_empty()) {
        match DEBUG_CATEGORIES.iter().position(|c| c.eq_ignore_ascii_case(name)) {
            Some(i) => mask |= 1 << i,
            None => unknown = true,
        }
    }
    (mask, unknown)
}

fn debug_mask() -> u32 {
    DEBUG_INIT.get_or_init(|| {
        if let Ok(env) = std::env::var("NS_DEBUG") {
            DEBUG_MASK.store(parse_categories(&env).0, Ordering::Relaxed);
        }
    });
    DEBUG_MASK.load(Ordering::Relaxed)
}

/// Whether trace lines for `category` (`esm`, `fetch`, `registry`) are on.
pub fn trace_enabled(category: &str) -> bool {
    let mask = debug_mask();
    mask != 0 && DEBUG_CATEGORIES.iter().position(|c| *c == category).is_some_and(|i| mask & (1 << i) != 0)
}

pub fn trace(category: &str, message: &str) {
    if trace_enabled(category) {
        crate::debug_output(&format!("[NativeScript] [{category}] {message}\n"));
    }
}

/// `setConfig(key, value)`; `value` is `None` when the JS value is not a string. `Err` is the
/// TypeError message.
pub fn set(key: &str, value: Option<&str>, from_worker: bool) -> Result<(), String> {
    let known = matches!(key, "releasedObjectPolicy" | "debug");
    if !known {
        return Err(format!("Unknown runtime config key: '{key}'"));
    }
    if from_worker {
        return Err(format!("'{key}' is process-wide and can only be set from the main isolate"));
    }
    match key {
        "releasedObjectPolicy" => match value {
            Some("report") => THROW_ON_RELEASED.store(false, Ordering::Relaxed),
            Some("throw") => THROW_ON_RELEASED.store(true, Ordering::Relaxed),
            _ => return Err(format!("'{key}' must be 'report' or 'throw'")),
        },
        _ => {
            let Some(list) = value else {
                return Err(format!(
                    "'{key}' must be a comma-separated category string ({}), or '' to disable tracing",
                    all_categories()
                ));
            };
            debug_mask();
            let (mask, unknown) = parse_categories(list);
            DEBUG_MASK.store(mask, Ordering::Relaxed);
            if unknown {
                crate::debug_output(&format!(
                    "[NativeScript] ns:runtime setConfig('debug', '{list}'): ignoring unknown categories; valid categories are {}\n",
                    all_categories()
                ));
            }
        }
    }
    Ok(())
}

/// `getConfig(key)`: `None` for an unknown key.
pub fn get(key: &str) -> Option<String> {
    match key {
        "releasedObjectPolicy" => {
            Some(if THROW_ON_RELEASED.load(Ordering::Relaxed) { "throw" } else { "report" }.to_string())
        }
        "debug" => {
            let mask = debug_mask();
            let enabled: Vec<&str> = DEBUG_CATEGORIES
                .iter()
                .enumerate()
                .filter(|(i, _)| mask & (1 << i) != 0)
                .map(|(_, c)| *c)
                .collect();
            Some(enabled.join(","))
        }
        _ => None,
    }
}
