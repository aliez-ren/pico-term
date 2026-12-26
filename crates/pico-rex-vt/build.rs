use std::env;
use std::path::PathBuf;

fn main() {
    // The devShell sets these to the libghostty-vt packages in flake.nix.
    let target = env::var("TARGET").unwrap();
    let var = if target.starts_with("thumbv8m") {
        "LIBGHOSTTY_VT_RP2350"
    } else {
        "LIBGHOSTTY_VT_HOST"
    };
    println!("cargo:rerun-if-env-changed={var}");
    let package = env::var(var)
        .unwrap_or_else(|_| panic!("{var} is not set. Run this inside `nix develop`."));

    let lib_file = PathBuf::from(package).join("lib/libghostty-vt.a");
    if !lib_file.exists() {
        panic!("Missing {} (from {var}).", lib_file.display());
    }

    // Copy static archive into OUT_DIR so Apple ld64 never picks a sibling .dylib.
    let out_dir = PathBuf::from(env::var("OUT_DIR").unwrap());
    let staged_lib = out_dir.join("libghostty-vt.a");
    // Files in the Nix store are read-only, and so are their copies: remove the last one first.
    let _ = std::fs::remove_file(&staged_lib);
    std::fs::copy(&lib_file, &staged_lib).expect("stage libghostty-vt.a into OUT_DIR");

    println!("cargo:rustc-link-search=native={}", out_dir.display());
    println!("cargo:rustc-link-lib=static=ghostty-vt");
    println!("cargo:rerun-if-changed={}", lib_file.display());
}
