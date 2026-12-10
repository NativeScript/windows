//! Compiles napi-android's V8 Node-API shim (`packages/windows-v8/vendor/shim/v8-api.cpp`, shared
//! with the `windows-v8` engine package) and `csrc/env_ext.cpp` against the `v8` crate's V8 15.8
//! headers, with the same settings `packages/windows-v8/build.rs` validated.
//!
//! Linked whole-archive: the shim's `napi_*` functions are `__declspec(dllexport)`, and the
//! native-addon loader needs every one of them in `nativescript.dll`'s export table even though
//! Rust never names most of them.
use std::path::{Path, PathBuf};

/// The `v8` crate's C++ headers, from its registry source (`DEP_V8_*` isn't exported). The version
/// comes from the Cargo.lock that resolved it, so the headers always match the linked static lib.
fn find_v8_include() -> PathBuf {
    let (lock, version) = locked_v8_version();
    println!("cargo:rerun-if-changed={}", lock.display());
    let cargo_home = std::env::var("CARGO_HOME").map(PathBuf::from).unwrap_or_else(|_| {
        let home = std::env::var("USERPROFILE").or_else(|_| std::env::var("HOME")).unwrap();
        Path::new(&home).join(".cargo")
    });
    let src = cargo_home.join("registry").join("src");
    std::fs::read_dir(&src)
        .into_iter()
        .flatten()
        .flatten()
        .map(|index| index.path().join(format!("v8-{version}")).join("v8").join("include"))
        .find(|include| include.join("v8.h").exists())
        .unwrap_or_else(|| panic!("v8-{version}/v8/include not found under {src:?}"))
}

/// The `v8` version in the nearest Cargo.lock above this crate, and that lock's path.
fn locked_v8_version() -> (PathBuf, String) {
    let manifest = PathBuf::from(std::env::var("CARGO_MANIFEST_DIR").unwrap());
    let lock = manifest
        .ancestors()
        .map(|dir| dir.join("Cargo.lock"))
        .find(|lock| lock.exists())
        .expect("no Cargo.lock above the crate");
    let text = std::fs::read_to_string(&lock).unwrap();
    let mut lines = text.lines();
    while let Some(line) = lines.next() {
        if line == r#"name = "v8""# {
            let version = lines.next().and_then(|l| l.strip_prefix(r#"version = ""#)?.strip_suffix('"'));
            if let Some(version) = version {
                return (lock, version.to_owned());
            }
        }
    }
    panic!("no v8 package in {lock:?}");
}

fn main() {
    let manifest = PathBuf::from(std::env::var("CARGO_MANIFEST_DIR").unwrap());
    let vendor = manifest.join("..").join("packages").join("windows-v8").join("vendor");

    let mut b = cc::Build::new();
    b.cpp(true)
        .include(find_v8_include())
        .include(vendor.join("shim"))
        .include(vendor.join("napi"))
        .include(vendor.join("compat"))
        .file(vendor.join("shim/v8-api.cpp"))
        .file(manifest.join("csrc/env_ext.cpp"))
        .define("NAPI_VERSION", "8")
        // V8 15.8 (>13): the shim's modern code paths (SetAccessorProperty etc.).
        .define("__V8_13__", None)
        .std("c++20")
        .warnings(false)
        .link_lib_modifier("+whole-archive");
    if b.get_compiler().is_like_msvc() {
        b.flag("/EHsc")
            .flag("/Zc:__cplusplus")
            .define("NOMINMAX", None)
            .define("WIN32_LEAN_AND_MEAN", None)
            .define("_SILENCE_CXX17_CODECVT_HEADER_DEPRECATION_WARNING", None)
            .define("_CRT_SECURE_NO_WARNINGS", None);
    }
    b.compile("napi_v8_shim");

    println!("cargo:rerun-if-changed=csrc/env_ext.cpp");
    println!("cargo:rerun-if-changed=../packages/windows-v8/vendor/shim/v8-api.cpp");
    println!("cargo:rerun-if-changed=../packages/windows-v8/vendor/shim/v8-api.h");
}
