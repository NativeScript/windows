//! The host re-exports the runtime's Node-API as forwarders to nativescript.dll.
//!
//! Native addons (`system_lib://*.node`, e.g. canvasnative.node) are built with napi-rs, whose
//! napi-sys looks `napi_*` up in the host executable (GetProcAddress on the exe), not in the DLL
//! that implements them. Each export forwards to `nativescript.<name>`: the loader resolves it to
//! whichever engine's nativescript.dll the package ships, so the exe stays engine-agnostic.
//!
//! link.exe writes a forwarder for a .def entry `name = nativescript.name` only if `name` resolves
//! through an import library (otherwise it's an unresolved external), so this also generates an
//! import library for the same names with lib.exe. Nothing in the exe imports them.
//!
//! napi-exports.txt is the union of the engines' `napi_*` / `node_api_*` exports (classic V8 plus
//! the two extra QuickJS ones). A forwarder to a name an engine lacks only fails if an addon looks
//! it up.
use std::fmt::Write;
use std::path::PathBuf;

const NAPI_EXPORTS: &str = include_str!("napi-exports.txt");

fn main() {
    println!("cargo:rerun-if-changed=napi-exports.txt");
    println!("cargo:rerun-if-changed=build.rs");
    if std::env::var("CARGO_CFG_TARGET_ENV").as_deref() != Ok("msvc") {
        return;
    }
    let out = PathBuf::from(std::env::var("OUT_DIR").unwrap());
    let target = std::env::var("TARGET").unwrap();
    let names: Vec<&str> = NAPI_EXPORTS.lines().map(str::trim).filter(|l| !l.is_empty()).collect();

    // The import library: nativescript.dll exporting the names.
    let mut imports = String::from("LIBRARY nativescript.dll\nEXPORTS\n");
    // The exe's exports: forwarders to it.
    let mut forwarders = String::from("EXPORTS\n");
    for name in &names {
        let _ = writeln!(imports, "    {name}");
        let _ = writeln!(forwarders, "    {name} = nativescript.{name}");
    }
    let imports_def = out.join("napi-imports.def");
    let forwarders_def = out.join("napi-forwarders.def");
    let import_lib = out.join("napi-imports.lib");
    std::fs::write(&imports_def, imports).expect("write napi-imports.def");
    std::fs::write(&forwarders_def, forwarders).expect("write napi-forwarders.def");

    let machine = match std::env::var("CARGO_CFG_TARGET_ARCH").as_deref() {
        Ok("aarch64") => "ARM64",
        Ok("x86") => "X86",
        _ => "X64",
    };
    let Some(mut lib) = cc::windows_registry::find(&target, "lib.exe") else {
        // `cargo check` from macOS/Linux: there's no linker run to feed anyway.
        if !cfg!(windows) {
            println!("cargo:warning=lib.exe not found: the napi forwarders are left out (not a Windows host)");
            return;
        }
        panic!("lib.exe not found (needs the Visual Studio C++ tools)");
    };
    let status = lib
        .arg("/NOLOGO")
        .arg(format!("/DEF:{}", imports_def.display()))
        .arg(format!("/MACHINE:{machine}"))
        .arg(format!("/OUT:{}", import_lib.display()))
        .status()
        .expect("run lib.exe");
    assert!(status.success(), "lib.exe failed: {status}");

    println!("cargo:rustc-link-arg-bin=NativeScriptXbox=/DEF:{}", forwarders_def.display());
    println!("cargo:rustc-link-arg-bin=NativeScriptXbox={}", import_lib.display());
}
