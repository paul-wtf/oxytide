# Running a jam server

A jam lets friends listen to the same queue at the same time. Each person streams from TIDAL with
their own account; Oxytide only passes play, pause, seek and queue changes between them.

On one local network no server is needed: leave *Settings → Jam → Server* empty and the apps find
each other. To jam over the internet, one of you runs `oxytide-jam-server` somewhere the others
can reach, and everyone enters its address (`host:port`) in *Settings → Jam → Server*.

## Get it

Each [release](https://github.com/wildesPepega/oxytide/releases) has a server for:

| File | For |
|---|---|
| `oxytide-jam-server-linux-x86_64` | most PCs and servers |
| `oxytide-jam-server-linux-aarch64` | Raspberry Pi 3/4/5 with a 64-bit OS, ARM servers |
| `oxytide-jam-server-linux-armv7` | Raspberry Pi with a 32-bit OS |
| `oxytide-jam-server-linux-riscv64` | RISC-V boards |
| `oxytide-jam-server-windows-x86_64.exe` | Windows |
| `oxytide-jam-server-windows-aarch64.exe` | Windows on ARM |

The Linux files are static: nothing else needs to be installed. Check the download against
`SHA256SUMS` from the same release (`sha256sum -c SHA256SUMS --ignore-missing`).

```sh
chmod +x oxytide-jam-server-linux-x86_64
./oxytide-jam-server-linux-x86_64
```

It listens on port 7743, TCP and UDP (UDP is for direct jams, see below). Options:

```
--listen ADDR      address to listen on, may be given more than once
                   (default [::]:7743, or 0.0.0.0:7743 without IPv6)
--max-rooms N      rooms at once (default 256)
--max-members N    people per room (default 16)
--max-per-ip N     connections from one address (default 8)
```

`RUST_LOG=debug` also logs connections with their addresses; the default (`info`) logs only how many
rooms and connections there are.

## Reachable from outside

- **Firewall:** allow TCP and UDP 7743, for example `sudo ufw allow 7743` or
  `sudo firewall-cmd --add-port=7743/tcp --add-port=7743/udp --permanent && sudo firewall-cmd --reload`.
- **At home behind a router:** forward TCP 7743 to the machine running the server. Many internet
  connections share one IPv4 address between customers (CGNAT, DS-Lite); then forwarding does not
  work over IPv4 and the server needs IPv6 or a small rented server (VPS).

## Direct jams (beta)

When whoever starts a jam turns on *Connect directly*, the jam lives on their computer and the
server only introduces everyone: each app tells the server over UDP where it can be reached, and
the apps then connect straight to each other. Where two networks don't allow that, the server
carries the connection after all, the same way it carries a normal jam.

The switch is in the *Start a jam* dialog, and in the jam's panel under *Settings*, where whoever
started the jam can turn it on and off while everyone keeps listening. The panel shows how you are
connected: *Direct*, *Through the server*, *Local network*, or *Via server* for a normal jam. A
server from 1.3.0 or older cannot do this; the app then says so and the jam goes through the server.

The server has to see everyone's public address for this. If it runs in the same home network as
the one who starts the jam, it sees a private address instead, and those jams always go through
the server.

## As a service (systemd)

```ini
# /etc/systemd/system/oxytide-jam-server.service
[Unit]
Description=Oxytide jam server
After=network-online.target
Wants=network-online.target

[Service]
ExecStart=/usr/local/bin/oxytide-jam-server
DynamicUser=yes
NoNewPrivileges=yes
ProtectSystem=strict
ProtectHome=yes
PrivateTmp=yes
Restart=on-failure

[Install]
WantedBy=multi-user.target
```

```sh
sudo install -m 755 oxytide-jam-server-linux-x86_64 /usr/local/bin/oxytide-jam-server
sudo systemctl enable --now oxytide-jam-server
```

## On Pterodactyl

Import [`pterodactyl/egg-oxytide-jam-server.json`](../pterodactyl/egg-oxytide-jam-server.json) in the
panel (*Admin → Nests → Import Egg*) and create a server from it with one port. The installer
fetches the binary for the node's architecture from the release named in *Version* (`latest` by
default) and checks it against that release's `SHA256SUMS`; reinstall to update. Everyone enters
the node's address and the server's port (`host:port`) in *Settings → Jam → Server*.

## What the server sees

Everything said in a room is encrypted with a key that comes from the room code, and the code never
reaches the server. The server sees a hash per room, the IP addresses of the people in it, and when
and how much they send: never what is played or who is called what.
