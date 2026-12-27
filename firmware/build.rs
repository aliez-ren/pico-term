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

    // The time servers' answers cannot be from before this.
    println!("cargo:rerun-if-env-changed=BUILD_EPOCH");
    if env::var_os("BUILD_EPOCH").is_none() {
        let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap();
        println!("cargo:rustc-env=BUILD_EPOCH={}", now.as_secs());
    }
    // What to call this build in the settings.
    println!("cargo:rerun-if-env-changed=PICO_TERM_BUILD");
    let build = env::var("PICO_TERM_BUILD").unwrap_or_else(|_| String::from("dev"));
    println!("cargo:rustc-env=PICO_TERM_BUILD={build}");
    // A certificate authority to trust instead of the public ones, for scripts/test-tailscale.sh.
    println!("cargo:rustc-check-cfg=cfg(test_ca)");
    println!("cargo:rerun-if-env-changed=CA_DER");
    if env::var_os("CA_DER").is_some() {
        println!("cargo:rustc-cfg=test_ca");
    }

    let manifest_dir = PathBuf::from(env::var_os("CARGO_MANIFEST_DIR").unwrap());

    // firmware/src/wifi_firmware.rs unpacks it.
    let firmware_path = manifest_dir.join("../poc/cyw43-firmware/43439A0.bin");
    println!("cargo:rerun-if-changed={}", firmware_path.display());
    let firmware = std::fs::read(&firmware_path)
        .expect("Missing poc/cyw43-firmware/43439A0.bin. Run ./scripts/fetch-cyw43-firmware.sh first.");
    let packed = miniz_oxide::deflate::compress_to_vec(&firmware, 10);
    std::fs::write(out.join("43439A0.deflate"), packed).unwrap();
    println!("cargo:rustc-env=WIFI_FIRMWARE_LEN={}", firmware.len());

    // Convert Broadcom text NVRAM (`nvram_rp2040.txt`) to 4-byte-aligned NUL-delimited binary blob.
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
