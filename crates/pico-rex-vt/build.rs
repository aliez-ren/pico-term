use std::env;
use std::path::PathBuf;

fn main() {
    let manifest_dir = PathBuf::from(env::var("CARGO_MANIFEST_DIR").unwrap());
    let repo_root = manifest_dir
        .parent()
        .and_then(|p| p.parent())
        .expect("crates/pico-rex-vt must live under repo root");

    let target = env::var("TARGET").unwrap();
    let is_rp2350 = target.starts_with("thumbv8m");

    let lib_dir = if let Ok(dir) = env::var("LIBGHOSTTY_VT_LIB_DIR") {
        PathBuf::from(dir)
    } else if is_rp2350 {
        repo_root.join("poc/out-rp2350/lib")
    } else {
        repo_root.join("poc/out-host/lib")
    };

    let lib_file = lib_dir.join("libghostty-vt.a");
    if !lib_file.exists() {
        panic!(
            "Missing {}. Run `./scripts/build-libghostty-vt.sh {}` inside `nix develop` first.",
            lib_file.display(),
            if is_rp2350 { "rp2350" } else { "host" }
        );
    }

    // Copy static archive into OUT_DIR so Apple ld64 never picks a sibling .dylib.
    let out_dir = PathBuf::from(env::var("OUT_DIR").unwrap());
    let staged_lib = out_dir.join("libghostty-vt.a");
    std::fs::copy(&lib_file, &staged_lib).expect("stage libghostty-vt.a into OUT_DIR");

    println!("cargo:rustc-link-search=native={}", out_dir.display());
    println!("cargo:rustc-link-lib=static=ghostty-vt");
    println!("cargo:rerun-if-env-changed=LIBGHOSTTY_VT_LIB_DIR");
    println!("cargo:rerun-if-changed={}", lib_file.display());
}
