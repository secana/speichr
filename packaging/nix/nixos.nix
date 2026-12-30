# NixOS part of the speichr-agent module: a socket-activated systemd service
# for the daemon. The options and the substituter are in common.nix.
self:
{
  config,
  lib,
  ...
}:
let
  cfg = config.services.speichr-agent;
  socketPath = "/run/speichr-agent/agent.sock";
  gcRoots = "/nix/var/nix/gcroots/speichr-agent";
  inherit (cfg.internal) configFile;
in
{
  imports = [ (import ./common.nix { inherit self socketPath; }) ];

  config = lib.mkIf (cfg.enable && cfg.upload.enable) {
    systemd = {
      # The hook reaches the daemon through this socket, which starts it
      sockets.speichr-agent = {
        description = "speichr-agent socket, where the post-build hook queues paths";
        wantedBy = [ "sockets.target" ];
        socketConfig = {
          ListenStream = socketPath;
          SocketMode = "0600";
          SocketUser = "root";
          SocketGroup = "root";
        };
      };

      services.speichr-agent = {
        description = "speichr-agent, uploads the paths this machine builds";
        wantedBy = [ "multi-user.target" ];
        wants = [ "network-online.target" ];
        after = [
          "network-online.target"
          "nix-daemon.socket"
        ];
        requires = [ "speichr-agent.socket" ];
        # nix and nix-store
        path = [ config.nix.package ];
        environment = {
          # The copy of the token that systemd made for the service; wins over
          # `token_file` of the settings file (the path of the secret itself,
          # for `speichr-agent status` as root)
          SPEICHR_AGENT_TOKEN_FILE = "%d/token";
          # Through the daemon: no write access to the Nix database needed
          NIX_REMOTE = "daemon";
        };

        serviceConfig = {
          Type = "simple";
          ExecStart = "${lib.getExe cfg.package} -c ${configFile} daemon";
          Restart = "on-failure";
          RestartSec = 10;

          # uid 0 without capabilities in its own user namespace: the state, the
          # credential and the GC roots directory belong to root
          StateDirectory = "speichr-agent";
          StateDirectoryMode = "0700";
          LoadCredential = lib.optional (cfg.upload.tokenFile != null) "token:${cfg.upload.tokenFile}";
          ReadWritePaths = [ gcRoots ];

          # File system
          UMask = "0077";
          ProtectSystem = "strict";
          ProtectHome = true;
          PrivateTmp = true;
          PrivateDevices = true;

          # Kernel interfaces
          ProtectKernelTunables = true;
          ProtectKernelModules = true;
          ProtectKernelLogs = true;
          ProtectControlGroups = true;
          ProtectClock = true;
          ProtectHostname = true;
          ProtectProc = "invisible";
          ProcSubset = "pid";

          # Privileges and system calls
          CapabilityBoundingSet = "";
          AmbientCapabilities = "";
          PrivateUsers = true;
          NoNewPrivileges = true;
          MemoryDenyWriteExecute = true;
          RestrictNamespaces = true;
          RestrictRealtime = true;
          RestrictSUIDSGID = true;
          LockPersonality = true;
          SystemCallArchitectures = "native";
          SystemCallFilter = [
            "@system-service"
            "~@privileged"
            "~@resources"
            # SQLite running as root calls fchown on the journal and WAL files it creates
            "@chown"
          ];
          RestrictAddressFamilies = [
            "AF_UNIX"
            "AF_INET"
            "AF_INET6"
          ];
        };
      };

      # Before the first start: ReadWritePaths needs the directory when the
      # namespace is built
      tmpfiles.rules = [ "d ${gcRoots} 0755 root root -" ];
    };
  };
}
