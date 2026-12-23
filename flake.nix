{
  description = "Oxytide, a simple, native TIDAL client";

  inputs.nixpkgs.url = "github:NixOS/nixpkgs/nixos-unstable";

  outputs =
    { self, nixpkgs }:
    let
      inherit (nixpkgs) lib;
      systems = [
        "x86_64-linux"
        "aarch64-linux"
        "aarch64-darwin"
        "x86_64-darwin"
      ];
      forAllSystems = f: lib.genAttrs systems (system: f nixpkgs.legacyPackages.${system});
    in
    {
      overlays.default = final: _prev: {
        oxytide = final.callPackage ./nix/package.nix { };
        oxytide-jam-server = final.callPackage ./nix/jam-server.nix { };
      };

      packages = forAllSystems (pkgs: {
        default = self.packages.${pkgs.stdenv.hostPlatform.system}.oxytide;
        oxytide = pkgs.callPackage ./nix/package.nix { };
        jam-server = pkgs.callPackage ./nix/jam-server.nix { };
      });

      nixosModules.default = import ./nix/module.nix self;

      checks = forAllSystems (
        pkgs:
        {
          inherit (self.packages.${pkgs.stdenv.hostPlatform.system}) oxytide jam-server;
        }
        // lib.optionalAttrs pkgs.stdenv.hostPlatform.isLinux {
          nixos = pkgs.testers.runNixOSTest (import ./nix/test.nix { inherit self pkgs; });
        }
      );

      devShells = forAllSystems (
        pkgs:
        let
          oxytide = self.packages.${pkgs.stdenv.hostPlatform.system}.oxytide;
        in
        {
          default = pkgs.mkShell {
            inputsFrom = [ oxytide ];
            packages = with pkgs; [
              clippy
              rustfmt
              rust-analyzer
            ];
            env = lib.optionalAttrs (oxytide.runtimeLibraries != [ ]) {
              LD_LIBRARY_PATH = lib.makeLibraryPath oxytide.runtimeLibraries;
            };
          };
        }
      );

      formatter = forAllSystems (pkgs: pkgs.nixfmt-tree);
    };
}
