{
  description = "Leanwake: find the slowest proofs in Lake projects";
  inputs = {
    nixpkgs.url = "github:NixOS/nixpkgs/nixpkgs-unstable";
    leanfran.url = "github:conao3/lean-leanfran";
    leanfran.inputs.nixpkgs.follows = "nixpkgs";
    leankeel = {
      url = "github:conao3/rust-leankeel";
      inputs.nixpkgs.follows = "nixpkgs";
      inputs.leanfran.follows = "leanfran";
    };
    crane.url = "github:ipetkov/crane";
    flake-parts.url = "github:hercules-ci/flake-parts";
    treefmt-nix = {
      url = "github:numtide/treefmt-nix";
      inputs.nixpkgs.follows = "nixpkgs";
    };
  };
  outputs =
    inputs:
    inputs.flake-parts.lib.mkFlake { inherit inputs; } {
      imports = [ inputs.treefmt-nix.flakeModule ];
      systems = [
        "x86_64-linux"
        "aarch64-darwin"
      ];
      perSystem =
        {
          config,
          pkgs,
          system,
          ...
        }:
        let
          version = (builtins.fromTOML (builtins.readFile ./Cargo.toml)).package.version;
          lean =
            assert pkgs.lib.assertMsg (
              pkgs.lean4.version == "4.35.0"
            ) "Leanwake requires nixpkgs Lean 4.35.0; update the lock file deliberately";
            pkgs.lean4;
          adapter = pkgs.stdenv.mkDerivation {
            pname = "leanwake-adapter";
            inherit version;
            src = pkgs.lib.fileset.toSource {
              root = ./native;
              fileset = pkgs.lib.fileset.unions [
                ./native/Main.lean
                ./native/Makefile
                ./native/Project.lean
                ./native/Sha256.lean
                ./native/lake-manifest.json
                ./native/lakefile.toml
                ./native/lean-toolchain
              ];
            };
            nativeBuildInputs = [
              lean
              pkgs.makeWrapper
            ];
            dontStrip = pkgs.stdenv.hostPlatform.isDarwin;
            buildPhase = ''
              lake build
            ''
            + pkgs.lib.optionalString pkgs.stdenv.hostPlatform.isDarwin ''
              $CC -o .lake/build/bin/leanwake-adapter \
                .lake/build/ir/Main.c.o.export \
                .lake/build/ir/Sha256.c.o.export \
                -L${lean}/lib/lean \
                -Wl,-rpath,${lean}/lib/lean \
                -Wl,-export_dynamic \
                -lleanshared -lleanshared_2 -lleanshared_1 -lInit_shared \
                -lc++
              $CC -o .lake/build/bin/leanwake-project \
                .lake/build/ir/Project.c.o.export \
                -L${lean}/lib/lean \
                -Wl,-rpath,${lean}/lib/lean \
                -Wl,-export_dynamic \
                -lLake_shared -lleanshared -lleanshared_2 -lleanshared_1 -lInit_shared \
                -lc++
            '';
            installPhase = ''
              install -Dm755 .lake/build/bin/leanwake-adapter $out/bin/leanwake-adapter
              install -Dm755 .lake/build/bin/leanwake-project $out/bin/leanwake-project
              wrapProgram $out/bin/leanwake-project --set LEAN_SYSROOT ${lean}
              wrapProgram $out/bin/leanwake-adapter --set LEAN_SYSROOT ${lean}
            '';
          };
          craneLib = inputs.crane.mkLib pkgs;
          commonArgs = {
            pname = "leanwake";
            inherit version;
            src = pkgs.lib.fileset.toSource {
              root = ./.;
              fileset = pkgs.lib.fileset.unions [
                ./Cargo.toml
                ./Cargo.lock
                ./README.md
                ./build.rs
                ./leanfran.manifest.json
                ./.leanfran/.gitignore
                ./.leanfran/rust/cache
                ./native/Sha256.lean
                ./src
                ./tests
                ./tools/check-package.py
              ];
            };
            strictDeps = true;
            cargoExtraArgs = "--locked";
            LEANFRAN_OFFLINE = "1";
          };
          cargoArtifacts = craneLib.buildDepsOnly commonArgs;
        in
        {
          packages.adapter = adapter;
          packages.default = craneLib.buildPackage (
            commonArgs
            // {
              inherit cargoArtifacts;
              nativeBuildInputs = [ pkgs.makeWrapper ];
              nativeCheckInputs = [
                lean
                pkgs.python3
              ];
              LEANWAKE_ADAPTER = "${adapter}/bin/leanwake-adapter";
              LEAN_SYSROOT = "${lean}";
              cargoTestExtraArgs = "-- --test-threads=$((NIX_BUILD_CORES < 4 ? NIX_BUILD_CORES : 4))";
              postInstall = ''
                wrapProgram $out/bin/leanwake --set LEANWAKE_ADAPTER ${adapter}/bin/leanwake-adapter --set LEAN_SYSROOT ${lean} --prefix PATH : ${pkgs.lib.makeBinPath [ lean ]} --suffix PATH : ${
                  pkgs.lib.makeBinPath [
                    pkgs.stdenv.cc
                    pkgs.git
                  ]
                }
              '';
              doInstallCheck = true;
              nativeInstallCheckInputs = [
                pkgs.python3
                pkgs.git
              ];
              installCheckPhase = ''
                python3 tools/check-package.py "$out/bin/leanwake"
              '';
              meta = {
                description = "Find the slowest proofs in Lean 4.35.0 Lake projects and compare elaboration profiles";
                mainProgram = "leanwake";
                license = pkgs.lib.licenses.asl20;
              };
            }
          );
          devShells.default = pkgs.mkShell {
            packages = [
              inputs.leanfran.packages.${system}.leanfran
              inputs.leanfran.packages.${system}.cargo-leanfran
              (inputs.leankeel.packages.${system}.default.overrideAttrs { doCheck = false; })
              pkgs.cargo
              pkgs.rustc
              pkgs.rustfmt
              pkgs.clippy
              pkgs.rust-analyzer
              lean
              pkgs.gnumake
              pkgs.python3
              pkgs.ruff
            ];
            LEAN_SYSROOT = "${lean}";
            LEANFRAN_CLI = "${inputs.leanfran.packages.${system}.leanfran}/bin/leanfran";
            shellHook = ''export LEANWAKE_ADAPTER="$PWD/native/.lake/build/bin/leanwake-adapter"'';
          };
          treefmt.flakeFormatter = false;
          formatter = pkgs.writeShellApplication {
            name = "format-tracked";
            runtimeInputs = [
              pkgs.git
              pkgs.findutils
            ];
            text = ''
              cd "$(git rev-parse --show-toplevel)"
              git ls-files --cached -z | xargs -0 -r ${config.treefmt.build.wrapper}/bin/treefmt "$@"
            '';
          };
          treefmt.programs.nixfmt.enable = true;
          treefmt.programs.rustfmt.enable = true;
          treefmt.programs.ruff-check.enable = true;
          treefmt.programs.ruff-format.enable = true;
        };
    };
}
