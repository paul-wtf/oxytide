self:
{
  config,
  lib,
  pkgs,
  ...
}:

let
  cfg = config.programs.oxytide;
in
{
  options.programs.oxytide = {
    enable = lib.mkEnableOption "Oxytide, a TIDAL client";

    package = lib.mkOption {
      type = lib.types.package;
      default = self.packages.${pkgs.stdenv.hostPlatform.system}.oxytide;
      defaultText = lib.literalExpression "oxytide.packages.\${pkgs.stdenv.hostPlatform.system}.oxytide";
      description = "The Oxytide package to install.";
    };

    openFirewall = lib.mkOption {
      type = lib.types.bool;
      default = false;
      description = ''
        Open TCP port 7743 and UDP port 7744, so others on the local network can find and join
        a jam that this computer opens.
      '';
    };
  };

  config = lib.mkIf cfg.enable {
    environment.systemPackages = [ cfg.package ];

    networking.firewall = lib.mkIf cfg.openFirewall {
      allowedTCPPorts = [ 7743 ];
      allowedUDPPorts = [ 7744 ];
    };
  };
}
