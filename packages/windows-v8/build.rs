//! Compiles the napi-android V8 shim (`v8-api.cpp`) + our Windows bring-up (`csrc/win_jsr.cpp`) +
//! `SimpleAllocator.cpp` against the `v8` crate's V8 15.8 headers. Our v8 crate uses the DEFAULT
//! config (no pointer compression, no sandbox), so there are NO ABI-matching defines — the shim
//! just compiles against v8.h. The rusty_v8 static archive (pulled in via the `runtime` dep) carries
//! the `v8::` symbols the shim calls, so the final link resolves them.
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
    let vendor = manifest.join("vendor");
    let v8_include = find_v8_include();

    let mut b = cc::Build::new();
    b.cpp(true)
        .include(&v8_include) // V8 15.8 C++ headers
        .include(vendor.join("shim")) // v8-api.h, v8-api-internals.h, SimpleAllocator.h
        .include(vendor.join("napi")) // napi headers
        .include(vendor.join("compat")) // <android/log.h> stub
        .file(vendor.join("shim/v8-api.cpp"))
        .file(vendor.join("shim/SimpleAllocator.cpp"))
        .file(manifest.join("csrc/win_jsr.cpp"))
        .define("NAPI_VERSION", "8")
        // [windows port] our V8 is 15.8 (>13): take the shim's modern code paths
        // (SetAccessorProperty instead of the removed Object::SetAccessor, etc.)
        .define("__V8_13__", None)
        .std("c++20") // V8 15.8 headers require C++20
        .warnings(false);
    if b.get_compiler().is_like_msvc() {
        b.flag("/EHsc")
            // MSVC reports __cplusplus=199711 even under /std:c++20 without this; v8config.h checks it.
            .flag("/Zc:__cplusplus")
            .define("NOMINMAX", None) // v8 uses std::min/max; avoid <windows.h> min/max macros
            .define("WIN32_LEAN_AND_MEAN", None)
            .define("_SILENCE_CXX17_CODECVT_HEADER_DEPRECATION_WARNING", None)
            .define("_CRT_SECURE_NO_WARNINGS", None);
    }
    b.compile("v8_napi_shim");

    println!("cargo:rerun-if-changed=csrc/win_jsr.cpp");
    println!("cargo:rerun-if-changed=vendor/shim/v8-api.cpp");
}
