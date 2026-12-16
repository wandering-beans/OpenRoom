fn main() {
    println!("cargo:rustc-check-cfg=cfg(ai_denoise)");
    let os = std::env::var("CARGO_CFG_TARGET_OS").unwrap();
    let arch = std::env::var("CARGO_CFG_TARGET_ARCH").unwrap();
    if matches!(
        (os.as_str(), arch.as_str()),
        ("macos", "aarch64") | ("windows" | "linux", "x86_64")
    ) {
        println!("cargo:rustc-cfg=ai_denoise");
    }
    println!("cargo:rustc-check-cfg=cfg(desktop_rtengine)");
    if matches!(os.as_str(), "windows" | "macos" | "linux") {
        println!("cargo:rustc-cfg=desktop_rtengine");
    }
    println!("cargo:rerun-if-changed=native/Preview.swift");
    if os == "macos" {
        let arch = match arch.as_str() {
            "aarch64" => "arm64",
            "x86_64" => "x86_64",
            other => panic!("Unsupported macOS architecture: {other}"),
        };
        let output = std::path::PathBuf::from(std::env::var("OUT_DIR").unwrap()).join("openroom-preview");
        let status = std::process::Command::new("xcrun")
            .args(["swiftc", "-O", "native/Preview.swift", "-o"])
            .arg(output)
            .args(["-target", &format!("{arch}-apple-macosx14.0")])
            .arg("-module-cache-path")
            .arg(std::path::PathBuf::from(std::env::var("OUT_DIR").unwrap()).join("swift-cache"))
            .status()
            .expect("Swift compiler is required for macOS previews");
        assert!(status.success(), "native renderer compilation failed");
    }
    tauri_build::build()
}
