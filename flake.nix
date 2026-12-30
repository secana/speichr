{
  description = "speichr, a Nix binary cache";

  inputs = {
    nixpkgs.url = "github:NixOS/nixpkgs/nixpkgs-unstable";
    flake-utils.url = "github:numtide/flake-utils";
    crane.url = "github:ipetkov/crane";
    rust-overlay = {
      url = "github:oxalica/rust-overlay";
      inputs.nixpkgs.follows = "nixpkgs";
    };
    # Only for the checks of the nix-darwin module
    nix-darwin = {
      url = "github:nix-darwin/nix-darwin/master";
      inputs.nixpkgs.follows = "nixpkgs";
    };
  };

  outputs =
    {
      self,
      nixpkgs,
      flake-utils,
      crane,
      rust-overlay,
      nix-darwin,
      ...
    }:
    flake-utils.lib.eachSystem [ "aarch64-darwin" "aarch64-linux" "x86_64-linux" ] (
      system:
      let
        pkgs = import nixpkgs {
          inherit system;
          overlays = [ (import rust-overlay) ];
        };
        inherit (pkgs) lib;

        # Node.js for the UI build and the dev shell; change the version only here
        nodejs = pkgs.nodejs_26;

        # The Linux release binaries are linked statically against musl with
        # nixpkgs' cross toolchains, one per Rust target (`devShells.linux`)
        linuxTargets = {
          x86_64-unknown-linux-musl = pkgs.pkgsCross.musl64;
          aarch64-unknown-linux-musl = pkgs.pkgsCross.aarch64-multiplatform-musl;
        };

        # Linker, C and C++ compiler and archiver of one Linux target for
        # cargo and the cc crate. Referenced by path, not added as packages:
        # the setup hooks of two cross compilers share variables, so each
        # would link the other's libraries.
        linuxEnv =
          rustTarget: cross:
          let
            cc = cross.stdenv.cc;
            tool = name: "${cc}/bin/${cc.targetPrefix}${name}";
            lower = builtins.replaceStrings [ "-" ] [ "_" ] rustTarget;
            upper = lib.toUpper lower;
          in
          {
            "CARGO_TARGET_${upper}_LINKER" = tool "cc";
            "CC_${lower}" = tool "cc";
            "CXX_${lower}" = tool "c++";
            "AR_${lower}" = tool "ar";
          };

        rustToolchain = pkgs.rust-bin.stable.latest.default.override {
          extensions = [
            "rust-src"
            "rust-analyzer"
            # `just coverage`
            "llvm-tools-preview"
          ];
          targets = builtins.attrNames linuxTargets;
        };

        craneLib = (crane.mkLib pkgs).overrideToolchain (_: rustToolchain);

        version = (builtins.fromTOML (builtins.readFile ./Cargo.toml)).workspace.package.version;

        # The UI is built with buildNpmPackage. The npm packages come from the
        # URLs and hashes of ui/package-lock.json, so an update needs no change here.
        uiAssets = pkgs.buildNpmPackage {
          pname = "speichr-ui";
          # Not the workspace version: every release would build the UI again
          version = "0.0.0";
          inherit nodejs;
          src = ./ui;

          npmDeps = pkgs.importNpmLock { npmRoot = ./ui; };
          npmConfigHook = pkgs.importNpmLock.npmConfigHook;

          installPhase = ''
            cp -r dist $out
          '';
        };

        src = craneLib.cleanCargoSource ./.;

        # The dependency builds do not depend on the workspace version, so a
        # release (a version bump) does not rebuild every dependency. The
        # version is in the `Cargo.toml` files, in `Cargo.lock` (the workspace
        # crates) and in the derivation's name: the `Cargo.toml` files lose it
        # (cargo then takes 0.0.0; the path dependencies name no version), the
        # lock file is given with the workspace crates at 0.0.0 and kept out of
        # the dependency build's source, and the name has a fixed version.
        lockText = builtins.readFile ./Cargo.lock;
        workspaceCrates = builtins.filter (p: !(p ? source)) (builtins.fromTOML lockText).package;
        lockEntry = name: version: "name = \"${name}\"\nversion = \"${version}\"\n";
        # A string, not a derivation: crane reads the lock at evaluation time
        lockWithoutVersions = builtins.replaceStrings (map (
          p: lockEntry p.name p.version
        ) workspaceCrates) (map (p: lockEntry p.name "0.0.0") workspaceCrates) lockText;
        depsDummySrc = craneLib.mkDummySrc {
          src = lib.cleanSourceWith {
            inherit src;
            filter = path: _type: baseNameOf path != "Cargo.lock";
          };
          cargoLock = builtins.toFile "Cargo.lock" lockWithoutVersions;
          cleanCargoTomlFilter =
            path:
            craneLib.filters.cargoTomlDefault path
            && !(lib.elem path [
              [
                "package"
                "version"
              ]
              [
                "workspace"
                "package"
                "version"
              ]
            ]);
        };

        commonArgs = {
          inherit src version;
          pname = "speichr";
          strictDeps = true;
          # The crates of the registry, the same for the dependency and the
          # package builds (their paths are part of the build fingerprints)
          # and for every version of the workspace
          cargoVendorDir = craneLib.vendorCargoDeps { cargoLockContents = lockWithoutVersions; };
        };

        # One dependency build per package, limited to its own crate, so the
        # agent does not compile sea-orm, sqlx and the rest of the server
        cargoArtifactsOf =
          { pname, crate }:
          craneLib.buildDepsOnly (
            commonArgs
            // {
              inherit pname;
              src = null;
              dummySrc = depsDummySrc;
              version = "0.0.0";
              cargoExtraArgs = "--locked -p ${crate}";
              # No test targets (`--all-targets`, `cargo test --no-run`): the
              # agent's tests need the server as a dev-dependency, and its
              # dependencies would be built
              cargoCheckExtraArgs = "";
              doCheck = false;
              # crane builds the dependencies from dummy sources and drops the
              # [lints] tables, so cargo would report every dependency and the
              # inherited package fields as unused; the real builds keep both
              # lints
              postPatch = ''
                printf '\n[workspace.lints.cargo]\nunused_workspace_package_fields = "allow"\n' >> Cargo.toml
                find crates -name Cargo.toml -exec sh -c \
                  'printf "\n[lints.cargo]\nunused_dependencies = \"allow\"\n" >> "$1"' _ {} \;
              '';
            }
          );

        # `dataDir` is the default of `local.data_dir` of the built binary
        mkSpeichr =
          {
            dataDir ? null,
          }:
          craneLib.buildPackage (
            commonArgs
            // {
              cargoArtifacts = cargoArtifactsOf {
                pname = "speichr";
                crate = "speichr";
              };
              pname = "speichr";
              cargoExtraArgs = "--locked -p speichr";
              doCheck = false;

              # The UI goes into the static folder that the server embeds
              preBuild = ''
                mkdir -p crates/embedded-resources/static
                cp -r ${uiAssets}/* crates/embedded-resources/static/
              '';

              meta.mainProgram = "speichr";
            }
            // lib.optionalAttrs (dataDir != null) { SPEICHR_COMPTIME__DATA_DIR = dataDir; }
          );

        speichr = lib.makeOverridable mkSpeichr { };

        # `configFile` is the default of the settings file of the built binary,
        # used when neither `-c` nor `SPEICHR_AGENT_CONFIG_FILE` names one
        mkSpeichrAgent =
          {
            configFile ? null,
          }:
          craneLib.buildPackage (
            commonArgs
            // {
              cargoArtifacts = cargoArtifactsOf {
                pname = "speichr-agent";
                crate = "speichr-agent";
              };
              pname = "speichr-agent";
              cargoExtraArgs = "--locked -p speichr-agent";
              doCheck = false;
              meta.mainProgram = "speichr-agent";
            }
            // lib.optionalAttrs (configFile != null) {
              SPEICHR_AGENT_COMPTIME__CONFIG_FILE = configFile;
            }
          );

        speichr-agent = lib.makeOverridable mkSpeichrAgent { };

        # The build the modules install: `speichr-agent` with the machine's
        # settings file as its default. Prebuild and cache this one.
        speichr-agent-module = speichr-agent.override {
          configFile = import ./packaging/nix/agent-config-path.nix;
        };

        default = pkgs.mkShell {
          packages = [
            rustToolchain
            nodejs
            pkgs.just
            pkgs.cargo-nextest
            # The release binaries (`cargo auditable build`) carry their
            # crates and versions, so scanners report their vulnerable
            # dependencies
            pkgs.cargo-auditable
            # `just coverage`; its own tests fail in the macOS build sandbox.
            # Unchanged on Linux, where the public cache has it.
            (
              if pkgs.stdenv.hostPlatform.isDarwin then
                pkgs.cargo-llvm-cov.overrideAttrs { doCheck = false; }
              else
                pkgs.cargo-llvm-cov
            )
            pkgs.ripgrep
            pkgs.jq
          ];
          # Build liblzma from the crate's source. With the one of the system
          # (Ubuntu), the binaries of this shell do not find it when they run.
          LZMA_API_STATIC = "1";
        };
      in
      {
        packages = {
          inherit
            speichr
            speichr-agent
            speichr-agent-module
            uiAssets
            ;
          default = speichr;
          # The CA bundle of the server image (`just image`),
          # the same file on every platform
          cacert = pkgs.cacert;
        };

        checks = {
          inherit speichr speichr-agent speichr-agent-module;
        }
        # Evaluation of the modules, read-only and pushing
        // import ./packaging/nix/module-checks.nix {
          inherit
            self
            nixpkgs
            nix-darwin
            pkgs
            system
            ;
        }
        # NixOS systems with the agent's module, booted by
        # `just nixos-module-test` (Linux only)
        // lib.optionalAttrs pkgs.stdenv.hostPlatform.isLinux (
          import ./packaging/nix/test-systems.nix { inherit self nixpkgs system; }
        );

        devShells = {
          inherit default;
        }
        # The default shell and the static musl toolchains, for
        # `just server-build` (scripts/linux-build.sh); only on Linux, the
        # toolchains are not built for Darwin
        // lib.optionalAttrs pkgs.stdenv.hostPlatform.isLinux {
          linux = pkgs.mkShell (
            {
              inputsFrom = [ default ];
              # `file` checks the binaries, `syft` writes their SBOMs
              packages = [
                pkgs.file
                pkgs.syft
              ];
            }
            // lib.concatMapAttrs linuxEnv linuxTargets
          );
        };
      }
    )
    // {
      # Not per system: the package defaults to the flake's `speichr-agent`
      # of the machine's system
      nixosModules.speichr-agent = import ./packaging/nix/nixos.nix self;
      darwinModules.speichr-agent = import ./packaging/nix/darwin.nix self;
    };
}
