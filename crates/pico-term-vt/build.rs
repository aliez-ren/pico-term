use std::env;

fn main() {
    let target = env::var("TARGET").unwrap();
    assert!(
        target == "thumbv8m.main-none-eabihf",
        "This crate is only for the RP2350, not {target}. ./scripts/test.sh runs its tests."
    );

    // The devShell sets this to the libghostty-vt package in flake.nix.
    let var = "LIBGHOSTTY_VT";
    println!("cargo:rerun-if-env-changed={var}");
    let package = env::var(var)
        .unwrap_or_else(|_| panic!("{var} is not set. Run this inside `nix develop`."));

    println!("cargo:rerun-if-changed={package}/lib/libghostty-vt.a");
    println!("cargo:rustc-link-search=native={package}/lib");
    println!("cargo:rustc-link-lib=static=ghostty-vt");
}
