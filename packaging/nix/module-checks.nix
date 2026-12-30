# Flake checks of the speichr-agent modules. They evaluate the modules in a
# NixOS and a nix-darwin system, as a read-only machine and as a pushing one,
# and fail the evaluation when the result is wrong: so a check needs no build
# of the system and runs on every platform (the system of the other platform
# is only evaluated). `nixos-module-test` (test-systems.nix) boots the pushing
# NixOS system in a container.
{
  self,
  nixpkgs,
  nix-darwin,
  pkgs,
  system,
}:
let
  inherit (nixpkgs) lib;

  serverUrl = "https://cache.example.org";
  publicKey = "speichr-1:AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA=";
  tokenFile = "/run/secrets/speichr-token";
  nixosKey = "cache.nixos.org-1:6NCHdD59X431o0gWypbMrAURkbJ16ZPMQFGspcDShjY=";

  readOnly = {
    enable = true;
    inherit serverUrl publicKey;
    upload.enable = false;
  };
  pushing = {
    enable = true;
    inherit serverUrl publicKey;
    upload = {
      inherit tokenFile;
      parallelism = 2;
      # Wins over the option
      extraSettings = {
        batch_size = 100;
        parallelism = 3;
      };
    };
  };

  netrcFile = "/run/secrets/rendered/speichr-netrc";

  # `extra` is a module of the system around the agent's options
  nixosSystem =
    agent: extra:
    nixpkgs.lib.nixosSystem {
      # Only evaluated: a Mac checks the Linux system for its own architecture
      system = if pkgs.stdenv.hostPlatform.isLinux then system else "aarch64-linux";
      modules = [
        self.nixosModules.speichr-agent
        {
          boot.isContainer = true;
          system.stateVersion = "26.05";
          services.speichr-agent = agent;
        }
        extra
      ];
    };

  darwinSystem =
    agent: extra:
    nix-darwin.lib.darwinSystem {
      system = "aarch64-darwin";
      modules = [
        self.darwinModules.speichr-agent
        {
          system.stateVersion = 6;
          system.primaryUser = "test";
          services.speichr-agent = agent;
        }
        extra
      ];
    };

  failed = config: lib.filter (a: !a.assertion) config.assertions;

  # What both platforms promise, read-only or pushing
  commonChecks =
    name: config: upload:
    let
      settings = config.nix.settings;
      hook = settings.post-build-hook or null;
    in
    [
      {
        ok =
          lib.take 2 settings.substituters == [
            serverUrl
            "https://cache.nixos.org/"
          ];
        what = "${name}: the speichr server is the first substituter, cache.nixos.org the second: ${builtins.toJSON settings.substituters}";
      }
      {
        ok = lib.all (key: lib.elem key settings.trusted-public-keys) [
          publicKey
          nixosKey
        ];
        what = "${name}: the keys of the server and of cache.nixos.org are trusted: ${builtins.toJSON settings.trusted-public-keys}";
      }
      {
        ok =
          config.services.speichr-agent.package.SPEICHR_AGENT_COMPTIME__CONFIG_FILE
          == import ./agent-config-path.nix;
        what = "${name}: the agent package has /etc/speichr-agent/config.toml as its default settings file";
      }
      {
        ok =
          let
            package = config.services.speichr-agent.package;
          in
          package.outPath == self.packages.${package.system}.speichr-agent-module.outPath;
        what = "${name}: the default agent package is the flake's speichr-agent-module, the build to prebuild and cache";
      }
      {
        ok = failed config == [ ];
        what = "${name}: no assertion fails: ${builtins.toJSON (map (a: a.message) (failed config))}";
      }
      {
        ok = if upload then lib.hasPrefix "/nix/store/" hook else hook == null;
        what = "${name}: the post-build hook is set exactly with upload: ${builtins.toJSON hook}";
      }
    ];

  # `netrcFile` sets Nix' `netrc-file`, and only then
  netrcChecks =
    name: build: agent: config:
    let
      settings = (build (agent // { inherit netrcFile; }) { }).config.nix.settings;
      without = config.nix.settings;
    in
    [
      {
        ok = settings.netrc-file or null == netrcFile;
        what = "${name}: netrcFile is the netrc-file of Nix: ${
          builtins.toJSON (settings.netrc-file or null)
        }";
      }
      {
        ok = !(without ? netrc-file);
        what = "${name}: without netrcFile there is no netrc-file";
      }
    ];

  nixosChecks =
    let
      readOnlyConfig = (nixosSystem readOnly { }).config;
      pushingConfig = (nixosSystem pushing { }).config;
      service = pushingConfig.systemd.services.speichr-agent;
      socket = pushingConfig.systemd.sockets.speichr-agent;
      inherit (pushingConfig.services.speichr-agent.internal) settings;
    in
    commonChecks "nixos read-only" readOnlyConfig false
    ++ commonChecks "nixos pushing" pushingConfig true
    ++ netrcChecks "nixos read-only" nixosSystem readOnly readOnlyConfig
    ++ netrcChecks "nixos pushing" nixosSystem pushing pushingConfig
    ++ [
      {
        ok =
          let
            withPackage = package: (nixosSystem (pushing // { inherit package; }) { }).config;
            overridable = self.packages.${system}.speichr-agent.override { };
            plain = pkgs.runCommand "plain-agent" { } "mkdir $out";
          in
          (withPackage overridable).services.speichr-agent.package.SPEICHR_AGENT_COMPTIME__CONFIG_FILE
          == "/etc/speichr-agent/config.toml"
          &&
            lib.all (package: (withPackage package).services.speichr-agent.package.drvPath == package.drvPath)
              [
                plain
                pkgs.hello
              ];
        what = "nixos pushing: a package whose override takes configFile gets the default settings file, any other stays as given";
      }
      {
        ok =
          !(readOnlyConfig.systemd.services ? speichr-agent)
          && !(readOnlyConfig.systemd.sockets ? speichr-agent);
        what = "nixos read-only: no service and no socket";
      }
      {
        ok =
          socket.socketConfig.ListenStream == "/run/speichr-agent/agent.sock"
          && socket.socketConfig.SocketMode == "0600";
        what = "nixos pushing: the socket is at the agent's default path with mode 0600";
      }
      {
        ok =
          service.serviceConfig.LoadCredential == [ "token:${tokenFile}" ]
          && service.serviceConfig.StateDirectory == "speichr-agent";
        what = "nixos pushing: the token is a credential and the state has its directory";
      }
      {
        ok =
          settings == {
            server_url = serverUrl;
            token_file = tokenFile;
            socket_path = "/run/speichr-agent/agent.sock";
            parallelism = 3;
            batch_size = 100;
          };
        what = "nixos pushing: the settings are the options and the extra settings: ${builtins.toJSON settings}";
      }
      {
        ok = lib.elem "d /nix/var/nix/gcroots/speichr-agent 0755 root root -" pushingConfig.systemd.tmpfiles.rules;
        what = "nixos pushing: tmpfiles creates the GC roots directory";
      }
    ];

  darwinChecks =
    let
      readOnlyConfig = (darwinSystem readOnly { }).config;
      pushingConfig = (darwinSystem pushing { }).config;
      daemon = pushingConfig.launchd.daemons.speichr-agent.serviceConfig;
    in
    commonChecks "darwin read-only" readOnlyConfig false
    ++ commonChecks "darwin pushing" pushingConfig true
    ++ netrcChecks "darwin read-only" darwinSystem readOnly readOnlyConfig
    ++ netrcChecks "darwin pushing" darwinSystem pushing pushingConfig
    ++ [
      {
        ok = !(readOnlyConfig.launchd.daemons ? speichr-agent);
        what = "darwin read-only: no launchd daemon";
      }
      {
        ok =
          daemon.RunAtLoad
          && daemon.KeepAlive
          && lib.hasSuffix " daemon" (lib.last daemon.ProgramArguments)
          && daemon.StandardOutPath == "/var/log/speichr-agent.log";
        what = "darwin pushing: the daemon runs at load, is kept alive and logs to /var/log/speichr-agent.log";
      }
      {
        ok = lib.hasPrefix "/bin/wait4path /nix/store && exec /nix/store/" (
          lib.last daemon.ProgramArguments
        );
        what = "darwin pushing: the daemon waits for the Nix store, which is not mounted yet at boot: ${builtins.toJSON daemon.ProgramArguments}";
      }
      {
        ok =
          pushingConfig.services.speichr-agent.internal.settings.socket_path == "/var/run/speichr-agent.sock";
        what = "darwin pushing: the socket is at the agent's macOS default";
      }
      {
        ok = lib.all (agent: mentions darwinSystem noNixConf agent { nix.enable = false; }) [
          readOnly
          pushing
        ];
        what = "darwin: nix.enable = false is reported, with and without upload";
      }
      {
        ok =
          lib.all (agent: mentions darwinSystem foreignNetrc (agent // { inherit netrcFile; }) otherNetrc)
            [
              readOnly
              pushing
            ];
        what = "darwin: a different netrc-file is reported, with and without upload";
      }
    ];

  # A machine with a wrong configuration must say what is wrong
  mentions =
    build: text: agent: extra:
    lib.any (m: lib.hasInfix text m) (map (a: a.message) (failed (build agent extra).config));

  noNixConf = "needs nix.conf managed by";

  foreignNetrc = "merging netrc files is not supported";
  otherNetrc = {
    nix.settings.netrc-file = "/etc/other-netrc";
  };

  assertionChecks =
    let
      nixos = mentions nixosSystem;
      withExtra = extraSettings: {
        enable = true;
        inherit serverUrl publicKey;
        upload = { inherit tokenFile extraSettings; };
      };
    in
    [
      {
        ok = nixos "serverUrl is required" {
          enable = true;
          upload.enable = false;
          inherit publicKey;
        } { };
        what = "a missing serverUrl is reported";
      }
      {
        ok = nixos "publicKey is required" {
          enable = true;
          upload.enable = false;
          inherit serverUrl;
        } { };
        what = "a missing publicKey is reported";
      }
      {
        ok = nixos "upload.tokenFile is required" {
          enable = true;
          inherit serverUrl publicKey;
        } { };
        what = "a missing tokenFile with upload is reported";
      }
      {
        ok =
          lib.all (key: nixos "extraSettings must not set ${key}" (withExtra { ${key} = "/elsewhere"; }) { })
            [
              "socket_path"
              "state_dir"
              "gcroots_dir"
            ];
        what = "extraSettings that move the socket, the state or the GC roots are reported";
      }
      {
        ok = lib.all (agent: nixos noNixConf agent { nix.enable = false; }) [
          readOnly
          pushing
        ];
        what = "nixos: nix.enable = false is reported, with and without upload";
      }
      {
        ok = lib.all (agent: nixos foreignNetrc (agent // { inherit netrcFile; }) otherNetrc) [
          readOnly
          pushing
        ];
        what = "nixos: a different netrc-file is reported, with and without upload";
      }
      {
        ok =
          !(nixos foreignNetrc (pushing // { inherit netrcFile; }) {
            nix.settings.netrc-file = netrcFile;
          });
        what = "nixos: the same netrc-file in nix.settings is not reported";
      }
      {
        ok = lib.all (netrc: !(nixos foreignNetrc (pushing // { inherit netrcFile; }) netrc)) [
          { nix.settings.netrc-file = lib.mkIf false "/etc/other-netrc"; }
          { nix.settings.netrc-file = lib.mkDefault "/etc/other-netrc"; }
        ];
        what = "nixos: a conditional definition that does not apply and a default of another module are not reported (the option wins over a default)";
      }
      {
        ok = nixos foreignNetrc (pushing // { inherit netrcFile; }) {
          nix.settings.netrc-file = lib.mkForce "/etc/other-netrc";
        };
        what = "nixos: a forced netrc-file of another module is reported";
      }
    ];

  check =
    name: items:
    let
      wrong = lib.filter (item: !item.ok) items;
    in
    assert lib.assertMsg (wrong == [ ]) (
      "the speichr-agent module (${name}) is wrong:\n"
      + lib.concatMapStringsSep "\n" (item: "- ${item.what}") wrong
    );
    pkgs.runCommand "speichr-agent-module-${name}" { } "touch $out";
in
{
  module-nixos = check "nixos" (nixosChecks ++ assertionChecks);
  module-darwin = check "darwin" darwinChecks;
}
