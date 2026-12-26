use std::env;
use std::fs::File;
use std::io::Write;
use std::path::PathBuf;

pub fn main() {
    let out = &PathBuf::from(env::var_os("OUT_DIR").unwrap());
    File::create(out.join("memory.x"))
        .unwrap()
        .write_all(include_bytes!("memory.x"))
        .unwrap();
    println!("cargo:rustc-link-search={}", out.display());
    println!("cargo:rerun-if-changed=memory.x");

    // Convert Broadcom text NVRAM (`nvram_rp2040.txt`) to 4-byte-aligned NUL-delimited binary blob.
    let manifest_dir = PathBuf::from(env::var_os("CARGO_MANIFEST_DIR").unwrap());
    let nvram_txt_path = manifest_dir.join("../poc/cyw43-firmware/nvram_rp2040.txt");
    println!("cargo:rerun-if-changed={}", nvram_txt_path.display());

    let nvram_txt = std::fs::read_to_string(&nvram_txt_path)
        .expect("Missing poc/cyw43-firmware/nvram_rp2040.txt. Run ./scripts/fetch-cyw43-firmware.sh first.");
    let mut nvram_bin = Vec::new();
    for raw_line in nvram_txt.lines() {
        let line = raw_line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        nvram_bin.extend_from_slice(line.as_bytes());
        nvram_bin.push(0);
    }
    // End-of-table NUL + 4-byte word alignment
    nvram_bin.push(0);
    while nvram_bin.len() % 4 != 0 {
        nvram_bin.push(0);
    }
    File::create(out.join("nvram_rp2040.bin"))
        .unwrap()
        .write_all(&nvram_bin)
        .unwrap();
}
