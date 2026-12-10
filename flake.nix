{
  description = "kettle - lightweight Steam frontend for Linux";

  inputs = {
    nixpkgs.url = "github:NixOS/nixpkgs/nixos-unstable";
    rust-overlay = {
      url = "github:oxalica/rust-overlay";
      inputs.nixpkgs.follows = "nixpkgs";
    };
    crane.url = "github:ipetkov/crane";
  };

  outputs = { self, nixpkgs, rust-overlay, crane }:
    let
      systems = [ "x86_64-linux" "aarch64-linux" ];
      forAllSystems = f: nixpkgs.lib.genAttrs systems (system:
        let
          pkgs = import nixpkgs {
            inherit system;
            overlays = [ rust-overlay.overlays.default ];
          };
        in f pkgs);

      # Libraries iced/winit/wgpu dlopen at runtime.
      runtimeLibs = pkgs: with pkgs; [
        wayland
        libxkbcommon
        vulkan-loader
        libGL
        libx11
        libxcursor
        libxi
        libxrandr
      ];

      # umu-launcher's FHS env needs i686 multilib, and Proton is x86-only,
      # so only pull it in on x86_64.
      x86Only = pkgs: pkgs.lib.optional pkgs.stdenv.hostPlatform.isx86_64 pkgs.umu-launcher;

      mkPackage = pkgs:
        let
          toolchain = pkgs.rust-bin.stable.latest.minimal;
          craneLib = (crane.mkLib pkgs).overrideToolchain toolchain;
          lib = pkgs.lib;
          # Keep Cargo sources plus recorded test fixtures.
          src = lib.cleanSourceWith {
            src = ./.;
            filter = path: type:
              (craneLib.filterCargoSources path type)
              || (lib.hasInfix "/tests/fixtures/" path);
          };
          commonArgs = {
            inherit src;
            strictDeps = true;
            pname = "kettle";
            version = "0.1.0";
          };
          cargoArtifacts = craneLib.buildDepsOnly commonArgs;
        in
        craneLib.buildPackage (commonArgs // {
          inherit cargoArtifacts;
          cargoExtraArgs = "--locked -p kettle-gui";
          nativeBuildInputs = [ pkgs.makeWrapper ];
          postInstall = ''
            wrapProgram $out/bin/kettle \
              --prefix LD_LIBRARY_PATH : ${lib.makeLibraryPath (runtimeLibs pkgs)} \
              --suffix PATH : ${lib.makeBinPath ([ pkgs.depotdownloader pkgs.xdg-utils ] ++ x86Only pkgs)} \
              --set-default MALLOC_ARENA_MAX 2
          '';
          meta.mainProgram = "kettle";
          meta.license = lib.licenses.mit;
        });
    in
    {
      packages = forAllSystems (pkgs: rec {
        kettle = mkPackage pkgs;
        default = kettle;
      });

      checks = forAllSystems (pkgs: {
        kettle = mkPackage pkgs;
      });

      devShells = forAllSystems (pkgs: {
        default = pkgs.mkShell {
          packages = [
            (pkgs.rust-bin.stable.latest.default.override {
              extensions = [ "rust-src" "rust-analyzer" "clippy" "rustfmt" ];
            })
            pkgs.pkg-config
            pkgs.depotdownloader
          ] ++ x86Only pkgs;
          LD_LIBRARY_PATH = pkgs.lib.makeLibraryPath (runtimeLibs pkgs);
        };
      });
    };
}
