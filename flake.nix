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

          # TLS for Tailscale, with patches/embedded-tls/*.patch. The sources again.
          embedded-tls = pkgs.applyPatches {
            name = "embedded-tls";
            src = pkgs.fetchFromGitHub {
              owner = "pawelchcki";
              repo = "embedded-tls";
              rev = "48fef49e6e7cbdaa44e9003a45078656f8955d3d";
              hash = "sha256-biIoUaqw8lHV3droG86ayrxwMlHBKfmkHFYymdwWCGY=";
            };
            patches = patchesIn ./patches/embedded-tls;
          };

          # The sources of TCP/IP for Embassy, with patches/embassy-net/*.patch.
          embassy-net = pkgs.applyPatches {
            name = "embassy-net";
            src = pkgs.fetchCrate {
              pname = "embassy-net";
              version = "0.9.1";
              hash = "sha256-KsUlADOpW/WV2s+0BhNzptVy4syZLCkLEvTktwpCgDQ=";
            };
            patches = patchesIn ./patches/embassy-net;
          };

          # The curve of SSH and Tailscale, with the field arithmetic in patches/curve25519-dalek/ in place of
          # its own. SSH has version 5, and Tailscale version 4.
          curve25519-dalek = version: hash: pkgs.applyPatches {
            name = "curve25519-dalek-${version}";
            src = pkgs.fetchCrate { pname = "curve25519-dalek"; inherit version hash; };
            postPatch = "cp -r ${./patches/curve25519-dalek}/* src/backend/serial/u32/";
          };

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

            nativeBuildInputs = [ zigPkg pkgs.llvmPackages.bintools-unwrapped pkgs.removeReferencesTo ]
              ++ lib.optionals stdenv.hostPlatform.isDarwin [ pkgs.darwin.cctools pkgs.xcbuild ];

            dontConfigure = true;
            buildPhase = ''
              runHook preBuild
              export ZIG_GLOBAL_CACHE_DIR="$TMPDIR/zig-cache"
              zig build --system "$deps" --prefix "$PWD/zig-out" \
                -Dsimd=false -Dvt-features=-all,+snapshot,+grid-introspection,+input-encode \
                -Dtarget=thumb-freestanding-eabihf -Dcpu=cortex_m33+fp_armv8d16sp -Doptimize=ReleaseFast
              runHook postBuild
            '';
            installPhase = ''
              runHook preInstall
              mkdir -p "$out/lib"
              cp zig-out/lib/libghostty-vt.a "$out/lib/"
              # Without Zig's own memcpy and the like, the whole firmware gets those of Rust, which
              # copy words.
              llvm-objcopy $(printf -- '--localize-symbol=%s ' mem{cpy,move,set,cmp} bcmp \
                __aeabi_mem{cpy,move,set,clr}{,4,8}) "$out/lib/libghostty-vt.a"
              # The names of source files in panics. With them, whoever gets the library from a cache
              # would get Zig, too, 400 MB.
              remove-references-to -t ${zigPkg} -t "$deps" "$out/lib/libghostty-vt.a"
              cp -r zig-out/include "$out/"
              runHook postInstall
            '';
            allowedReferences = [ ];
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

          tailfeather-src = pkgs.fetchFromGitHub {
            owner = "no-std-rs";
            repo = "tailfeather";
            rev = "ccdf77f09f7baf734de2fcf5b70eb47b08bc1e37";
            hash = "sha256-3GaGq4NqKgU0Wbu0GAAdpfI+ARb+n04nDag90wYBt7Q=";
          };

          # Rust for web pages; the devShell's builds for the RP2350.
          wasmRust = pkgs.rust-bin.stable.latest.minimal.override { targets = [ "wasm32-unknown-unknown" ]; };
        in
        {
          inherit libghostty-vt;

          # The web page without the firmware, which scripts/build-web.sh adds.
          web = pkgs.callPackage ./web/package.nix {
            inherit tailfeather-src;
            inherit (self.packages.${stdenv.hostPlatform.system}) libghostty-vt picocalc-sim;
            tailfeatherPatches = patchesIn ./patches/tailfeather-web;
            rustPlatform = pkgs.makeRustPlatform { cargo = wasmRust; rustc = wasmRust; };
          };

          # Tailscale for microcontrollers, with patches/tailfeather/*.patch. Only the sources:
          # scripts/link-tailfeather.sh links to them.
          tailfeather = pkgs.applyPatches {
            name = "tailfeather";
            src = tailfeather-src;
            patches = patchesIn ./patches/tailfeather;
            # In place of those that it depends on, see firmware/Cargo.toml.
            postPatch = ''
              cp -r ${embedded-tls} embedded-tls
              cp -r ${embassy-net} embassy-net
              cp -r ${curve25519-dalek "4.1.4" "sha256-8B2b6l+0tJznZKotVa1YJYM6n0rlfPX86Vh/snDNGhk="} curve25519-dalek-4
              cp -r ${curve25519-dalek "5.1.1" "sha256-+BUzgGllFXjyw98HLP29Gs2hKm4wHLlJlNjLM8QUXr0="} curve25519-dalek-5
            '';
          };

          # An instruction-level RP2350 and PicoCalc emulator, with patches/picocalc-sim/*.patch.
          picocalc-sim = stdenv.mkDerivation (finalAttrs: {
            pname = "picocalc-sim";
            version = "0-unstable-${builtins.substring 0 7 finalAttrs.src.rev}";

            src = pkgs.fetchFromGitHub {
              owner = "sg";
              repo = "picocalc-sim";
              rev = "a5066fa5e3f9a442a24816af53dbab3831555077";
              hash = "sha256-CTm6LVLgxSJW4oKItHZ9A3gYz3YG1LJAwiVkuxkLEGU=";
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
          # `minimal` is without the documentation, 770 MB.
          rustToolchain = extensions: pkgs.rust-bin.stable.latest.minimal.override {
            inherit extensions;
            targets = [
              "thumbv8m.main-none-eabihf"
            ];
          };
          # What scripts/build-uf2.sh needs.
          buildTools = [
            pkgs.flip-link
            pkgs.picotool
            pkgs.llvmPackages.bintools
          ];
          # crates/pico-term-vt links this.
          LIBGHOSTTY_VT = self.packages.${pkgs.stdenv.hostPlatform.system}.libghostty-vt;
        in
        {
          # Only to build the firmware, for .github/workflows/firmware.yml.
          ci = pkgs.mkShell {
            packages = [ (rustToolchain [ ]) ] ++ buildTools;
            inherit LIBGHOSTTY_VT;
          };

          default = pkgs.mkShell {
            packages = [
              (rustToolchain [ "rust-src" "rust-analyzer" "clippy" "rustfmt" "llvm-tools" ])
            ] ++ buildTools ++ [
              pkgs.probe-rs-tools

              # Build & protocol inspection utilities
              pkgs.pkg-config
              pkgs.jq
              pkgs.curl
              pkgs.websocat
            ];

            inherit LIBGHOSTTY_VT;

            CFLAGS = pkgs.lib.optionalString pkgs.stdenv.hostPlatform.isDarwin "-Wno-error=unguarded-availability -mmacosx-version-min=14.0";

            shellHook = ''
              # .githooks/pre-commit checks the format and runs clippy.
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
