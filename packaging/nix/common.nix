# The part of the speichr-agent module that NixOS and nix-darwin share: the
# options, the substituter with its key, the agent's settings file and the
# post-build hook. The platform files add the daemon (systemd or launchd).
# `socketPath` is the agent's default socket path on the platform; the hook,
# the daemon and the socket unit all use it through the settings file.
{ self, socketPath }:
{
  config,
  lib,
  pkgs,
  ...
}:
let
  cfg = config.services.speichr-agent;
  inherit (lib) mkOption types;
  toml = pkgs.formats.toml { };

  # Settings that the units fix: `upload.extraSettings` must not set them
  fixedSettings = [
    "socket_path"
    "state_dir"
    "gcroots_dir"
  ];

  # The agent's settings (`speichr-agent config show` lists them). A setting
  # of `upload.extraSettings` wins over the options.
  settings = lib.recursiveUpdate (
    {
      socket_path = socketPath;
      parallelism = cfg.upload.parallelism;
    }
    // lib.optionalAttrs (cfg.serverUrl != null) { server_url = cfg.serverUrl; }
    // lib.optionalAttrs (cfg.upload.tokenFile != null) { token_file = cfg.upload.tokenFile; }
  ) cfg.upload.extraSettings;

  # Where the machine's settings file is installed; the default package reads it
  configPath = import ./agent-config-path.nix;

  configFile = toml.generate "speichr-agent.toml" settings;

  # A failing hook fails the build it runs for: no `set -e`, no `exec` (a
  # missing binary would fail the build), and the exit status is always 0.
  postBuildHook = pkgs.writeShellScript "speichr-post-build-hook" ''
    ${lib.getExe cfg.package} -c ${configFile} hook || true
    exit 0
  '';
in
{
  options.services.speichr-agent = {
    enable = lib.mkEnableOption "speichr-agent: the substituter of a speichr server and, with `upload.enable`, the upload of every path this machine builds";

    package = mkOption {
      type = types.package;
      default = self.packages.${pkgs.stdenv.hostPlatform.system}.speichr-agent;
      defaultText = lib.literalExpression "speichr.packages.\${system}.speichr-agent";
      # A package whose override takes `configFile` gets the machine's settings file built in
      apply =
        package:
        if package ? override && lib.functionArgs package.override ? configFile then
          package.override { configFile = configPath; }
        else
          package;
      description = ''
        The speichr-agent package. The module builds `/etc/speichr-agent/config.toml`, the
        generated settings file, into it as the default settings file, so
        `sudo speichr-agent status` needs no `-c`. Only a package whose `override` takes
        `configFile`, as the flake's package does, gets it; any other package is used as it is and needs
        `-c /etc/speichr-agent/config.toml`.
      '';
    };

    serverUrl = mkOption {
      type = types.nullOr types.str;
      default = null;
      example = "https://cache.example.org";
      description = ''
        Base URL of the speichr server: the substituter and the API base of
        the uploads. Required. `http` works for a loopback host only (the
        agent sends its token with every request).
      '';
    };

    publicKey = mkOption {
      type = types.nullOr types.str;
      default = null;
      example = "speichr-1:AbC...=";
      description = "Public key of the server (`speichr key public`), added to `trusted-public-keys`. Required.";
    };

    netrcFile = mkOption {
      type = types.nullOr (
        types.pathWith {
          absolute = true;
          inStore = false;
        }
      );
      default = null;
      example = "/run/secrets/rendered/speichr-netrc";
      description = ''
        A netrc file with the line `machine <host of serverUrl> login <any>
        password <read token of the device>`, for example a sops-nix template.
        Nix reads it as `netrc-file` and sends the token with every read
        (narinfo and NAR). The daemon reads it as root, users' own commands
        (`nix copy --from <serverUrl>`) as the user, so the file must be
        readable by them (a read token only reads). Give the path as a string:
        a Nix path literal would copy the token into the world-readable store.
        Works with `upload.enable = false`. A `netrc-file` that another module
        sets (not as `mkDefault`) fails with an assertion: merging netrc files
        is not supported.
      '';
    };

    upload = {
      enable = mkOption {
        type = types.bool;
        default = true;
        description = ''
          Upload every path this machine builds: the post-build hook and the
          daemon. `false` makes a read-only machine: the substituter and the
          key only, no hook, no daemon, no token.
        '';
      };

      tokenFile = mkOption {
        type = types.nullOr (
          types.pathWith {
            absolute = true;
            inStore = false;
          }
        );
        default = null;
        example = "/run/secrets/speichr-token";
        description = ''
          File with the write token of the device (`speichr device add <name>
          --write`, the `write` line), readable by root only, for example a
          sops-nix secret. Required with
          `upload.enable`. Give the path as a string: a Nix path literal
          would copy the token into the world-readable store.
        '';
      };

      parallelism = mkOption {
        type = types.ints.positive;
        default = 4;
        description = "Most NARs uploaded at the same time.";
      };

      extraSettings = mkOption {
        inherit (toml) type;
        default = { };
        example = {
          batch_size = 200;
          request_timeout_seconds = 120;
        };
        description = ''
          Further settings of the agent, written into its TOML file; they win
          over the options above. See `speichr-agent config show`.
        '';
      };
    };

    # What the platform files need
    internal = mkOption {
      internal = true;
      visible = false;
      readOnly = true;
      description = "The agent's settings and the file generated from them.";
      default = { inherit configFile settings; };
    };
  };

  config = lib.mkIf cfg.enable {
    # The socket unit, the read-write paths and tmpfiles use the platform's
    # paths: a changed one would silently drop every build
    assertions =
      map (key: {
        assertion = !(cfg.upload.extraSettings ? ${key});
        message = "services.speichr-agent: upload.extraSettings must not set ${key}; the units and the hook rely on the platform's paths.";
      }) fixedSettings
      ++ [
        {
          assertion = cfg.serverUrl != null && cfg.serverUrl != "";
          message = "services.speichr-agent: serverUrl is required, set it to the URL of the speichr server.";
        }
        {
          assertion =
            cfg.publicKey != null && builtins.match "[^:[:space:]]+:[^[:space:]]+" cfg.publicKey != null;
          message = "services.speichr-agent: publicKey is required, set it to the output of `speichr key public` (`<name>:<base64>`).";
        }
        {
          assertion = !cfg.upload.enable || cfg.upload.tokenFile != null;
          message = "services.speichr-agent: upload.tokenFile is required while upload.enable is true; set it to a root-only file with the device token, or set upload.enable = false for a read-only machine.";
        }
        {
          # The option's definition has priority 900: a normal or forced definition of
          # another module wins the merge, and the merged value shows it
          assertion =
            cfg.netrcFile == null || !config.nix.enable || config.nix.settings.netrc-file == cfg.netrcFile;
          message = "services.speichr-agent: netrcFile is ${toString cfg.netrcFile}, but nix.settings.netrc-file is ${toString (config.nix.settings.netrc-file or null)}; merging netrc files is not supported, keep one file with the lines of both.";
        }
        {
          assertion = config.nix.enable;
          message = "services.speichr-agent: the module needs nix.conf managed by NixOS or nix-darwin (nix.enable = true); with another manager, such as Determinate's own nix.conf, set the substituter, the key and the post-build-hook there.";
        }
      ];

    # Without nix.enable the options do not exist on nix-darwin: the
    # assertion above reports it
    nix.settings = lib.mkIf config.nix.enable (
      {
        # Before the defaults: cache.nixos.org stays the fallback, and its
        # key stays trusted
        substituters = lib.mkBefore (lib.optional (cfg.serverUrl != null) cfg.serverUrl);
        trusted-public-keys = lib.optional (cfg.publicKey != null) cfg.publicKey;
      }
      // lib.optionalAttrs cfg.upload.enable { post-build-hook = "${postBuildHook}"; }
      // lib.optionalAttrs (cfg.netrcFile != null) { netrc-file = lib.mkOverride 900 cfg.netrcFile; }
    );

    # `speichr-agent status` and `push` for the administrator, with the
    # settings of the daemon
    environment = lib.mkIf cfg.upload.enable {
      systemPackages = [ cfg.package ];
      etc.${lib.removePrefix "/etc/" configPath}.source = configFile;
    };
  };
}
