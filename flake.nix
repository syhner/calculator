{
  description = "SH7305 (fx-9860GII) calculator emulator and simulator";

  inputs = {
    nixpkgs.url = "github:NixOS/nixpkgs/nixpkgs-unstable";
    rust-overlay = {
      url = "github:oxalica/rust-overlay";
      inputs.nixpkgs.follows = "nixpkgs";
    };
  };

  outputs = { self, nixpkgs, rust-overlay }:
    let
      systems = [ "aarch64-darwin" "x86_64-darwin" "x86_64-linux" "aarch64-linux" ];
      forAllSystems = f: nixpkgs.lib.genAttrs systems (system:
        let
          pkgs = import nixpkgs {
            inherit system;
            overlays = [ (import rust-overlay) ];
          };
        in f pkgs
      );
    in
    {
      devShells = forAllSystems (pkgs:
        let
          rustToolchain = pkgs.rust-bin.stable.latest.default.override {
            extensions = [ "rust-src" "rust-analyzer" "clippy" "rustfmt" ];
            targets = [ "wasm32-unknown-unknown" ];
          };

          kaniToolchain = pkgs.rust-bin.nightly."2026-08-21".default.override {
            extensions = [ "llvm-tools" "rustc-dev" "rust-src" ];
          };

          kaniSpec = {
            "aarch64-darwin" = {
              target = "aarch64-apple-darwin";
              hash = "sha256-pdOaXV50glOlU6pi8pXGw5coeSeijl4yaR1/8u2gw5g=";
            };
            "x86_64-darwin" = {
              target = "x86_64-apple-darwin";
              hash = "sha256-sTZ/aUwTUKvK4TNwH3izvj/W6b62ZoGiLqC8rAzDSAg=";
            };
            "x86_64-linux" = {
              target = "x86_64-unknown-linux-gnu";
              hash = "sha256-MuK0hNc+3gu/ZKLPCHnEJZQiSX2K7E7mfUSN6a54Q9M=";
            };
            "aarch64-linux" = {
              target = "aarch64-unknown-linux-gnu";
              hash = "sha256-AELSaIvxVQJw3vSnnJaq7qE4YxgYy0q1SAEg8tUalCw=";
            };
          }.${pkgs.stdenv.hostPlatform.system};

          kani = pkgs.stdenv.mkDerivation rec {
            pname = "kani";
            version = "0.68.0";

            src = pkgs.fetchurl {
              url = "https://github.com/model-checking/kani/releases/download/kani-${version}/kani-${version}-${kaniSpec.target}.tar.gz";
              hash = kaniSpec.hash;
            };

            nativeBuildInputs = pkgs.lib.optionals pkgs.stdenv.hostPlatform.isLinux [
              pkgs.autoPatchelfHook
            ];

            buildInputs = pkgs.lib.optionals pkgs.stdenv.hostPlatform.isLinux [
              pkgs.stdenv.cc.cc.lib
              pkgs.zlib
            ];

            dontConfigure = true;
            dontBuild = true;
            dontStrip = true;

            installPhase = ''
              runHook preInstall
              mkdir -p $out/share/kani $out/bin
              cp -r . $out/share/kani/
              ln -s ${kaniToolchain} $out/share/kani/toolchain
              ln -s ${pkgs.stdenv.cc}/bin/cc $out/share/kani/bin/gcc

              cat > $out/bin/cargo-kani <<EOF
              #!${pkgs.runtimeShell}
              export PATH="$out/share/kani/bin:\$PATH"
              exec -a cargo-kani "$out/share/kani/bin/kani-driver" "\$@"
              EOF
              chmod +x $out/bin/cargo-kani

              cat > $out/bin/kani <<EOF
              #!${pkgs.runtimeShell}
              export PATH="$out/share/kani/bin:\$PATH"
              exec -a kani "$out/share/kani/bin/kani-driver" "\$@"
              EOF
              chmod +x $out/bin/kani
              runHook postInstall
            '';
          };

          cahute = pkgs.stdenv.mkDerivation rec {
            pname = "cahute";
            version = "0.8";

            src = pkgs.fetchurl {
              url = "https://ftp.cahute.org/releases/cahute-${version}.tar.gz";
              sha256 = "df75fc1d487972bb52d65260ea3ffbb0c1c1c7938699989a9a57d444864194dc";
            };

            nativeBuildInputs = [
              pkgs.cmake
              pkgs.pkg-config
              pkgs.python3
            ];

            buildInputs = [
              pkgs.libusb1
            ];

            cmakeFlags = [
              "-DCAHUTE_SDL=OFF"
            ];
          };

          sh3eb-binutils = pkgs.stdenv.mkDerivation {
            pname = "sh3eb-elf-binutils";
            version = pkgs.binutils-unwrapped.version;
            src = pkgs.binutils-unwrapped.src;

            nativeBuildInputs = [
              pkgs.bison
              pkgs.flex
              pkgs.texinfo
            ];

            buildInputs = [
              pkgs.zlib
            ];

            configureFlags = [
              "--target=sh3eb-elf"
              "--disable-nls"
              "--disable-werror"
              "--disable-gdb"
              "--disable-sim"
              "--with-sysroot=no"
            ];

            enableParallelBuilding = true;
          };

          sh3eb-gcc = pkgs.stdenv.mkDerivation {
            pname = "sh3eb-elf-gcc";
            version = pkgs.gcc-unwrapped.version;
            src = pkgs.gcc-unwrapped.src;

            hardeningDisable = [ "format" ];

            nativeBuildInputs = [
              sh3eb-binutils
              pkgs.bison
              pkgs.flex
              pkgs.texinfo
            ];

            buildInputs = [
              pkgs.gmp
              pkgs.mpfr
              pkgs.libmpc
              pkgs.zlib
            ];

            configurePhase = ''
              runHook preConfigure
              mkdir -p build && cd build
              ../configure \
                --prefix=$out \
                --target=sh3eb-elf \
                --enable-languages=c \
                --with-multilib-list=m3,m4-nofpu \
                --without-headers \
                --disable-nls \
                --disable-shared \
                --disable-threads \
                --disable-libssp \
                --disable-libquadmath \
                --disable-libgomp \
                --disable-libatomic \
                --disable-decimal-float \
                --disable-libstdcxx \
                --disable-werror
              runHook postConfigure
            '';

            buildPhase = ''
              runHook preBuild
              make -j$NIX_BUILD_CORES all-gcc
              # Upstream libgcc/config/sh/t-sh has a parallel race on libgcc_tm.h
              make -j1 all-target-libgcc
              runHook postBuild
            '';

            installPhase = ''
              runHook preInstall
              make install-gcc install-target-libgcc
              runHook postInstall
            '';
          };

          sh3eb-toolchain = pkgs.symlinkJoin {
            name = "sh3eb-elf-toolchain";
            dontStrip = true;
            paths = [
              sh3eb-binutils
              sh3eb-gcc
            ];
            nativeBuildInputs = [ pkgs.makeWrapper pkgs.python3 ];
            postBuild = ''
              # macOS fixupPhase strip/ranlib corrupts GNU ELF archive indices and long-name
              # tables in libgcc.a. Extract every intact ELF object member and rebuild clean
              # ELF archives with sh3eb-elf-ar.
              for a in $(find "${sh3eb-gcc}/lib/gcc" -name '*.a'); do
                rel="''${a#${sh3eb-gcc}/}"
                dest="$out/$rel"
                rm -f "$dest"
                mkdir -p "$(dirname "$dest")"
                tmpdir="$(mktemp -d)"
                python3 - "$a" "$tmpdir" <<'PYEOF'
import os, sys
raw = open(sys.argv[1], "rb").read()
out_dir = sys.argv[2]
assert raw[:8] == b"!<arch>\n"
pos = 8
idx = 0
while pos + 60 <= len(raw):
    hdr = raw[pos:pos + 60]
    size = int(hdr[48:58].strip())
    data = raw[pos + 60:pos + 60 + size]
    name = hdr[0:16].decode("latin1").strip()
    if name.startswith("#1/"):
        nlen = int(name[3:])
        data = data[nlen:]
    if data[:4] == b"\x7fELF":
        with open(os.path.join(out_dir, f"m{idx:04d}.o"), "wb") as f:
            f.write(data)
        idx += 1
    pos += 60 + size + (size & 1)
PYEOF
                if ls "$tmpdir"/*.o >/dev/null 2>&1; then
                  "${sh3eb-binutils}/bin/sh3eb-elf-ar" rcs "$dest" "$tmpdir"/*.o
                else
                  cp "$a" "$dest"
                fi
                rm -rf "$tmpdir"
              done
              rm "$out/bin/sh3eb-elf-gcc"
              makeWrapper "${sh3eb-gcc}/bin/sh3eb-elf-gcc" "$out/bin/sh3eb-elf-gcc" \
                --add-flags "-B${sh3eb-binutils}/sh3eb-elf/bin" \
                --add-flags "-B$out/lib/gcc/sh3eb-elf/${pkgs.gcc-unwrapped.version}"
            '';
          };
        in
        {
          default = pkgs.mkShell {
            packages = [
              rustToolchain
              pkgs.wasm-bindgen-cli
              pkgs.binaryen
              pkgs.nodejs_22
              pkgs.pnpm
              pkgs.python3
              pkgs.pkg-config
              pkgs.libusb1
              cahute
              kani
              sh3eb-toolchain
            ];
          };
        }
      );
    };
}
