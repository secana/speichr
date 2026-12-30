# nix-darwin part of the speichr-agent module: a launchd daemon, which runs
# as root and reads the token file directly. The options and the substituter
# are in common.nix.
self:
{
  config,
  lib,
  ...
}:
let
  cfg = config.services.speichr-agent;
  socketPath = "/var/run/speichr-agent.sock";
  inherit (cfg.internal) configFile;
in
{
  imports = [ (import ./common.nix { inherit self socketPath; }) ];

  config = lib.mkIf (cfg.enable && cfg.upload.enable) {
    launchd.daemons.speichr-agent = {
      # nix and nix-store
      path = [ config.nix.package ];
      serviceConfig = {
        # At boot launchd starts daemons before /nix is mounted, and it does
        # not retry a missing executable despite KeepAlive
        ProgramArguments = [
          "/bin/sh"
          "-c"
          "/bin/wait4path /nix/store && exec ${lib.getExe cfg.package} -c ${configFile} daemon"
        ];
        RunAtLoad = true;
        KeepAlive = true;
        StandardOutPath = "/var/log/speichr-agent.log";
        StandardErrorPath = "/var/log/speichr-agent.log";
      };
    };
  };
}
