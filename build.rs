// Couchbase Lite C API bindings generator
//
// Copyright (c) 2020 Couchbase, Inc All rights reserved.
//
// Licensed under the Apache License, Version 2.0 (the "License");
// you may not use this file except in compliance with the License.
// You may obtain a copy of the License at
//
// http://www.apache.org/licenses/LICENSE-2.0
//
// Unless required by applicable law or agreed to in writing, software
// distributed under the License is distributed on an "AS IS" BASIS,
// WITHOUT WARRANTIES OR CONDITIONS OF ANY KIND, either express or implied.
// See the License for the specific language governing permissions and
// limitations under the License.
//

// This script runs during a Cargo build and generates the raw/unsafe Rust bindings, "bindings.rs",
// in an internal build directory, where they are included by `src/c_api.rs`.
//
// References:
// - https://rust-lang.github.io/rust-bindgen/tutorial-3.html
// - https://doc.rust-lang.org/cargo/reference/build-scripts.html

extern crate bindgen;
extern crate fs_extra;

use std::env;
use std::error::Error;
use std::fs;
use std::io::{BufRead, BufReader};
use std::path::PathBuf;
use std::process::Command;
use fs_extra::dir;

#[cfg(not(feature = "enterprise"))]
static CBL_INCLUDE_DIR: &str = "libcblite_community/include";
#[cfg(feature = "enterprise")]
static CBL_INCLUDE_DIR: &str = "libcblite_enterprise/include";

#[cfg(not(feature = "enterprise"))]
static CBL_LIB_DIR: &str = "libcblite_community/lib";
#[cfg(feature = "enterprise")]
static CBL_LIB_DIR: &str = "libcblite_enterprise/lib";

/// Parses the CBL major version from CBL_Edition.h (e.g. "3" from `#define CBLITE_VERSION "3.2.4"`).
fn cbl_major_version() -> String {
    let header_path = PathBuf::from(CBL_INCLUDE_DIR).join("cbl/CBL_Edition.h");
    let file = fs::File::open(&header_path)
        .unwrap_or_else(|e| panic!("Cannot open {}: {}", header_path.display(), e));

    for line in BufReader::new(file).lines() {
        let line = line.expect("Failed to read line from CBL_Edition.h");
        if let Some(version_str) = line
            .strip_prefix("#define CBLITE_VERSION \"")
            .and_then(|s| s.strip_suffix('"'))
        {
            return version_str
                .split('.')
                .next()
                .expect("CBLITE_VERSION has no major component")
                .to_string();
        }
    }
    panic!(
        "Could not find #define CBLITE_VERSION in {}",
        header_path.display()
    );
}

fn main() -> Result<(), Box<dyn Error>> {
    generate_bindings()?;
    configure_rustc()?;

    // Bypass copying libraries when the build script is called in a cargo check context.
    if env::var("ONLY_CARGO_CHECK").unwrap_or_default() != *"true" {
        copy_lib().unwrap_or_else(|_| {
            panic!(
                "can't copy cblite libs, is '{}' a supported target?",
                env::var("TARGET").unwrap_or_default()
            )
        });
    }

    Ok(())
}

fn bindgen_for_mac(builder: bindgen::Builder) -> Result<bindgen::Builder, Box<dyn Error>> {
    let target = env::var("TARGET")?;
    if !target.contains("apple") {
        return Ok(builder);
    }

    let sdk = if target.contains("ios") {
        if target.contains("x86") || target.contains("sim") {
            "iphonesimulator"
        } else {
            "iphoneos"
        }
    } else {
        "macosx"
    };

    let sdk = String::from_utf8(
        Command::new("xcrun")
            .args(["--sdk", sdk, "--show-sdk-path"])
            .output()
            .expect("failed to execute process")
            .stdout,
    )?;

    Ok(builder.clang_arg(format!("-isysroot{}", sdk.trim())))
}

#[allow(dead_code)]
enum OperatingSystem {
    MacOs,
    Windows,
    Android,
    IOs,
}

fn is_target(target: OperatingSystem) -> Result<bool, Box<dyn Error>> {
    let target_os = env::var("CARGO_CFG_TARGET_OS")?;
    Ok(match target {
        OperatingSystem::Android => target_os.contains("android"),
        OperatingSystem::Windows => target_os.contains("windows"),
        OperatingSystem::IOs => target_os.contains("apple-ios"),
        OperatingSystem::MacOs => target_os.contains("apple-darwin"),
    })
}

fn is_host(host: OperatingSystem) -> Result<bool, Box<dyn Error>> {
    let host_os = env::var("HOST")?;
    Ok(match host {
        OperatingSystem::MacOs => host_os.contains("apple-darwin"),
        OperatingSystem::Windows => host_os.contains("windows"),
        OperatingSystem::Android => host_os.contains("android"),
        OperatingSystem::IOs => host_os.contains("apple-ios"),
    })
}

fn generate_bindings() -> Result<(), Box<dyn Error>> {
    let mut bindings = bindgen_for_mac(bindgen::Builder::default())?
        .header("src/wrapper.h")
        .clang_arg(format!("-I{}", CBL_INCLUDE_DIR));

    // Fix cross-compilation to Android targets from any host (macOS, Windows,
    // Linux). The clang_arg calls point bindgen at the NDK sysroot and the
    // arch-specific usr/include so it doesn't fall back to the host's standard
    // headers (which fail with "Unsupported architecture").
    // FTR: https://github.com/rust-lang/rust-bindgen/issues/1780
    if is_target(OperatingSystem::Android)? {
        // NDK prebuilt toolchains live under a host-tagged directory.
        let host_tag = if is_host(OperatingSystem::Windows)? {
            "windows-x86_64"
        } else if is_host(OperatingSystem::MacOs)? {
            "darwin-x86_64"
        } else {
            "linux-x86_64"
        };
        let ndk_home = env::var("NDK_HOME")
            .or_else(|_| env::var("ANDROID_NDK_HOME"))
            .expect("Set NDK_HOME (or ANDROID_NDK_HOME) to your Android NDK to build for Android");
        let ndk_sysroot = format!("{ndk_home}/toolchains/llvm/prebuilt/{host_tag}/sysroot");
        // Header include dir is keyed by the canonical Android triple, which is
        // not always the Rust target triple (e.g. armv7 → arm-linux-androideabi).
        let target_triplet = match env::var("CARGO_CFG_TARGET_ARCH")
            .expect("Can't read target arch value!")
            .as_str()
        {
            "arm" => "arm-linux-androideabi",
            "aarch64" => "aarch64-linux-android",
            "x86" => "i686-linux-android",
            "x86_64" => "x86_64-linux-android",
            other => panic!("Unsupported android arch: {other}"),
        };
        bindings = bindings
            .clang_arg(format!("--sysroot={ndk_sysroot}"))
            .clang_arg(format!("-I{ndk_sysroot}/usr/include"))
            .clang_arg(format!("-I{ndk_sysroot}/usr/include/{target_triplet}"))
            .clang_arg(format!("--target={target_triplet}"));
    }

    // Cross compiling from Mac to Windows
    if is_host(OperatingSystem::MacOs)? && is_target(OperatingSystem::Windows)? {
        let homebrew_prefix = Command::new("brew")
            .arg("--prefix")
            .arg("mingw-w64")
            .output()?
            .stdout;
        let homebrew_prefix =
            String::from_utf8_lossy(&homebrew_prefix[..homebrew_prefix.len() - 1]);
        let mingw_path = format!("{homebrew_prefix}/toolchain-x86_64/x86_64-w64-mingw32");
        let mingw_include_path = format!("{mingw_path}/include");
        bindings = bindings
            .clang_arg(format!("-I{}", mingw_include_path))
            .clang_arg(format!("--target={}", "x86_64-pc-windows-gnu"));
    }

    if is_host(OperatingSystem::Windows)? && is_target(OperatingSystem::Windows)? {
        let mingw_path = env::var("MINGW64_DIR")
            .expect("Please set MINGW64_DIR to the location of your mingw64 installation ");
        let mingw_include_path = format!("{mingw_path}\\include");
        bindings = bindings
            .clang_arg(format!("-I{}", mingw_include_path))
            .clang_arg(format!("--target={}", "x86_64-pc-windows-gnu"));
    }

    let out_dir = env::var("OUT_DIR")?;
    bindings
        .allowlist_type("CBL.*")
        .allowlist_type("FL.*")
        .allowlist_var("k?CBL.*")
        .allowlist_var("k?FL.*")
        .allowlist_function("CBL.*")
        .allowlist_function("_?FL.*")
        .no_copy("FLSliceResult")
        .size_t_is_usize(true)
        .parse_callbacks(Box::new(bindgen::CargoCallbacks::new()))
        .generate()
        .expect("Unable to generate bindings")
        .write_to_file(PathBuf::from(out_dir).join("bindings.rs"))
        .expect("Couldn't write bindings!");

    Ok(())
}

/// Map the Rust `TARGET` triple to the on-disk `libcblite_*/lib/<dir>` name.
/// All Android ABIs match their Rust triple except 32-bit ARM: Rust calls it
/// `armv7-linux-androideabi` while the prebuilt libs ship under the canonical
/// `arm-linux-androideabi`. Everything else is passed through unchanged.
fn cbl_lib_dir_name(target: &str) -> String {
    if target == "armv7-linux-androideabi" {
        "arm-linux-androideabi".to_string()
    } else {
        target.to_string()
    }
}

fn configure_rustc() -> Result<(), Box<dyn Error>> {
    println!("cargo:rerun-if-changed=src/wrapper.h");
    println!("cargo:rerun-if-changed={}", CBL_INCLUDE_DIR);
    println!("cargo:rerun-if-changed={}", CBL_LIB_DIR);
    println!("cargo:rustc-link-search={}", env::var("OUT_DIR")?);

    let target_dir = env::var("TARGET")?;
    let target_os = env::var("CARGO_CFG_TARGET_OS")?;
    if target_os == "ios" {
        let target_arch = env::var("CARGO_CFG_TARGET_ARCH").expect("Can't read target_arch");
        // Check if this is a simulator target by looking at the full TARGET string
        let is_simulator = target_dir.contains("sim") || target_dir.contains("x86_64");
        let ios_framework = match (target_arch.as_str(), is_simulator) {
            ("aarch64", false) => "ios-arm64",
            ("aarch64", true) | ("x86_64", _) => "ios-arm64_x86_64-simulator",
            _ => panic!("Unsupported ios target"),
        };

        println!(
            "cargo:rustc-link-search=framework={}/{}/ios/CouchbaseLite.xcframework/{}",
            env!("CARGO_MANIFEST_DIR"),
            CBL_LIB_DIR,
            ios_framework,
        );
        println!("cargo:rustc-link-lib=framework=CouchbaseLite");
    } else if target_os == "macos" {
        println!("cargo:rustc-link-lib=dylib=cblite");
        println!(
            "cargo:rustc-link-search={}/{}/macos",
            env!("CARGO_MANIFEST_DIR"),
            CBL_LIB_DIR
        );
    } else {
        println!("cargo:rustc-link-lib=dylib=cblite");
        println!(
            "cargo:rustc-link-search={}/{}/{}",
            env!("CARGO_MANIFEST_DIR"),
            CBL_LIB_DIR,
            cbl_lib_dir_name(&target_dir)
        );
    }
    Ok(())
}

pub fn copy_lib() -> Result<(), Box<dyn Error>> {
    let target_os = env::var("CARGO_CFG_TARGET_OS")?;
    let lib_path = PathBuf::from(format!(
        "{}/{}/{}/",
        env!("CARGO_MANIFEST_DIR"),
        CBL_LIB_DIR,
        if target_os == "ios" {
            "ios".to_string()
        } else if target_os == "macos" {
            "macos".to_string()
        } else {
            cbl_lib_dir_name(&env::var("TARGET").unwrap())
        }
    ));
    let dest_path = PathBuf::from(format!("{}/", env::var("OUT_DIR")?));

    match target_os.as_str() {
        "android" => {
            fs::copy(
                lib_path.join("libcblite.stripped.so"),
                dest_path.join("libcblite.so"),
            )?;
        }
        "ios" => {
            let mut copy_options = dir::CopyOptions::new();
            copy_options.overwrite = true;

            dir::copy(
                lib_path.join("CouchbaseLite.xcframework"),
                dest_path,
                &copy_options,
            )?;
        }
        "linux" => {
            let major = cbl_major_version();
            let versioned_so = format!("libcblite.so.{major}");
            fs::copy(lib_path.join(&versioned_so), dest_path.join(&versioned_so))?;
            // Needed only for build, not required for run
            fs::copy(lib_path.join(&versioned_so), dest_path.join("libcblite.so"))?;
        }
        "macos" => {
            let major = cbl_major_version();
            let versioned_dylib = format!("libcblite.{major}.dylib");
            fs::copy(
                lib_path.join(&versioned_dylib),
                dest_path.join(&versioned_dylib),
            )?;
            // Needed only for build, not required for run
            fs::copy(
                lib_path.join(&versioned_dylib),
                dest_path.join("libcblite.dylib"),
            )?;
        }
        "windows" => {
            fs::copy(lib_path.join("cblite.dll"), dest_path.join("cblite.dll"))?;
            // Needed only for build, not required for run
            fs::copy(lib_path.join("cblite.lib"), dest_path.join("cblite.lib"))?;
        }
        _ => {
            panic!("Unsupported target: {}", env::var("CARGO_CFG_TARGET_OS")?);
        }
    }

    Ok(())
}
