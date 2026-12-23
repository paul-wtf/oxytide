# Three computers on one network, each with the module and the NixOS firewall: `host` opens it
# for jams, `closed` does not, `guest` only joins. Small stand-ins speak the app's discovery
# protocol (src/jam/lan.rs), since the app itself needs a desktop.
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
  node = openFirewall: {
    imports = [ self.nixosModules.default ];
    programs.oxytide = {
      enable = true;
      inherit openFirewall;
    };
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
    host = node true;
    closed = node false;
    guest = node false;
  };

  testScript = ''
    start_all()
    for m in (host, closed, guest):
        m.wait_for_unit("multi-user.target")
        # a home network has one interface; here the broadcast has to be sent to the test network
        m.succeed("ip route add 255.255.255.255/32 dev eth1")

    with subtest("the module installs the program"):
        guest.succeed("command -v oxytide")
        guest.succeed("test -e /run/current-system/sw/share/applications/oxytide.desktop")

    with subtest("with openFirewall, a jam on this computer can be found and joined"):
        host.succeed("systemd-run --unit jam-answer jam-answer")
        host.succeed("systemd-run --unit jam-relay python3 -m http.server 7743")
        host.wait_for_open_port(7743)
        guest.succeed("jam-find")
        guest.succeed("nc -z -w 2 host 7743")
        host.succeed("systemctl stop jam-answer jam-relay")

    with subtest("without it, the firewall keeps the jam hidden"):
        closed.succeed("systemd-run --unit jam-answer jam-answer")
        closed.succeed("systemd-run --unit jam-relay python3 -m http.server 7743")
        closed.wait_for_open_port(7743)
        guest.fail("jam-find")
        guest.fail("nc -z -w 2 closed 7743")
  '';
}
