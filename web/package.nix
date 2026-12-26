# The demo page: static files only, for any web server. The firmware is not in it.
{ lib, stdenv, fetchurl, fetchFromGitHub, callPackage, runCommand, emscripten, cmake, ninja, liberation_ttf
, rustPlatform, libghostty-vt, picocalc-sim }:

let
  linux = callPackage ./linux/image.nix { };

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

  vt = libghostty-vt.overrideAttrs {
    pname = "libghostty-vt-wasm";
    buildPhase = ''
      export ZIG_GLOBAL_CACHE_DIR="$TMPDIR/zig-cache"
      zig build --system "$deps" --prefix "$PWD/zig-out" -Dsimd=false -Dtarget=wasm32-freestanding -Doptimize=ReleaseSmall
    '';
    installPhase = "install -Dm644 zig-out/bin/ghostty-vt.wasm -t $out";
  };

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

  v86 = fetchurl {
    url = "https://registry.npmjs.org/v86/-/v86-0.5.524.tgz";
    hash = "sha256-suxB+TPVQONq7MvH8uhJ5NTZRAbAQQjeICyQzLkw6b4=";
  };
  bios = name: hash: fetchurl {
    url = "https://raw.githubusercontent.com/copy/v86/3b34a0f18bc999e4e846fbc8786d0aa1e16adf02/bios/${name}";
    inherit hash;
  };

  # A card with the demo's server on it. The emulated access point lets any name and password join.
  config = builtins.toJSON {
    wifi_ssid = "PicoCalc-Sim";
    wifi_pass = "picocalc";
    servers = [{ alias = "Demo"; host = "ws://10.0.2.2:7297"; user = ""; pass = ""; kind = "rex"; }];
    active_server = 0;
  };
in
runCommand "pico-term-web" { passthru = { inherit linux sim vt chassis; }; } ''
  mkdir -p $out card/PICOTERM v86
  cp ${./index.html} $out/index.html
  cp ${./main.js} $out/main.js
  cp ${./sim-worker.js} $out/sim-worker.js
  cp ${./server-worker.js} $out/server-worker.js
  cp ${./demo-server.js} $out/demo-server.js
  cp ${./vt.js} $out/vt.js
  cp ${sim}/* ${vt}/* ${chassis}/* ${linux}/* $out/
  tar xzf ${v86} -C v86 --strip-components=1
  tar xzOf ${libghostty-vt.src} libghostty-vt-${libghostty-vt.version}/LICENSE >ghostty.txt
  cp v86/build/{libv86.js,v86.wasm} $out/
  # As many terminals as TTYS in server-worker.js, and room for the messages that set them up:
  # when some are lost, the terminals get mixed up.
  substituteInPlace $out/libv86.js \
    --replace-fail "this.cols=80;this.ports=4;" "this.cols=80;this.ports=8;" \
    --replace-fail "{size_supported:16,notify_offset:2}" "{size_supported:64,notify_offset:2}"
  cp ${bios "seabios.bin" "sha256-c+PzWRAuOpmCw1/OmOt80I8YMDrH8bpuv75s3BwkTZg="} $out/seabios.bin
  cp ${bios "vgabios.bin" "sha256-pLwNgMw8oCjHPa+o/uOWuNBUzofr2Kv70xsGtDdgeIA="} $out/vgabios.bin

  echo ${lib.escapeShellArg config} >card/PICOTERM/CONFIG.JSN
  ${picocalc-sim}/bin/picocalc-sim-mkcard card.img -s 64 card
  gzip -9nc card.img >$out/card.img.gz

  # GitHub Pages leaves out files that Jekyll would, unless told not to use it.
  touch $out/.nojekyll
  {
    cat ${./licenses.txt}
    echo
    echo "Sources of the Linux image, built by web/linux/image.nix with the patches of nixpkgs:"
    printf '  %s\n' ${lib.escapeShellArgs linux.sources}
    for file in "pico-term:${../LICENSE}" "v86:v86/LICENSE" "picocalc-sim:${picocalc-sim.src}/LICENSE" \
      "libghostty-vt:ghostty.txt" "CYW43439 firmware:${./licenses/cyw43.txt}"; do
      printf '\n\n======== %s ========\n\n' "''${file%%:*}"
      cat "''${file#*:}"
    done
    cd ${../crates/pico-term-core/assets/fusion-pixel-licenses}
    for file in OFL.txt */*; do
      printf '\n\n======== Fusion Pixel Font: %s ========\n\n' "$file"
      cat "$file"
    done
  } >$out/licenses.txt
''
