//! Build-only declared-layout evidence; unsupported observations remain Unknown.
#[path = "build_support/pcm_clippy.rs"]
mod pcm_clippy;
#[path = "build_support/pcm_gate.rs"]
mod pcm_gate;
#[path = "build_support/pcm_sccache.rs"]
mod pcm_sccache;
use std::{
    env,
    ffi::OsStr,
    fs,
    path::{Path, PathBuf},
    process::Command,
};
fn nonempty(name: &str) -> bool {
    env::var_os(name).is_some_and(|value| !value.is_empty())
}
fn invoke<S: AsRef<OsStr>>(compiler: &Path, args: &[S], evidence: &mut String) -> Option<String> {
    let displayed: Vec<_> = args.iter().map(AsRef::as_ref).collect();
    evidence.push_str(&format!("command: {compiler:?} {displayed:?}\n"));
    match Command::new(compiler).args(args).output() {
        Ok(output) => {
            evidence.push_str(&format!(
                "exit: {:?}\nstdout:\n{}\nstderr:\n{}\n",
                output.status.code(),
                String::from_utf8_lossy(&output.stdout),
                String::from_utf8_lossy(&output.stderr)
            ));
            output
                .status
                .success()
                .then(|| String::from_utf8(output.stdout).ok())
                .flatten()
        }
        Err(error) => {
            evidence.push_str(&format!("compiler command error: {error}\n"));
            None
        }
    }
}
fn ordinary_install(root: &Path, target: &str, evidence: &mut String) -> bool {
    let rustlib = root.join("lib/rustlib");
    let components = rustlib.join("components");
    let installer = rustlib.join("rust-installer-version");
    let manifest = rustlib.join(format!("manifest-rust-std-{target}"));
    for path in [&components, &installer, &manifest] {
        println!("cargo:rerun-if-changed={}", path.display());
        evidence.push_str(&format!("installation metadata: {path:?}\n"));
    }
    let Ok(components) = fs::read_to_string(components) else {
        return false;
    };
    let Ok(installer) = fs::read_to_string(installer) else {
        return false;
    };
    let Ok(manifest) = fs::read_to_string(manifest) else {
        return false;
    };
    let compiler = root.join(pcm_clippy::RUSTC_BIN);
    evidence.push_str(&format!("sysroot compiler path: {compiler:?}\n"));
    compiler.is_file()
        && installer.trim() == "3"
        && components
            .lines()
            .any(|line| line == format!("rustc-{target}"))
        && components
            .lines()
            .any(|line| line == format!("rust-std-{target}"))
        && manifest
            .lines()
            .any(|line| line.starts_with(&format!("file:lib/rustlib/{target}/lib/libstd-")))
}
fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-changed=build_support/pcm_gate.rs");
    println!("cargo:rerun-if-changed=build_support/pcm_clippy.rs");
    println!("cargo:rerun-if-changed=build_support/pcm_sccache.rs");
    let host = env::var("HOST").unwrap_or_default();
    let target = env::var("TARGET").unwrap_or_default();
    let target_flags = format!(
        "CARGO_TARGET_{}_RUSTFLAGS",
        target.replace('-', "_").to_uppercase()
    );
    let inputs = [
        "RUSTC",
        "CARGO_BUILD_RUSTC",
        "PATH",
        "HOST",
        "TARGET",
        "RUSTUP_TOOLCHAIN",
        "RUSTUP_HOME",
        "RUSTC_WRAPPER",
        "RUSTC_WORKSPACE_WRAPPER",
        "RUSTFLAGS",
        "CARGO_ENCODED_RUSTFLAGS",
        "CARGO_BUILD_RUSTFLAGS",
        "RUSTC_BOOTSTRAP",
        "RUST_SYSROOT",
        "RUSTC_SYSROOT",
        "CARGO_BUILD_TARGET",
        "SYSROOT",
        "RUSTC_STAGE",
        "CARGO_UNSTABLE_BUILD_STD",
        "CARGO_UNSTABLE_BUILD_STD_FEATURES",
        "CARGO_BUILD_RUSTC_WRAPPER",
        "CARGO_BUILD_RUSTC_WORKSPACE_WRAPPER",
        "CLIPPY_ARGS",
    ];
    for input in inputs
        .iter()
        .copied()
        .chain(std::iter::once(target_flags.as_str()))
    {
        println!("cargo:rerun-if-env-changed={input}");
    }
    let rustc_wrapper = env::var_os("RUSTC_WRAPPER").filter(|s| !s.is_empty());
    let cargo_rustc_wrapper = env::var_os("CARGO_BUILD_RUSTC_WRAPPER").filter(|s| !s.is_empty());
    let mismatched_cargo_wrapper =
        cargo_rustc_wrapper.is_some() && cargo_rustc_wrapper != rustc_wrapper;
    let encoded_flags = env::var_os("CARGO_ENCODED_RUSTFLAGS");
    let unsupported = [
        "RUSTFLAGS",
        "CARGO_BUILD_RUSTFLAGS",
        "RUSTC_BOOTSTRAP",
        "RUST_SYSROOT",
        "RUSTC_SYSROOT",
        "SYSROOT",
        "RUSTC_STAGE",
        "CARGO_UNSTABLE_BUILD_STD",
        "CARGO_UNSTABLE_BUILD_STD_FEATURES",
        "CARGO_BUILD_RUSTC_WORKSPACE_WRAPPER",
    ]
    .into_iter()
    .chain(std::iter::once(target_flags.as_str()))
    .any(nonempty)
        || !pcm_gate::supported_codegen_flags(encoded_flags.as_deref())
        || mismatched_cargo_wrapper
        || !pcm_clippy::benign_args(env::var_os("CLIPPY_ARGS").as_deref());
    let compiler = env::var_os("RUSTC").map(PathBuf::from);
    let mut evidence = format!(
        "contract: pinned-std-arc-audiodata-retained-vec-v1\nhost: {host}\ntarget: {target}\n"
    );
    let decision = compiler
        .as_deref()
        .ok_or("missing_cargo_selected_compiler")
        .and_then(|compiler| {
            let verbose = invoke(compiler, &["-Vv"], &mut evidence)
                .ok_or("compiler_metadata_command_failed")?;
            let sysroot = invoke(compiler, &["--print", "sysroot"], &mut evidence)
                .ok_or("sysroot_command_failed")?;
            let root = Path::new(sysroot.trim());
            let installed = ordinary_install(root, &target, &mut evidence);
            pcm_gate::decide(pcm_gate::Observation {
                verbose: &verbose,
                host: &host,
                target: &target,
                ordinary_install: installed,
                unsupported_inputs: unsupported,
            })?;
            let qualified_rustc_wrapper = if let Some(wrapper) = rustc_wrapper.as_deref() {
                let wrapper = PathBuf::from(wrapper);
                if !pcm_sccache::is_sccache_binary(&wrapper) {
                    return Err("unqualified_rustc_wrapper");
                }
                let version = invoke(&wrapper, &["--version"], &mut evidence)
                    .ok_or("rustc_wrapper_version_command_failed")?;
                if !pcm_sccache::valid_version(&version) {
                    return Err("unqualified_rustc_wrapper_version");
                }
                let wrapped_verbose = invoke(
                    &wrapper,
                    &[compiler.as_os_str(), OsStr::new("-Vv")],
                    &mut evidence,
                )
                .ok_or("rustc_wrapper_compiler_metadata_failed")?;
                let wrapped_sysroot = invoke(
                    &wrapper,
                    &[
                        compiler.as_os_str(),
                        OsStr::new("--print"),
                        OsStr::new("sysroot"),
                    ],
                    &mut evidence,
                )
                .ok_or("rustc_wrapper_sysroot_failed")?;
                if !pcm_sccache::matching_passthrough(
                    &verbose,
                    &wrapped_verbose,
                    &wrapped_sysroot,
                    root,
                ) {
                    return Err("rustc_wrapper_compiler_or_sysroot_mismatch");
                }
                evidence.push_str(
                    "qualified sccache RUSTC_WRAPPER passthrough for pinned rustc; declared storage layout only\n",
                );
                Some(wrapper)
            } else {
                None
            };
            if let Some(wrapper) = env::var_os("RUSTC_WORKSPACE_WRAPPER").filter(|s| !s.is_empty())
            {
                let wrapper = PathBuf::from(wrapper);
                // Watch missing/repaired installation entries too, before qualification.
                for path in [
                    root.join(pcm_clippy::CLIPPY_BIN),
                    root.join("lib/rustlib")
                        .join(format!("manifest-clippy-preview-{target}")),
                ] {
                    println!("cargo:rerun-if-changed={}", path.display());
                }
                let files = pcm_clippy::InstalledFiles::capture(root, compiler, &wrapper, &target)
                    .ok_or("unqualified_workspace_wrapper_installation")?;
                for path in files.paths() {
                    println!("cargo:rerun-if-changed={}", path.display());
                }
                evidence.push_str(&format!("installed Clippy files before probes: {files:?}\n"));
                let driver_verbose = invoke(&wrapper, &["-Vv"], &mut evidence)
                    .ok_or("clippy_metadata_command_failed")?;
                let driver_sysroot = invoke(&wrapper, &["--print", "sysroot"], &mut evidence)
                    .ok_or("clippy_sysroot_command_failed")?;
                let driver_version = invoke(&wrapper, &["--version"], &mut evidence)
                    .ok_or("clippy_version_command_failed")?;
                if !pcm_clippy::matching_driver(
                    &verbose,
                    &driver_verbose,
                    &driver_sysroot,
                    root,
                    &driver_version,
                ) {
                    return Err("clippy_compiler_or_sysroot_mismatch");
                }
                if let Some(rustc_wrapper) = qualified_rustc_wrapper.as_deref() {
                    let wrapped_driver_verbose = invoke(
                        rustc_wrapper,
                        &[wrapper.as_os_str(), OsStr::new("-Vv")],
                        &mut evidence,
                    )
                    .ok_or("rustc_wrapper_clippy_metadata_failed")?;
                    if wrapped_driver_verbose.trim() != verbose.trim() {
                        return Err("rustc_wrapper_clippy_mismatch");
                    }
                }
                if !files.unchanged() {
                    return Err("clippy_installation_changed_during_probes");
                }
                evidence.push_str("installed Clippy files unchanged after probes; separately validated benign CLIPPY_ARGS; declared storage layout only\n");
            }
            Ok(())
        });
    evidence.push_str(&format!("decision: {decision:?}\nrequested layout declaration only; no security/RSS/physical allocator claim\n"));
    let saved = env::var_os("OUT_DIR")
        .map(PathBuf::from)
        .is_some_and(|path| fs::write(path.join("pcm-arc-build-evidence.txt"), evidence).is_ok());
    let known = decision.is_ok() && saved;
    // Always override any caller text; unsupported builds retain legacy Audio.
    println!(
        "cargo:rustc-env=HEX_PCM_ARC_LAYOUT_KNOWN={}",
        if known { "1" } else { "0" }
    );
    println!("cargo:rustc-env=HEX_PCM_ARC_LAYOUT_TARGET={target}");
    println!("cargo:rustc-env=HEX_PCM_ARC_CONSTRUCTOR_FAMILY=arc-audiodata-retained-vec-v1");
    if !known {
        println!(
            "cargo:warning=PCM declared Arc layout Unknown: {}",
            decision.err().unwrap_or("evidence_write_failed")
        );
    }
}
