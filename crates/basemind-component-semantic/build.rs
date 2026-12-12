fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    link_macos_compiler_rt();
}

/// The prebuilt ONNX Runtime that `ort-sys` links statically uses Objective-C `@available` checks in
/// its `CoreML` provider, which lower to `___isPlatformVersionAtLeast` from clang's compiler-rt.
/// rustc links with `-nodefaultlibs`, so that archive is never pulled in and the release link fails.
/// Link it explicitly; a static archive only contributes the members that resolve undefined symbols,
/// so this is a no-op for builds without ONNX Runtime. A link argument reaches only the targets of
/// the package that emits it, which is why the engine crate, the `basemind` crate and this component
/// each carry the same script.
fn link_macos_compiler_rt() {
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("macos") {
        return;
    }
    let Ok(output) = std::process::Command::new("cc").arg("--print-resource-dir").output() else {
        return;
    };
    if !output.status.success() {
        return;
    }
    let resource_dir = String::from_utf8_lossy(&output.stdout).trim().to_owned();
    let archive = std::path::Path::new(&resource_dir).join("lib/darwin/libclang_rt.osx.a");
    if archive.is_file() {
        println!("cargo:rustc-link-arg={}", archive.display());
    }
}
