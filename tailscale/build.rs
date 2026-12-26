use std::env;
use std::path::PathBuf;

// The memory layout and the Wi-Fi chip's settings are those of ../firmware.
#[path = "../firmware/build.rs"]
#[allow(dead_code)]
mod firmware;

fn main() {
    let root = PathBuf::from(env::var_os("CARGO_MANIFEST_DIR").unwrap()).join("..");
    println!(
        "cargo:rustc-env=CYW43_FIRMWARE={}",
        root.join("poc/cyw43-firmware").display()
    );
    // A certificate authority to trust besides the public ones, for test/run.sh.
    println!("cargo:rustc-check-cfg=cfg(test_ca)");
    println!("cargo:rerun-if-env-changed=CA_DER");
    if env::var_os("CA_DER").is_some() {
        println!("cargo:rustc-cfg=test_ca");
    }
    firmware::main();
}
