# ffmpeg and ffprobe for Android as programs of their own (only Android's libraries are linked
# at run time), with the encoders the Render window offers. No network: Karvus only opens files.
{ pkgs, ndk, arch, api ? 29 }:
let
  arm = arch == "aarch64";
  bin = "${ndk}/toolchains/llvm/prebuilt/linux-x86_64/bin";
  target = "${arch}-linux-android";
  cc = "${bin}/${target}${toString api}-clang";
  # 16 KB pages: phones since Android 15 may have them
  ld = "-Wl,-z,max-page-size=16384";
  build = pname: from: more: pkgs.stdenvNoCC.mkDerivation ({
    name = "${pname}-${target}";
    inherit (from) src;
    nativeBuildInputs = with pkgs; [ cmake ninja meson nasm perl pkg-config gnumake python3 ];
    dontUseCmakeConfigure = true;
    dontUseMesonConfigure = true;
    dontUseNinjaBuild = true;
    dontUseNinjaInstall = true;
    dontUseNinjaCheck = true;
    dontUseMesonInstall = true;
    dontUseMesonCheck = true;
    dontStrip = true;
    dontPatchELF = true;
    enableParallelBuilding = true;
    CC = cc;
    CXX = "${cc}++";
    AR = "${bin}/llvm-ar";
    NM = "${bin}/llvm-nm";
    RANLIB = "${bin}/llvm-ranlib";
    STRIP = "${bin}/llvm-strip";
    CFLAGS = "-O3 -fPIC";
    CXXFLAGS = "-O3 -fPIC";
    LDFLAGS = ld;
  } // more);
  viaCmake = pname: from: dir: flags: deps: build pname from {
    configurePhase = ''
      # (x265 runs the compiler by hand for its assembly, without saying for what machine)
      if [ -d source/common/aarch64 ]; then sed -i 's|COMMAND ''${CMAKE_CXX_COMPILER}|COMMAND ${cc}++|' source/CMakeLists.txt; fi
      cmake -S ${dir} -B out -G Ninja -DCMAKE_TOOLCHAIN_FILE=${ndk}/build/cmake/android.toolchain.cmake \
        -DANDROID_ABI=${if arm then "arm64-v8a" else "x86_64"} -DANDROID_PLATFORM=${toString api} -DANDROID_STL=c++_static \
        -DCMAKE_BUILD_TYPE=Release -DCMAKE_INSTALL_PREFIX=$out -DCMAKE_INSTALL_LIBDIR=lib -DBUILD_SHARED_LIBS=OFF \
        -DCMAKE_POLICY_VERSION_MINIMUM=3.5 -DCMAKE_FIND_ROOT_PATH_MODE_PACKAGE=BOTH -DCMAKE_FIND_ROOT_PATH_MODE_LIBRARY=BOTH \
        -DCMAKE_FIND_ROOT_PATH_MODE_INCLUDE=BOTH -DCMAKE_PREFIX_PATH="${toString deps}" ${flags}
    '';
    buildPhase = "ninja -C out -j $NIX_BUILD_CORES";
    # (x265 lists the compiler's own libraries in a way that only some linkers read; there is no librt)
    installPhase = "ninja -C out install; find $out -name x265.pc -exec sed -i 's/^Libs.private:.*/Libs.private: -lm -ldl/' {} +";
  };
  x264 = build "x264" pkgs.x264 {
    preConfigure = "unset AS; patchShebangs .";
    configurePhase = ''
      runHook preConfigure
      ./configure --prefix=$out --host=${arch}-linux --cross-prefix=${bin}/llvm- --enable-static --enable-pic --disable-cli --extra-ldflags="${ld}"
    '';
  };
  lame = build "lame" pkgs.lame {
    configurePhase = "./configure --prefix=$out --host=${arch}-linux-gnu --disable-shared --enable-static --with-pic --disable-frontend --disable-gtktest --disable-decoder";
  };
  opus = viaCmake "opus" pkgs.libopus "." "-DOPUS_BUILD_PROGRAMS=OFF -DOPUS_BUILD_TESTING=OFF" [ ];
  ogg = viaCmake "ogg" pkgs.libogg "." "-DINSTALL_DOCS=OFF -DBUILD_TESTING=OFF" [ ];
  vorbis = viaCmake "vorbis" pkgs.libvorbis "." "" [ ogg ];
  x265 = viaCmake "x265" pkgs.x265 "source" "-DENABLE_SHARED=OFF -DENABLE_CLI=OFF -DENABLE_PIC=ON" [ ];
  vpx = build "vpx" pkgs.libvpx {
    # (its configure asks readelf whether nasm works)
    preConfigure = "mkdir -p tools-here; ln -s ${bin}/llvm-readelf tools-here/readelf; export PATH=$PWD/tools-here:$PATH";
    LD = cc;
    AS = if arm then cc else "nasm";
    configurePhase = ''
      runHook preConfigure
      patchShebangs .
      ./configure --prefix=$out --target=${if arm then "arm64" else "x86_64"}-android-gcc --enable-pic --disable-examples --disable-tools --disable-docs --disable-unit-tests \
        --enable-vp9-highbitdepth --disable-vp8 --enable-static --disable-shared ${if arm then "--enable-runtime-cpu-detect" else "--as=nasm"}
    '';
  };
  dav1d = build "dav1d" pkgs.dav1d {
    configurePhase = ''
      patchShebangs .
      cat > cross.txt <<END
      [binaries]
      c = '${cc}'
      ar = '${bin}/llvm-ar'
      strip = '${bin}/llvm-strip'
      nasm = 'nasm'
      [host_machine]
      system = 'android'
      cpu_family = '${arch}'
      cpu = '${arch}'
      endian = 'little'
      END
      unset CC CXX AR
      meson setup out --cross-file cross.txt --prefix=$out --libdir=lib --buildtype=release --default-library=static -Denable_tools=false -Denable_tests=false
    '';
    buildPhase = "ninja -C out";
    installPhase = "ninja -C out install";
  };
  libs = [ x264 lame opus ogg vorbis x265 vpx dav1d ];
in build "ffmpeg" pkgs.ffmpeg {
  configurePhase = ''
    patchShebangs .
    export PKG_CONFIG_PATH=${pkgs.lib.concatMapStringsSep ":" (l: "${l}/lib/pkgconfig") libs}
    # (Android's threads and C++ library are asked for under other names)
    ./configure --prefix=$out --target-os=android --arch=${arch} --enable-cross-compile \
      --cc=$CC --cxx=$CXX --ld=$CXX --ar=$AR --nm=$NM --ranlib=$RANLIB --strip=$STRIP --host-cc=${pkgs.stdenv.cc}/bin/cc --pkg-config=pkg-config --pkg-config-flags=--static \
      --extra-cflags="-O3 ${toString (map (l: "-I${l}/include") libs)}" \
      --extra-ldflags="${ld} -static-libstdc++ ${toString (map (l: "-L${l}/lib") libs)}" --extra-libs="-lm" \
      --enable-gpl --enable-version3 --enable-pic --enable-static --disable-shared --disable-doc --disable-debug --disable-ffplay --disable-network \
      --disable-indevs --disable-outdevs --enable-indev=lavfi --enable-zlib \
      --enable-libx264 --enable-libx265 --enable-libmp3lame --enable-libopus --enable-libvorbis --enable-libvpx --enable-libdav1d --enable-jni --enable-mediacodec \
      || { tail -40 ffbuild/config.log; exit 1; }
  '';
  # Android only starts programs that are packed as libraries: hence the names
  installPhase = ''
    mkdir -p $out
    $STRIP -o $out/libffmpeg.so ffmpeg
    $STRIP -o $out/libffprobe.so ffprobe
  '';
}
