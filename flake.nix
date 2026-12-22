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
        in
        {
          default = pkgs.mkShell {
            packages = [
              rustToolchain
              pkgs.wasm-bindgen-cli
              pkgs.binaryen
              pkgs.nodejs_22
              pkgs.pkg-config
              pkgs.libusb1
              cahute
              kani
            ];
          };
        }
      );
    };
}
