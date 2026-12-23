self:
{
  config,
  lib,
  pkgs,
  ...
}:

let
  cfg = config.programs.oxytide;
  # A search asks 255.255.255.255 and the answer comes from the host's own address, so connection
  # tracking does not see it as a reply. Its broadcast helper only handles subnet broadcasts.
  answers = {
    iptables = "-p udp --sport 7744 --dport 32768:60999";
    nftables = "udp sport 7744 udp dport 32768-60999";
  };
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
        Let this computer open and join jams on the local network: open TCP port 7743 and UDP
        port 7744, and let in UDP packets from port 7744 to the ephemeral ports (32768-60999),
        which answer a search.
      '';
    };
  };

  config = lib.mkIf cfg.enable {
    environment.systemPackages = [ cfg.package ];

    networking.firewall = lib.mkIf cfg.openFirewall (
      {
        allowedTCPPorts = [ 7743 ];
        allowedUDPPorts = [ 7744 ];
      }
      // (
        if config.networking.nftables.enable then
          { extraInputRules = "${answers.nftables} accept"; }
        else
          {
            extraCommands = "iptables -I nixos-fw ${answers.iptables} -j nixos-fw-accept";
            extraStopCommands = "iptables -D nixos-fw ${answers.iptables} -j nixos-fw-accept 2>/dev/null || true";
          }
      )
    );
  };
}
