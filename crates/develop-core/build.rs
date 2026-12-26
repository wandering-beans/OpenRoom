use std::{env, path::PathBuf, process::Command};

// Use the Windows SDK compiler when available. Cross builds without it retain runtime compilation.
fn precompile_direct3d(build: &mut cc::Build) {
    println!("cargo:rerun-if-env-changed=FXC");
    println!("cargo:rerun-if-changed=native/color.hlsl");
    println!("cargo:rerun-if-changed=native/preview.hlsl");
    println!("cargo:rerun-if-changed=native/thumbnail.hlsl");
    let compiler = env::var_os("FXC").map(PathBuf::from).or_else(|| {
        let bin = PathBuf::from(env::var_os("ProgramFiles(x86)")?).join("Windows Kits/10/bin");
        let mut versions: Vec<_> = bin.read_dir().ok()?.flatten().map(|entry| entry.path()).collect();
        versions.sort();
        versions.into_iter().rev().map(|dir| dir.join("x64/fxc.exe")).find(|file| file.is_file())
    });
    let Some(compiler) = compiler else { return };
    let out = PathBuf::from(env::var_os("OUT_DIR").unwrap());
    let source = out.join("direct3d-preview.hlsl");
    std::fs::write(&source, concat!(include_str!("native/mask_weight.h"), "\n",
        include_str!("native/camera.h"), "\n",
        include_str!("native/color.hlsl"), "\n", include_str!("native/preview.hlsl"))).unwrap();
    for (entry, input) in [("correct_color", source.as_path()), ("pack_preview", source.as_path()),
                           ("thumbnail", std::path::Path::new("native/thumbnail.hlsl"))] {
        let status = Command::new(&compiler).args(["/nologo", "/Gis", "/O3", "/T", "cs_5_0", "/E", entry,
                "/Vn", entry, "/Fh"]).arg(out.join(format!("{entry}.h"))).arg(input)
            .status().expect("Run Windows SDK HLSL compiler");
        assert!(status.success(), "Could not compile {entry}");
    }
    build.include(out).define("OPENROOM_PRECOMPILED_D3D", None);
}

fn main() {
    println!("cargo:rerun-if-changed=native/mask_weight.h");
    println!("cargo:rerun-if-changed=native/camera.h");
    println!("cargo:rerun-if-changed=../../native/camera/lensfun/sha256.txt");
    println!("cargo:rerun-if-changed=../../native/camera/lensfun/version_1.tar.bz2");
    println!("cargo:rerun-if-changed=../../scripts/lensfun_data.py");
    println!("cargo:rerun-if-env-changed=OPENROOM_PYTHON");
    let python = env::var_os("OPENROOM_PYTHON")
        .unwrap_or_else(|| if cfg!(windows) { "python" } else { "python3" }.into());
    let lenses = PathBuf::from(env::var_os("OUT_DIR").unwrap()).join("lenses.z");
    assert!(Command::new(python).arg("../../scripts/lensfun_data.py").arg(lenses)
        .status().expect("Python 3 is required to read the pinned Lensfun database").success(),
        "Could not build lens calibration tables");
    let digest = include_str!("../../native/camera/lensfun/sha256.txt").trim();
    println!("cargo:rustc-env=OPENROOM_LENS_DB_VERSION={}", &digest[..12]);
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("linux")
        && std::env::var_os("CARGO_FEATURE_VULKAN").is_some()
    {
        println!("cargo:rerun-if-changed=native/vulkan.cpp");
        for shader in ["color.hlsl", "preview.hlsl", "mask_weight.h", "camera.h"] {
            println!("cargo:rerun-if-changed=native/{shader}");
        }
        let output =
            std::path::PathBuf::from(std::env::var_os("OUT_DIR").unwrap()).join("color.spv");
        let status = std::process::Command::new("glslangValidator")
            .args(["-D", "-DOPENROOM_VULKAN=1", "-V", "--target-env", "vulkan1.0"])
            .args(["-S", "comp", "-e", "correct_color", "-o"])
            .arg(&output)
            .arg("native/color.hlsl")
            .status()
            .expect("Install glslang-tools to build the Vulkan color shader");
        assert!(status.success(), "Vulkan color shader compilation failed");
        cc::Build::new()
            .cpp(true)
            .file("native/vulkan.cpp")
            .std("c++17")
            .compile("openroom_vulkan");
        println!("cargo:rustc-link-lib=dl");
    }
    println!("cargo:rerun-if-changed=native/metal.mm");
    println!("cargo:rerun-if-changed=native/direct3d.cpp");
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows")
        && std::env::var_os("CARGO_FEATURE_DIRECT3D").is_some()
    {
        let mut build = cc::Build::new();
        precompile_direct3d(&mut build);
        build
            .cpp(true)
            .file("native/direct3d.cpp")
            .std("c++17")
            .compile("openroom_direct3d");
        for library in ["d3d11", "dxgi", "d3dcompiler"] {
            println!("cargo:rustc-link-lib={library}");
        }
    }
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("macos")
        || std::env::var_os("CARGO_FEATURE_METAL").is_none()
    {
        return;
    }
    cc::Build::new()
        .cpp(true)
        .file("native/metal.mm")
        .flag("-fobjc-arc")
        .flag("-std=c++17")
        .compile("openroom_metal");
    println!("cargo:rustc-link-lib=framework=Metal");
    println!("cargo:rustc-link-lib=framework=Foundation");
}
