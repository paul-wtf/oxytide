# Computers on one network, each with the module and the NixOS firewall: `host` and `guest`
# (iptables) and `guestNft` (nftables) open it for jams, `closed` does not. Small stand-ins speak
# the app's discovery protocol (src/jam/lan.rs), since the app itself needs a desktop.
{ self, pkgs }:

let
  answer = pkgs.writers.writePython3Bin "jam-answer" { } ''
    import socket
    s = socket.socket(socket.AF_INET, socket.SOCK_DGRAM)
    s.bind(("0.0.0.0", 7744))
    while True:
        data, sender = s.recvfrom(64)
        if len(data) == 21 and data[:5] == b"OXJ1?":
            s.sendto(b"OXJ1!" + data[5:] + (7743).to_bytes(2, "big"), sender)
  '';
  find = pkgs.writers.writePython3Bin "jam-find" { } ''
    import socket
    import sys
    import time
    room = bytes(16)
    s = socket.socket(socket.AF_INET, socket.SOCK_DGRAM)
    s.setsockopt(socket.SOL_SOCKET, socket.SO_BROADCAST, 1)
    s.settimeout(0.4)
    end = time.monotonic() + 2
    while time.monotonic() < end:
        s.sendto(b"OXJ1?" + room, ("255.255.255.255", 7744))
        try:
            data, sender = s.recvfrom(64)
        except socket.timeout:
            continue
        if data == b"OXJ1!" + room + (7743).to_bytes(2, "big"):
            print(f"found a jam at {sender[0]}")
            sys.exit(0)
    print("no answer")
    sys.exit(1)
  '';
  node = openFirewall: nftables: {
    imports = [ self.nixosModules.default ];
    programs.oxytide = {
      enable = true;
      inherit openFirewall;
    };
    networking.nftables.enable = nftables;
    environment.systemPackages = [
      answer
      find
      pkgs.netcat
      pkgs.python3
    ];
  };
in
{
  name = "oxytide";

  nodes = {
    host = node true false;
    guest = node true false;
    guestNft = node true true;
    closed = node false false;
  };

  testScript = ''
    def open_jam(m):
        m.succeed("systemd-run --unit jam-answer jam-answer")
        m.succeed("systemd-run --unit jam-relay python3 -m http.server 7743")
        m.wait_for_open_port(7743)

    start_all()
    for m in (host, guest, guestNft, closed):
        m.wait_for_unit("multi-user.target")
        # a home network has one interface; here the broadcast has to be sent to the test network
        m.succeed("ip route add 255.255.255.255/32 dev eth1")

    with subtest("the module installs the program"):
        guest.succeed("command -v oxytide")
        guest.succeed("test -e /run/current-system/sw/share/applications/oxytide.desktop")

    open_jam(host)

    with subtest("with openFirewall, a jam on the network can be found and joined"):
        for m in (guest, guestNft):
            m.succeed("jam-find")
            m.succeed("nc -z -w 2 host 7743")

    with subtest("without it, the firewall drops the answer to a search"):
        closed.fail("jam-find")
        closed.succeed("systemctl stop firewall")
        closed.succeed("jam-find")
        closed.succeed("systemctl start firewall")

    host.succeed("systemctl stop jam-answer jam-relay")
    open_jam(closed)

    with subtest("and nobody finds or joins a jam on this computer"):
        guest.fail("jam-find")
        guest.fail("nc -z -w 2 closed 7743")
  '';
}
