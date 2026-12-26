# The Linux of the demo, for v86: a small kernel and an initramfs with everything else.
{ lib, stdenv, linux_6_12, pkgsi686Linux, flex, bison, bc, perl, elfutils, openssl, cpio, xz, patchelf, fakeroot }:

let
  user = pkgsi686Linux;
  busybox = user.busybox.override {
    extraConfig = ''
      CONFIG_UNICODE_SUPPORT y
      CONFIG_UNICODE_USING_LOCALE y
      CONFIG_LAST_SUPPORTED_WCHAR 0
      CONFIG_UNICODE_WIDE_WCHARS y
      CONFIG_UNICODE_COMBINING_WCHARS n
    '';
  };
  htop = user.htop.override { systemdSupport = false; sensorsSupport = false; };
  programs = {
    bash = "${user.bashInteractive}/bin/bash";
    htop = "${htop}/bin/htop";
    less = "${user.less}/bin/less";
    lua = "${user.lua5_4}/bin/lua";
    vim = "${user.vim}/bin/vim";
  };

  sourceUrl = src: lib.replaceStrings [ "mirror://gnu/" "mirror://kernel/" ] [ "https://ftp.gnu.org/gnu/" "https://cdn.kernel.org/pub/" ]
    (lib.head (lib.filter (url: url != "") ([ (src.url or "") ] ++ (src.urls or [ ])) ++ [ "in nixpkgs" ]));

  kernel = stdenv.mkDerivation {
    pname = "pico-term-demo-kernel";
    inherit (linux_6_12) version src;
    nativeBuildInputs = [ flex bison bc perl elfutils openssl xz ];
    hardeningDisable = [ "all" ];
    postPatch = "patchShebangs scripts";
    configurePhase = ''
      runHook preConfigure
      export KBUILD_BUILD_USER=pico-term KBUILD_BUILD_HOST=nix KBUILD_BUILD_TIMESTAMP=@0
      make ARCH=i386 tinyconfig
      scripts/kconfig/merge_config.sh -m .config ${./kernel.config}
      make ARCH=i386 olddefconfig
      # An option that did not take is one that needs another.
      grep -E '^CONFIG_[A-Z0-9_]+=y' ${./kernel.config} | while read -r option; do
        grep -qx "$option" .config || { echo "Missing: $option"; exit 1; }
      done
      runHook postConfigure
    '';
    buildPhase = "make ARCH=i386 -j$NIX_BUILD_CORES bzImage";
    installPhase = ''
      install -Dm644 arch/x86/boot/bzImage $out/bzImage
      install -m644 .config $out/config
    '';
    dontFixup = true;
  };
in
stdenv.mkDerivation {
  name = "pico-term-demo-linux";
  nativeBuildInputs = [ cpio xz patchelf fakeroot ];
  dontUnpack = true;
  passthru = {
    inherit kernel busybox;
    sources = map (p: "${p.pname} ${p.version}: ${sourceUrl p.src}")
      [ kernel busybox user.bashInteractive htop user.less user.lua5_4 user.vim user.ncurses user.readline user.glibc ];
  };
  buildPhase = ''
    runHook preBuild
    mkdir -p root/{bin,lib,etc,proc,sys,dev,tmp,run,root,usr}
    ln -s ../bin root/usr/bin

    # A program and the libraries it needs, at the paths it looks for them.
    add() {
      local file=$1 lib dir found
      [ -e "root$file" ] && return
      install -D "$file" "root$file"
      chmod u+w "root$file"
      dir=$(patchelf --print-interpreter "$file" 2>/dev/null) && add "$dir"
      for lib in $(patchelf --print-needed "$file"); do
        found=
        for dir in $(patchelf --print-rpath "$file" | tr : ' ') ${user.glibc}/lib; do
          if [ -e "$dir/$lib" ]; then add "$dir/$lib"; found=1; break; fi
        done
        [ "$found" ] || { echo "$file needs $lib"; exit 1; }
      done
    }
    add ${busybox}/bin/busybox
    for name in $(ls ${busybox}/bin); do ln -s ${busybox}/bin/busybox root/bin/$name; done
    ${lib.concatStrings (lib.mapAttrsToList (name: path: ''
      add $(readlink -f ${path})
      ln -sf $(readlink -f ${path}) root/bin/${name}
    '') programs)}

    for entry in x/xterm-256color x/xterm v/vt100 l/linux d/dumb; do
      install -Dm644 ${user.ncurses}/share/terminfo/$entry root/etc/terminfo/$entry
    done

    # Without it, bash takes the bytes of Chinese text for Meta keys.
    mkdir -p root${user.glibc}/lib/locale
    cp -r ${user.glibc}/lib/locale/C.utf8 root${user.glibc}/lib/locale/

    # Enough of vim's runtime files for its defaults and some highlighting.
    vim=$(echo ${user.vim}/share/vim/vim[0-9]*)
    mkdir -p root$vim/syntax
    cp $vim/{defaults,filetype,ftplugin,ftplugof,indent,indoff,ftoff,scripts}.vim root$vim/ || true
    cp -r $vim/autoload $vim/colors root$vim/
    cp $vim/syntax/{syntax,synload,syncolor,nosyntax,sh,bash,lua,markdown,html,css,javascript,vb,xml,c,cpp,python,vim,conf,help,yaml,json,diff,rust}.vim root$vim/syntax/ || true

    echo 'root:x:0:0:root:/root:/bin/bash' >root/etc/passwd
    echo 'root:x:0:' >root/etc/group
    echo '127.0.0.1 localhost picocalc' >root/etc/hosts
    cp ${./init} root/init
    cp ${./ctl.sh} root/lib/ctl.sh
    cp ${./session.sh} root/lib/session.sh
    cp ${./scene.lua} root/lib/scene.lua
    ${programs.lua} ${./donut.lua} ${./scene.lua} >root/lib/donut-frames.lua
    cp -r ${./root}/. root/root/
    # There is no turning this computer back on.
    for name in reboot poweroff halt; do
      rm -f root/bin/$name
      printf '#!/bin/sh\necho "Reload the page for a new computer."\n' >root/bin/$name
    done
    chmod -R u+w root/root
    for file in ${./bin}/*; do install -m755 $file root/bin/; done
    chmod 755 root/init root/bin/{reboot,poweroff,halt}

    (cd root && find . | LC_ALL=C sort | cpio --reproducible -R 0:0 -o -H newc) >initrd
    xz --check=crc32 --x86 --lzma2=preset=9e,dict=32MiB initrd
    runHook postBuild
  '';
  installPhase = ''
    install -Dm644 ${kernel}/bzImage $out/bzImage
    install -m644 initrd.xz $out/initrd.xz
    du -sh root
  '';
  dontFixup = true;
}
