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
            ];
          };
        }
      );
    };
}
