{
  description = "pico-term: Rex terminal client for ClockworkPi PicoCalc (RP2350 / Pico 2 W)";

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
      forAllSystems = f: nixpkgs.lib.genAttrs systems (system: f (import nixpkgs {
        inherit system;
        overlays = [
          rust-overlay.overlays.default
          zig-overlay.overlays.default
        ];
      }));

      # Every patch in a folder, in the order of their numbers.
      patchesIn = nixpkgs.lib.filesystem.listFilesRecursive;
    in
    {
      packages = forAllSystems (pkgs:
        let
          inherit (pkgs) lib stdenv;

          # libghostty-vt requires Zig 0.17.x
          zigPkg =
            if pkgs.zigpkgs ? "0.17.1" then pkgs.zigpkgs."0.17.1"
            else if pkgs.zigpkgs ? "0.17.0" then pkgs.zigpkgs."0.17.0"
            else pkgs.zig;

          # libghostty-vt for the RP2350, with patches/libghostty-vt/*.patch. On macOS its build
          # runs /usr/bin/xcrun, so it needs Nix's sandbox off, which is the default there.
          libghostty-vt = stdenv.mkDerivation (finalAttrs: {
            pname = "libghostty-vt";
            version = "1.1.0";

            src = pkgs.fetchurl {
              url = "https://release.files.ghostty.org/libghostty-vt/${finalAttrs.version}/libghostty-vt-${finalAttrs.version}.tar.gz";
              hash = "sha256-5rx/Epm1fHTGH7+NigXMECl00KhIcx2uVou3o2Lu5XA=";
            };
            deps = pkgs.fetchzip {
              url = "https://release.files.ghostty.org/libghostty-vt/${finalAttrs.version}/libghostty-vt-${finalAttrs.version}-deps.tar.gz";
              hash = "sha256-bqi6TjqxfMtLYyStfHeqZBPsapfdJHVT3ILxL7u+kEQ=";
            };
            patches = patchesIn ./patches/libghostty-vt;

            nativeBuildInputs = [ zigPkg pkgs.llvmPackages.bintools-unwrapped ]
              ++ lib.optionals stdenv.hostPlatform.isDarwin [ pkgs.darwin.cctools pkgs.xcbuild ];

            dontConfigure = true;
            buildPhase = ''
              runHook preBuild
              export ZIG_GLOBAL_CACHE_DIR="$TMPDIR/zig-cache"
              zig build --system "$deps" --prefix "$PWD/zig-out" \
                -Dsimd=false -Dvt-features=-all,+snapshot,+grid-introspection,+input-encode \
                -Dtarget=thumb-freestanding-eabihf -Dcpu=cortex_m33+fp_armv8d16sp -Doptimize=ReleaseSmall
              runHook postBuild
            '';
            installPhase = ''
              runHook preInstall
              mkdir -p "$out/lib"
              cp zig-out/lib/libghostty-vt.a "$out/lib/"
              # Zig's own memcpy and the like copy byte by byte in a small build. Without them the
              # whole firmware gets those of Rust, which copy words.
              llvm-objcopy $(printf -- '--localize-symbol=%s ' mem{cpy,move,set,cmp} bcmp \
                __aeabi_mem{cpy,move,set,clr}{,4,8}) "$out/lib/libghostty-vt.a"
              cp -r zig-out/include "$out/"
              runHook postInstall
            '';
            # Nothing in a static library needs it, and this computer's strip does not know the RP2350.
            dontFixup = true;
          });

          # The PicoCalc drawn around the emulator's LCD.
          picocalc-chassis = pkgs.rustPlatform.buildRustPackage {
            pname = "picocalc-chassis";
            version = "0.1.0";
            src = ./crates/picocalc-chassis;
            cargoLock.lockFile = ./Cargo.lock;
            # Writable: cargo drops the rest of the workspace from it.
            postPatch = "install -m644 ${./Cargo.lock} Cargo.lock";
            postInstall = ''cp -r include "$out/"'';
          };

          # Rust for web pages; the devShell's builds for the RP2350.
          wasmRust = pkgs.rust-bin.stable.latest.minimal.override { targets = [ "wasm32-unknown-unknown" ]; };
        in
        lib.optionalAttrs (stdenv.hostPlatform.system == "x86_64-linux") {
          # The demo page without the firmware, which scripts/build-web.sh adds.
          web = pkgs.callPackage ./web/package.nix {
            inherit (self.packages.x86_64-linux) libghostty-vt picocalc-sim;
            rustPlatform = pkgs.makeRustPlatform { cargo = wasmRust; rustc = wasmRust; };
          };
          web-linux = pkgs.callPackage ./web/linux/image.nix { };
        } // {
          inherit libghostty-vt;

          # Tailscale for microcontrollers, with patches/tailfeather/*.patch. Only the sources:
          # scripts/link-tailfeather.sh links to them.
          tailfeather = pkgs.applyPatches {
            name = "tailfeather";
            src = pkgs.fetchFromGitHub {
              owner = "no-std-rs";
              repo = "tailfeather";
              rev = "ccdf77f09f7baf734de2fcf5b70eb47b08bc1e37";
              hash = "sha256-3GaGq4NqKgU0Wbu0GAAdpfI+ARb+n04nDag90wYBt7Q=";
            };
            patches = patchesIn ./patches/tailfeather;
          };

          # An instruction-level RP2350 and PicoCalc emulator, with patches/picocalc-sim/*.patch.
          picocalc-sim = stdenv.mkDerivation (finalAttrs: {
            pname = "picocalc-sim";
            version = "0-unstable-${builtins.substring 0 7 finalAttrs.src.rev}";

            src = pkgs.fetchFromGitHub {
              owner = "sg";
              repo = "picocalc-sim";
              rev = "b26629637dfaec89d1bad9722d6c4df8c0d1e89e";
              hash = "sha256-mTd1O61bNRz24BXyf8qIkyE78tzGepcOxwmExjjPFlg=";
            };
            patches = patchesIn ./patches/picocalc-sim;

            nativeBuildInputs = [ pkgs.cmake pkgs.ninja ];
            buildInputs = [ pkgs.sdl3 ];

            # The versions of Dear ImGui and lwIP are those in its cmake/Dependencies.cmake.
            cmakeFlags = [
              (lib.cmakeFeature "PICOCALC_SIM_VERSION" "${builtins.substring 0 7 finalAttrs.src.rev}+pico-term")
              (lib.cmakeFeature "PICOCALC_SIM_CHASSIS_LIB" "${picocalc-chassis}/lib/libpicocalc_chassis.a")
              (lib.cmakeFeature "PICOCALC_SIM_CHASSIS_INCLUDE" "${picocalc-chassis}/include")
              (lib.cmakeBool "PICOCALC_SIM_FETCH_SDL" false)
              (lib.cmakeFeature "IMGUI_DIR" "${pkgs.fetchFromGitHub {
                owner = "ocornut";
                repo = "imgui";
                rev = "v1.92.9b";
                hash = "sha256-IjW+qddzKu9jOj3QCGhkChVK2UOvwl493ffUIIn/ZVQ=";
              }}")
              (lib.cmakeFeature "LWIP_DIR" "${pkgs.fetchFromGitHub {
                owner = "lwip-tcpip";
                repo = "lwip";
                rev = "77dcd25a72509eb83f72b033d219b1d40cd8eb95";
                hash = "sha256-8TYbUgHNv9SV3l203WVfbwDEHFonDAQqdykiX9OoM34=";
              }}")
            ];
            ninjaFlags = [ "picocalc-sim" "picocalc-sim-mkcard" ];

            installPhase = ''
              runHook preInstall
              install -Dm755 picocalc-sim tools/mkcard/picocalc-sim-mkcard -t "$out/bin"
              runHook postInstall
            '';
            meta.mainProgram = "picocalc-sim";
          });
        });

      devShells = forAllSystems (pkgs:
        let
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
        in
        {
          default = pkgs.mkShell {
            packages = [
              rustToolchain

              # RP2350 / Cortex-M33 embedded tools
              pkgs.flip-link
              pkgs.picotool
              pkgs.probe-rs-tools
              pkgs.llvmPackages.bintools

              # Build & protocol inspection utilities
              pkgs.pkg-config
              pkgs.jq
              pkgs.curl
              pkgs.websocat
            ];

            # crates/pico-term-vt links this.
            LIBGHOSTTY_VT = self.packages.${pkgs.stdenv.hostPlatform.system}.libghostty-vt;

            CFLAGS = pkgs.lib.optionalString pkgs.stdenv.hostPlatform.isDarwin "-Wno-error=unguarded-availability -mmacosx-version-min=14.0";

            shellHook = ''
              # .githooks/pre-commit runs clippy.
              if [ -e .githooks ] && command -v git >/dev/null; then
                git config core.hooksPath .githooks || true
              fi
              echo "pico-term devShell ready:"
              echo "  rustc: $(rustc --version)"
            '';
          };
        });
    };
}
