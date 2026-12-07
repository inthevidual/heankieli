fn main() {
    // whisper.cpp's Metal code uses `@available`, which needs
    // ___isPlatformVersionAtLeast from clang's runtime library. Rust links with
    // `cc` but does not add that library itself, so link it explicitly.
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("macos") {
        if let Ok(out) = std::process::Command::new("xcrun").args(["clang", "--print-resource-dir"]).output() {
            let dir = String::from_utf8_lossy(&out.stdout).trim().to_string();
            let lib = std::path::Path::new(&dir).join("lib/darwin/libclang_rt.osx.a");
            if lib.is_file() {
                println!("cargo:rustc-link-arg={}", lib.display());
            } else {
                println!("cargo:warning=libclang_rt.osx.a not found in {dir}");
            }
        }
    }
    tauri_build::build()
}
