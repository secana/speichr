# The NixOS system with the agent's module for scripts/nixos-module-test.sh.
# It is a container (`boot.isContainer`): the test boots it with Docker on the
# host's Nix store, mounted read-only, so it needs no VM and no disk image.
# The result has the system (`system`), the registration of its store paths
# (`registration`), which the container loads into its own Nix database at
# boot, and a store path that the test queues for upload (`test-path`).
{
  self,
  nixpkgs,
  system,
}:
let
  pkgs = nixpkgs.legacyPackages.${system};

  # A path of its own, so the server has not got it from an upstream
  testPath = pkgs.runCommand "speichr-module-test-path" { } ''
    mkdir $out
    echo "built for the test of the speichr-agent module" > $out/hello
  '';

  toplevel =
    (nixpkgs.lib.nixosSystem {
      inherit system;
      modules = [
        self.nixosModules.speichr-agent
        (
          { config, pkgs, ... }:
          {
            boot.isContainer = true;
            networking.hostName = "speichr-test";
            documentation.enable = false;
            system.stateVersion = "26.05";
            environment.systemPackages = [
              pkgs.curl
              pkgs.jq
            ];
            system.extraDependencies = [ testPath ];
            # The store comes read-only from the host: register its paths in
            # the container's database, as NixOS' Docker images do
            boot.postBootCommands = ''
              if [ -f /nix-path-registration ]; then
                ${config.nix.package.out}/bin/nix-store --load-db < /nix-path-registration
              fi
            '';
            # The server runs in the network namespace of the container
            # (`docker run --network container:`), so loopback reaches it. The
            # test writes the token of its device and a read token for
            # the netrc file once the server has made them.
            services.speichr-agent = {
              enable = true;
              serverUrl = "http://127.0.0.1:8080";
              publicKey = "speichr-test-1:AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA=";
              upload.tokenFile = "/run/speichr-test-token";
              netrcFile = "/run/speichr-test-netrc";
              upload.extraSettings = {
                backoff_initial_seconds = 1;
                backoff_max_seconds = 2;
              };
            };
          }
        )
      ];
    }).config.system.build.toplevel;
in
{
  nixos-module-system = pkgs.runCommand "speichr-nixos-module-system" { } ''
    mkdir $out
    ln -s ${toplevel} $out/system
    ln -s ${testPath} $out/test-path
    cp ${pkgs.closureInfo { rootPaths = [ toplevel ]; }}/registration $out/registration
  '';
}
