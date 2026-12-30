use std::env;
use std::path::PathBuf;
use std::process::Command;

fn main() {
    if env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows") {
        return;
    }

    let manifest_dir = match env::var("CARGO_MANIFEST_DIR") {
        Ok(v) => PathBuf::from(v),
        Err(err) => panic!("CARGO_MANIFEST_DIR missing: {err}"),
    };
    let out_dir = match env::var("OUT_DIR") {
        Ok(v) => PathBuf::from(v),
        Err(err) => panic!("OUT_DIR missing: {err}"),
    };
    let assets_dir = manifest_dir.join("../../assets");
    let rc_path = assets_dir.join("app.rc");
    let ico_path = assets_dir.join("app.ico");
    let obj_path = out_dir.join("app_res.o");

    println!("cargo:rerun-if-changed={}", rc_path.display());
    println!("cargo:rerun-if-changed={}", ico_path.display());

    let output = Command::new("windres")
        .current_dir(&assets_dir)
        .args([
            "--input-format=rc",
            "--output-format=coff",
            "--target=pe-x86-64",
            "-c",
            "65001",
            "--use-temp-file",
            "-i",
            "app.rc",
            "-o",
            obj_path
                .to_str()
                .unwrap_or_else(|| panic!("non-UTF-8 OUT_DIR: {}", obj_path.display())),
        ])
        .output()
        .unwrap_or_else(|err| panic!("failed to execute windres: {err}"));

    if !output.status.success() {
        panic!(
            "windres failed (status={}):\nstdout: {}\nstderr: {}",
            output.status,
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
    }

    println!("cargo:rustc-link-arg-bin=WatchGame={}", obj_path.display());
}
