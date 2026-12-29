# The web page: static files only, for any web server. The firmware is not in it.
{ lib, stdenv, runCommand, emscripten, cmake, ninja, liberation_ttf, wasm-bindgen-cli_0_2_128, rustPlatform
, libghostty-vt, picocalc-sim, resvg, tailfeather-src, tailfeatherPatches }:

let
  # The emulator, for a Web Worker (frontend/web.c in patches/picocalc-sim).
  sim = picocalc-sim.overrideAttrs (old: {
    pname = "picocalc-sim-web";
    nativeBuildInputs = [ emscripten cmake ninja ];
    buildInputs = [ ];
    configurePhase = ''
      runHook preConfigure
      export HOME=$TMPDIR EM_CACHE=$TMPDIR/em-cache
      emcmake cmake -G Ninja -B build -DCMAKE_BUILD_TYPE=Release -DCMAKE_C_FLAGS_RELEASE="-O3 -DNDEBUG" \
        -DPICOCALC_SIM_WEB=ON -DPICOCALC_SIM_SDL=OFF -DPICOCALC_SIM_FETCH_SDL=OFF \
        ${lib.escapeShellArgs (lib.filter (f: lib.hasInfix "LWIP_DIR" f || lib.hasInfix "SIM_VERSION" f) old.cmakeFlags)}
      runHook postConfigure
    '';
    buildPhase = "ninja -C build picocalc-sim-web";
    installPhase = "install -Dm644 build/picocalc-sim-web.{js,wasm} -t $out";
    dontFixup = true;
  });

  # Tailscale for the page: tailfeather's browser client with patches/tailfeather-web/*.patch and
  # without its SSH. The sources are those of the firmware's tailfeather, but not its patches.
  # CONTROL_HOST is another control server, for scripts/test-web.
  tailnet = lib.makeOverridable ({ CONTROL_HOST ? null }: rustPlatform.buildRustPackage ({
    pname = "tailfeather-web";
    version = "0-unstable-${builtins.substring 0 7 tailfeather-src.rev}";
    src = tailfeather-src;
    patches = tailfeatherPatches;
    cargoRoot = "web/client";
    buildAndTestSubdir = "web/client";
    cargoHash = "sha256-ia4EwtBZVFGq2O3xzJJ9GP2rSm5jHmEqlk1zZlxicU4=";
    nativeBuildInputs = [ wasm-bindgen-cli_0_2_128 ];
    buildPhase = ''
      cd web/client
      cargo build --offline --release --target wasm32-unknown-unknown --no-default-features
    '';
    installPhase = ''
      wasm-bindgen --target web --no-typescript --out-dir $out \
        target/wasm32-unknown-unknown/release/tailfeather_web.wasm
    '';
    doCheck = false;
    dontFixup = true;
  } // lib.optionalAttrs (CONTROL_HOST != null) { inherit CONTROL_HOST; })) { };

  chassis = rustPlatform.buildRustPackage {
    pname = "picocalc-chassis-wasm";
    version = "0.1.0";
    src = ../crates/picocalc-chassis;
    cargoLock.lockFile = ../Cargo.lock;
    postPatch = "install -m644 ${../Cargo.lock} Cargo.lock";
    PICOCALC_CHASSIS_FONT = "${liberation_ttf}/share/fonts/truetype/LiberationSans-Regular.ttf";
    CARGO_PROFILE_RELEASE_PANIC = "abort";
    buildPhase = "cargo rustc --offline --release --lib --target wasm32-unknown-unknown --crate-type cdylib";
    installPhase = "install -Dm644 target/wasm32-unknown-unknown/release/picocalc_chassis.wasm $out/chassis.wasm";
    doCheck = false;
    dontFixup = true;
  };
in
runCommand "pico-term-web" { nativeBuildInputs = [ resvg ]; passthru = { inherit sim tailnet chassis; }; } ''
  mkdir -p $out/tailnet
  cp ${./index.html} $out/index.html
  cp ${./style.css} $out/style.css
  cp ${./main.js} $out/main.js
  cp ${./device.js} $out/device.js
  cp ${./tailnet.js} $out/tailnet.js
  cp ${./sim-worker.js} $out/sim-worker.js
  cp ${./service-worker.js} $out/service-worker.js
  cp ${./manifest.webmanifest} $out/manifest.webmanifest
  cp ${./icon.svg} $out/icon.svg
  # iOS and Android take no SVG for the Home Screen.
  for size in 180 192 512; do
    resvg -w $size ${./icon.svg} $out/icon-$size.png
  done
  cp ${sim}/* ${chassis}/* $out/
  cp ${tailnet}/* $out/tailnet/

  # GitHub Pages leaves out files that Jekyll would, unless told not to use it.
  touch $out/.nojekyll
  tar xzOf ${libghostty-vt.src} libghostty-vt-${libghostty-vt.version}/LICENSE >ghostty.txt
  {
    cat ${./licenses.txt}
    for file in "pico-term:${../LICENSE}" "picocalc-sim:${picocalc-sim.src}/LICENSE" "libghostty-vt:ghostty.txt" \
      "tailfeather:${tailfeather-src}/LICENSE-MIT" "CYW43439 firmware:${./licenses/cyw43.txt}"; do
      printf '\n\n======== %s ========\n\n' "''${file%%:*}"
      cat "''${file#*:}"
    done
    cd ${../crates/pico-term-core/assets/fusion-pixel-licenses}
    for file in OFL.txt */*; do
      printf '\n\n======== Fusion Pixel Font: %s ========\n\n' "$file"
      cat "$file"
    done
    cd ${../crates/pico-term-core/assets/ime-licenses}
    for file in *; do
      printf '\n\n======== Input methods: %s ========\n\n' "$file"
      cat "$file"
    done
  } >$out/licenses.txt
''
