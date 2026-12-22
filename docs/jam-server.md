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

It listens on TCP port 7743. Options:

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

- **Firewall:** allow TCP 7743, for example `sudo ufw allow 7743/tcp` or
  `sudo firewall-cmd --add-port=7743/tcp --permanent && sudo firewall-cmd --reload`.
- **At home behind a router:** forward TCP 7743 to the machine running the server. Many internet
  connections share one IPv4 address between customers (CGNAT, DS-Lite); then forwarding does not
  work over IPv4 and the server needs IPv6 or a small rented server (VPS).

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
