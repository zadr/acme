//! Compiles the Swift bridge to Foundation Models into a static library.

use std::env;
use std::path::PathBuf;
use std::process::Command;

fn main() {
    println!("cargo:rerun-if-changed=swift/AcmeBridge.swift");
    println!("cargo:rerun-if-changed=swift/AcmeRust/AcmeRust.h");
    println!("cargo:rerun-if-changed=swift/AcmeRust/module.modulemap");
    println!("cargo:rerun-if-env-changed=ACME_SWIFTC");
    if env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("macos") {
        println!("cargo:warning=acme needs macOS 26 or later; building without Foundation Models");
        return;
    }
    let out = PathBuf::from(env::var("OUT_DIR").expect("OUT_DIR"));
    let arch = match env::var("CARGO_CFG_TARGET_ARCH").as_deref() {
        Ok("aarch64") => "arm64",
        Ok("x86_64") => "x86_64",
        Ok(other) => panic!("unsupported architecture {other}"),
        Err(_) => panic!("CARGO_CFG_TARGET_ARCH not set"),
    };
    let lib = out.join("libAcmeBridge.a");
    let status = Command::new("xcrun")
        .args([
            "swiftc",
            "-swift-version",
            "6",
            "-I",
            "swift/AcmeRust",
            "-parse-as-library",
            "-emit-library",
            "-static",
            "-module-name",
            "AcmeBridge",
            "-O",
        ])
        .arg("-target")
        .arg(format!("{arch}-apple-macosx26.0"))
        .arg("-o")
        .arg(&lib)
        .arg("swift/AcmeBridge.swift")
        .status()
        .expect("could not run `xcrun swiftc`; install Xcode or the Command Line Tools");
    assert!(status.success(), "swiftc failed to build swift/AcmeBridge.swift");

    let sdk = Command::new("xcrun")
        .args(["--show-sdk-path"])
        .output()
        .expect("xcrun --show-sdk-path");
    let sdk = String::from_utf8_lossy(&sdk.stdout).trim().to_string();

    println!("cargo:rustc-link-search=native={}", out.display());
    println!("cargo:rustc-link-lib=static=AcmeBridge");
    println!("cargo:rustc-link-search=native={sdk}/usr/lib/swift");
    println!("cargo:rustc-link-search=native=/usr/lib/swift");
    println!("cargo:rustc-link-arg=-Wl,-rpath,/usr/lib/swift");
    println!("cargo:rustc-link-lib=framework=FoundationModels");
    println!("cargo:rustc-link-lib=framework=Foundation");
}
