{
  description = "pico-rex: Rex terminal client for ClockworkPi PicoCalc (RP2350 / Pico 2 W)";

  inputs = {
    nixpkgs.url = "github:NixOS/nixpkgs/nixos-unstable";
    rust-overlay = {
      url = "github:oxalica/rust-overlay";
      inputs.nixpkgs.follows = "nixpkgs";
    };
    zig-overlay = {
      url = "github:mitchellh/zig-overlay";
      inputs.nixpkgs.follows = "nixpkgs";
    };
  };

  outputs = { self, nixpkgs, rust-overlay, zig-overlay }:
    let
      systems = [ "aarch64-darwin" "x86_64-darwin" "x86_64-linux" "aarch64-linux" ];
      forAllSystems = nixpkgs.lib.genAttrs systems;
    in
    {
      devShells = forAllSystems (system:
        let
          pkgs = import nixpkgs {
            inherit system;
            overlays = [
              rust-overlay.overlays.default
              zig-overlay.overlays.default
            ];
          };

          rustToolchain = pkgs.rust-bin.stable.latest.default.override {
            extensions = [
              "rust-src"
              "rust-analyzer"
              "clippy"
              "rustfmt"
              "llvm-tools"
            ];
            targets = [
              "thumbv8m.main-none-eabihf"
            ];
          };

          # libghostty-vt requires Zig 0.17.x
          zigPkg =
            if pkgs.zigpkgs ? "0.17.1" then pkgs.zigpkgs."0.17.1"
            else if pkgs.zigpkgs ? "0.17.0" then pkgs.zigpkgs."0.17.0"
            else pkgs.zig;
        in
        {
          default = pkgs.mkShell {
            packages = [
              rustToolchain
              zigPkg

              # RP2350 / Cortex-M33 embedded tools
              pkgs.flip-link
              pkgs.picotool
              pkgs.probe-rs-tools
              pkgs.llvmPackages.bintools

              # picocalc-sim (scripts/build-picocalc-sim.sh)
              pkgs.cmake
              pkgs.ninja
              pkgs.sdl3

              # Build & protocol inspection utilities
              pkgs.pkg-config
              pkgs.jq
              pkgs.curl
              pkgs.websocat
            ];

            CFLAGS = pkgs.lib.optionalString pkgs.stdenv.hostPlatform.isDarwin "-Wno-error=unguarded-availability -mmacosx-version-min=14.0";

            shellHook = ''
              echo "pico-rex devShell ready:"
              echo "  rustc: $(rustc --version)"
              echo "  zig:   $(zig version)"
            '';
          };
        });
    };
}
