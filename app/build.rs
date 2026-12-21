use std::env;
use std::path::PathBuf;
use std::process::Command;

fn main() {
    if env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("macos") {
        build_panels();
        if env::var("CARGO_CFG_TARGET_ARCH").as_deref() == Ok("aarch64") {
            println!("cargo:rerun-if-changed=title-helper");
            let status = Command::new("bash")
                .args(["title-helper/build.sh", "../target/title-helper"])
                .status()
                .expect("build local title helper");
            assert!(status.success(), "compile local title helper");
        }
    }
    tauri_build::build();
}

fn build_panels() {
    println!("cargo:rerun-if-changed=native");
    let out = PathBuf::from(env::var_os("OUT_DIR").expect("cargo output directory"));
    let arch = match env::var("CARGO_CFG_TARGET_ARCH").as_deref() {
        Ok("aarch64") => "arm64",
        Ok("x86_64") => "x86_64",
        _ => panic!("unsupported macOS architecture"),
    };
    let swift = Command::new("xcrun").args(["--find", "swiftc"]).output().expect("find swiftc");
    let compiler = PathBuf::from(String::from_utf8(swift.stdout).expect("swiftc path").trim());
    let toolchain = compiler.parent().and_then(|bin| bin.parent()).expect("Swift toolchain");
    let mut swiftc = Command::new("xcrun");
    swiftc
        .args(["--sdk", "macosx", "swiftc", "-swift-version", "5", "-target"])
        .arg(format!("{arch}-apple-macosx12.5"))
        .args(["-parse-as-library", "-emit-library", "-static", "-module-name", "ZuTalkCaptions"]);
    if env::var("PROFILE").as_deref() == Ok("release") {
        swiftc.arg("-O");
    }
    let status = swiftc
        .args([
            "native/Contract.swift",
            "native/Canvas.swift",
            "native/Panels.swift",
            "native/Bridge.swift",
            "-o",
        ])
        .arg(out.join("libZuTalkCaptions.a"))
        .status()
        .expect("compile native captions");
    assert!(status.success(), "native caption build failed");
    println!("cargo:rustc-link-search=native={}", out.display());
    println!("cargo:rustc-link-search=native={}/lib/swift/macosx", toolchain.display());
    println!("cargo:rerun-if-env-changed=SDKROOT");
    let sdk = env::var("SDKROOT").unwrap_or_else(|_| {
        let path = Command::new("xcrun")
            .args(["--sdk", "macosx", "--show-sdk-path"])
            .output()
            .expect("macOS SDK");
        String::from_utf8(path.stdout).expect("SDK path").trim().to_owned()
    });
    println!("cargo:rustc-link-search=native={sdk}/usr/lib/swift");
    println!("cargo:rustc-link-lib=static=ZuTalkCaptions");
    println!("cargo:rustc-link-lib=dylib=swiftCore");
    println!("cargo:rustc-link-lib=framework=Carbon");
    println!("cargo:rustc-link-arg=-Wl,-rpath,/usr/lib/swift");
}
