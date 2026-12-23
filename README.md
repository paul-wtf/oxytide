<p align="center"><img src="assets/icon.png" width="112" alt="Oxytide logo"></p>

<h1 align="center">Oxytide</h1>

<p align="center">
  <b>A fast, native TIDAL client for Linux, Windows and macOS.</b><br>
  Written in Rust. No Electron, no web view: one small program.
</p>

<p align="center">
  <a href="https://github.com/wildesPepega/oxytide/releases/latest"><img src="https://img.shields.io/github/v/release/wildesPepega/oxytide?label=release&color=a6e3a1" alt="Latest release"></a>
  <img src="https://img.shields.io/badge/platform-Linux%20%C2%B7%20Windows%20%C2%B7%20macOS-89b4fa" alt="Linux, Windows and macOS">
  <a href="LICENSE"><img src="https://img.shields.io/badge/license-GPL--3.0-f5c2e7" alt="GPL-3.0"></a>
</p>

<p align="center">
  <a href="#install">Install</a> ·
  <a href="#features">Features</a> ·
  <a href="#themes-and-api">Themes and API</a> ·
  <a href="#credits">Credits</a>
</p>

<p align="center">
  <img src="docs/screenshots/now-playing.jpg" width="92%" alt="The full-screen player: a 3D cover that tilts towards the mouse, with its reflection, and synced lyrics">
</p>

> [!NOTE]
> **Unofficial.** Oxytide is not affiliated with, endorsed by or connected to TIDAL. "TIDAL" and the TIDAL logo are trademarks of their respective owners. You need your own TIDAL subscription.

## Features

**Listening**

- **Hi-Res Lossless:** the best quality TIDAL has for each song, up to 24-bit/192 kHz. Songs start while they are still loading. *High* and *Data saver* are there for slow connections.
- **Gapless or crossfade**, volume normalization from TIDAL's loudness data, and a 10-band parametric equalizer with presets.
- **Downloads:** albums, playlists and songs for offline listening, stored encrypted for your account.
- **Links:** paste a TIDAL, Spotify or YouTube link into the search and it opens on TIDAL. Public Spotify playlists can be imported as TIDAL playlists.
- **Jams:** listen to one queue together with friends, everyone can play, pause, skip and add songs. Join with a 16-character code, on your network without any server, or over the internet through the built-in server or a [server you run yourself](docs/jam-server.md). With *Connect directly* (beta), friends connect straight to whoever started the jam and the server only introduces them.
- **Your listening history:** your most played songs of every month and year as playlists, and your Rewind in December. It all comes from TIDAL; Oxytide records nothing itself.

**Looks**

- **Full-screen player:** the cover is a 3D plate that tilts towards your mouse and is mirrored on the floor below. A new song takes over the cover with one of a dozen effects, from a gentle wave to an explosion. Synced lyrics and credits sit beside it.
- **Colours from the cover:** accent, panels and menus take the colours of the playing cover. You can also use a theme file of your own.
- **Animated covers** play in the full-screen player when TIDAL has a video for the album.

**On your desktop**

- **Media keys and media widgets** (MPRIS on Linux, the media overlay on Windows, Now Playing on macOS), a tray or menu bar icon, and `tidal:` / `spotify:` links that open in the app.
- **Discord Rich Presence** with cover, progress and texts of your own.
- **Stream overlay:** a now-playing card for OBS and a small local JSON API.
- **Updates itself:** it checks GitHub for new releases and installs them after verifying their checksum.

<p align="center">
  <img src="docs/screenshots/playlist.jpg" width="32%" alt="A playlist with the song that plays">
  <img src="docs/screenshots/cover-transition.jpg" width="32%" alt="The wave transition from one cover to the next; the colours of the app follow the cover">
  <img src="docs/screenshots/equalizer.jpg" width="32%" alt="The equalizer with presets and the response of its bands">
</p>

<p align="center"><sub>Everything in these pictures is made up (the app's demo mode); no account or TIDAL content is shown.</sub></p>

## Install

**Linux and macOS:** one line, no root needed:

```sh
curl -fsSL https://raw.githubusercontent.com/wildesPepega/oxytide/main/install.sh | bash
```

On Linux this puts the latest release in `~/.local/bin/oxytide` and adds a menu entry, the icon and the link handler. It needs ALSA (`libasound`), which every desktop distribution has. You can also use the AppImage from the [latest release](https://github.com/wildesPepega/oxytide/releases/latest) instead: make it executable (`chmod +x oxytide-x86_64.AppImage`), then start it.

**Windows:** download `oxytide-windows-x86_64.exe` from the [latest release](https://github.com/wildesPepega/oxytide/releases/latest) and run it. On its first start it installs itself to `%LOCALAPPDATA%\Programs\Oxytide`, with a Start menu entry and an entry in *Installed apps*. To keep it where it is (on a USB stick, say), put an empty `portable.txt` next to it.

**macOS** (11 or newer, Apple silicon and Intel): the same line as on Linux puts `Oxytide.app` in your Applications folder. You can also download `oxytide-macos-universal.zip` from the [latest release](https://github.com/wildesPepega/oxytide/releases/latest) and drag `Oxytide.app` to Applications. Oxytide is not notarized by Apple, so macOS refuses the downloaded app on its first start: open *System Settings → Privacy & Security* and click *Open Anyway* next to Oxytide (once; updates install without asking). The install line does not need this step.

**Nix** (NixOS, nix-darwin or Nix with flakes anywhere): `nix run github:wildesPepega/oxytide` starts it. On NixOS, add the flake to your inputs, import `oxytide.nixosModules.default` and set `programs.oxytide.enable = true;`. The NixOS firewall blocks jams on the local network; `programs.oxytide.openFirewall = true;` lets them through. With nix-darwin or home-manager, put `oxytide.packages.${pkgs.stdenv.hostPlatform.system}.default` into `environment.systemPackages` or `home.packages`, or apply `oxytide.overlays.default`, which adds `pkgs.oxytide`. The flake follows the main branch; a tag such as `github:wildesPepega/oxytide/v1.5.0` pins a release (the first with the flake is the one after 1.4.0). Nix builds Oxytide from source, and that copy doesn't update itself: `nix flake update` brings the new version. On macOS the package contains `Oxytide.app`. On Linux outside NixOS, OpenGL programs from Nix need [nixGL](https://github.com/nix-community/nixGL) to find the graphics driver. The flake also builds the jam server (`.#jam-server`).

**Signing in:** Oxytide shows a code and opens TIDAL's login page in your browser; confirm there, and you are in. Your password never touches Oxytide, and your login stays on your computer (`settings.json` in `~/.config/oxytide/`, `%APPDATA%\oxytide\` or `~/Library/Application Support/oxytide/`).

<details>
<summary><b>Command line</b></summary>

| | |
| --- | --- |
| `oxytide <link>` | Open a TIDAL, Spotify or YouTube link (in the running instance, if there is one) |
| `oxytide --show` | Show the window of the running instance (or start) |
| `oxytide --play-pause`, `--next`, `--previous` | Control the running instance |
| `oxytide --quit` | End the running instance |
| `oxytide --register` | Linux: add the menu entry and icon |
| `oxytide --no-install` | Windows: run from where the file is |
| `oxytide --uninstall` | Windows: remove the installed copy and its entries (settings and downloads stay) |

`RUST_LOG` sets how much is logged (default `warn,oxytide=info`).

</details>

<details>
<summary><b>Build from source</b></summary>

```sh
git clone https://github.com/wildesPepega/oxytide
cd oxytide
cargo build --release
```

The program ends up in `target/release/oxytide`; `oxytide --register` adds the menu entry. On Linux you need the ALSA development headers (`libasound2-dev` or `alsa-lib`). Windows builds are cross-compiled with `cargo build --release --target x86_64-pc-windows-gnu` (MinGW). On a Mac, `scripts/build-macos.sh` builds `Oxytide.app` into `out/macos/` (it needs rustup and the Xcode command line tools). With Nix, `nix develop` opens a shell with everything the build needs, and `nix build` builds the package.

How a release is made: [docs/releasing.md](docs/releasing.md).

Debug builds have a demo mode with made-up music: `OXYTIDE_DEMO=1`. Use throwaway `XDG_CONFIG_HOME`, `XDG_CACHE_HOME` and `XDG_DATA_HOME` with it (on macOS a throwaway `HOME`), so your own settings stay untouched.

</details>

## Themes and API

Oxytide can be restyled with **themes**: colour files, no code. [API.md](API.md) describes the format and the local API of the stream overlay; [`examples/themes/`](examples/themes/) has themes to start from. Pick one in *Settings → Appearance*.

Release notes, with what changed in each version, are on the [releases page](https://github.com/wildesPepega/oxytide/releases).

## Credits

- **[SONE](https://github.com/lullabyX/sone) by lullabyX**: Oxytide builds on the work of this TIDAL desktop application. The TIDAL login flow (device authorization and the client configuration) and the way streams are resolved so that music playback works are taken from SONE. Thank you!
- **[linkhop](https://github.com/paul-wtf/linkhop) by [paul-wtf](https://github.com/paul-wtf)**: the link conversion service Oxytide uses to open and share links across TIDAL, Spotify and YouTube. Thank you!
- [egui / eframe](https://github.com/emilk/egui), [symphonia](https://github.com/pdeljanov/Symphonia), [rubato](https://github.com/HEnquist/rubato), [rtrb](https://github.com/mgeier/rtrb), [cpal](https://github.com/RustAudio/cpal), [RustCrypto](https://github.com/RustCrypto) (XChaCha20-Poly1305, HKDF), [x11rb](https://github.com/psychon/x11rb), [wayland-rs](https://github.com/Smithay/wayland-rs), [discord-rich-presence](https://crates.io/crates/discord-rich-presence), [souvlaki](https://github.com/Sinono3/souvlaki), [ksni](https://github.com/iovxw/ksni), [tray-icon](https://github.com/tauri-apps/tray-icon), [Phosphor icons](https://phosphoricons.com/) and [reqwest](https://github.com/seanmonstar/reqwest), and [OpenH264](https://github.com/cisco/openh264) (via the [openh264](https://crates.io/crates/openh264) crate, built from source) with the [mp4](https://crates.io/crates/mp4) crate for the animated covers. H.264 can be subject to patent licensing in some countries; if that matters to you, switch off *Animated covers* and build without them.
- **[Radiant Lyrics](https://radiant-lyrics.org) by [meowarex](https://github.com/meowarex/TidaLuna-Plugins)**: the *Wave* cover transition (a glowing wave with ripples sweeping across the cover) is a port of its cover swap shader, which in turn is based on the DJ cover transitions by [visiuun](https://github.com/visiuun/tidaluna-plugins). Based on [Radiant Lyrics](https://radiant-lyrics.org) by meowarex. Thank you!
- The TIDAL name and logo belong to TIDAL.

## License

[GPL-3.0](LICENSE) for the Oxytide code (up to and including 0.6.6 it was MIT; it changed because the *Wave* transition is derived from the GPL-3.0 project Radiant Lyrics, see Credits). TIDAL content and services are subject to TIDAL's own terms.
