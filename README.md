<p align="center"><img src="assets/icon.png" width="128" alt="Oxytide logo"></p>

<h1 align="center">Oxytide</h1>

<p align="center">A fast, simple and native desktop client for TIDAL, written in Rust with <a href="https://github.com/emilk/egui">egui</a>.<br>
No Electron, no web view, just a small binary.</p>

> **Unofficial.** Oxytide is not affiliated with, endorsed by or connected to TIDAL. "TIDAL" and the TIDAL logo are trademarks of their respective owners. You need your own TIDAL subscription.

## Screenshots

<p align="center">
  <a href="docs/screenshots/home.jpg"><img src="docs/screenshots/home.jpg" width="49%" alt="Home with mixes and playlists"></a>
  <a href="docs/screenshots/playlist.jpg"><img src="docs/screenshots/playlist.jpg" width="49%" alt="A playlist"></a>
  <a href="docs/screenshots/now-playing.jpg"><img src="docs/screenshots/now-playing.jpg" width="49%" alt="Full-screen player: tilting 3D cover and synced lyrics"></a>
  <a href="docs/screenshots/now-playing-liquid.jpg"><img src="docs/screenshots/now-playing-liquid.jpg" width="49%" alt="The next cover flooding over the old one like a liquid"></a>
  <a href="docs/screenshots/cover-effects.jpg"><img src="docs/screenshots/cover-effects.jpg" width="49%" alt="Cover transitions: ripple, dissolve, blinds, flip, push, pixelate, glitch, clock wipe"></a>
  <a href="docs/screenshots/cover-explode.jpg"><img src="docs/screenshots/cover-explode.jpg" width="49%" alt="The explode transition: charge, blast, shards, reassembly"></a>
  <a href="docs/screenshots/queue.jpg"><img src="docs/screenshots/queue.jpg" width="49%" alt="Queue"></a>
  <a href="docs/screenshots/playlist-closed.jpg"><img src="docs/screenshots/playlist-closed.jpg" width="49%" alt="Collapsed library"></a>
  <a href="docs/screenshots/search.jpg"><img src="docs/screenshots/search.jpg" width="49%" alt="Search"></a>
  <a href="docs/screenshots/artist.jpg"><img src="docs/screenshots/artist.jpg" width="49%" alt="Artist page"></a>
  <a href="docs/screenshots/appearance.jpg"><img src="docs/screenshots/appearance.jpg" width="49%" alt="Appearance settings: the interface follows the cover"></a>
  <a href="docs/screenshots/equalizer.jpg"><img src="docs/screenshots/equalizer.jpg" width="49%" alt="Parametric equalizer"></a>
</p>

<sub>Every artist, album, playlist and cover in these pictures is made up (the app's demo mode, available in debug builds with `OXYTIDE_DEMO=1`); no account or TIDAL content is shown.</sub>

## Features

- **Streaming quality:** Oxytide requests the best quality TIDAL offers for every track (Hi-Res Lossless up to 24-bit/192 kHz → Lossless FLAC → High AAC). Playback starts as soon as the first part has arrived, also for long Hi-Res tracks, and seeking fetches the part you jump to. On slow or metered connections, pick *High* (AAC 320 kbit/s) or *Data saver* (AAC 96 kbit/s) in *Settings → Playback*.
- **Downloads and offline mode:** save tracks, albums and playlists for offline listening (menu → *Download*, or the button on an album or playlist page). They are stored encrypted for your account (in the quality you choose in *Settings → Playback → Downloads*, with a size limit and a minimum of free disk space), play without a connection, and are checked with TIDAL at least every 30 days. Without a connection Oxytide says so and plays what is downloaded; the library can be filtered to downloaded playlists.
- **TIDAL Rewind:** your year in music, from TIDAL's *My Activity* (profile menu → *Rewind*, and a banner on the home page in December and January): your most played artists of the year and of each month, with their play counts. TIDAL only shares top artists and play counts, so there are no top songs, genres or minutes. Nothing is recorded by Oxytide itself.
- **Volume normalization:** songs play at about the same loudness, using TIDAL's loudness data (ReplayGain), never pushed past their peak. On by default; switch it off in *Settings → Playback*.
- **Search with link support:** search TIDAL for tracks, albums, artists and playlists, or paste a link instead. Spotify (tracks, albums, artists, playlists, `spotify:` URIs and `spotify.link` short links), YouTube / YouTube Music, TIDAL and [linkhop](https://github.com/paul-wtf/linkhop) links are converted and opened on TIDAL.
- **Library:** your playlists, liked tracks, albums and artist pages (top tracks and releases).
- **Playlist details:** edit the title, description and cover image of your own playlists (right-click a playlist or use *Edit details*); descriptions are shown on the playlist page.
- **Queue, shuffle and repeat**, with the last played track restored on startup.
- **Gapless playback or crossfade** between tracks (length adjustable).
- **10-band equalizer** with a live spectrum/meter display.
- **Animated covers:** albums that have a looping video on TIDAL play it in the full-screen player, and the backdrop moves along with it (switch off in *Settings → Appearance*).
- **Theme from the cover:** the accent colour, the glass panels, menus and settings take their colours from the playing song's cover, with a fallback to the default look for grey, very dark or very bright covers so everything stays readable. Both the interface colours and the blurred cover backdrop can be switched off in *Settings → Appearance*.
- **Full-screen player:** the cover is a 3D plate that tilts towards your mouse; when the song changes, the next cover takes over with an effect (liquid, ripple, dissolve, blinds, flip, push, pixelate, glitch, clock wipe, wave (after Radiant Lyrics), ink, a full-on explosion where the cover blows up into shards and builds itself up again as the new one, or a random one per song), lasting as long as your crossfade. Choose it in *Settings → Appearance*, where you can also switch on a reflection under the cover, a holo foil sheen that follows the mouse, a fluid colour-field backdrop and depth blur with an adjustable timing offset in the lyrics (all optional). Synced lyrics follow the song: the line being sung is bright, and the column glides along (click a line to jump there). Credits are one tab away.
- **Spotify playlist import:** paste a public Spotify playlist link, Oxytide matches the songs on TIDAL and creates a TIDAL playlist from them.
- **Robust Spotify links:** track, album, artist and playlist links (also `spotify.link` short links and links inside pasted text) are converted via linkhop; if linkhop is down or doesn't know a link, Oxytide reads the Spotify page itself and matches it on TIDAL. Requests are retried automatically.
- **Link handler:** `tidal:` and `spotify:` links (for example clicked in Discord) open in the app.
- **Discord Rich Presence:** shows what you listen to (title and artist, and whether it is a single, `EP: name` or `Album: name`), with cover, the artist's picture, progress and a "Listen on TIDAL" button; optionally it stays while paused. All texts can be your own: fields in *Settings → Discord* take templates with variables such as `{title}`, `{artist}`, `{album}`, `{release}`, `{year}`, `{tracks}`, `{duration}` and `{quality}`, with a live preview. Updates are debounced, rate-limit friendly and survive Discord restarts.
- **Media keys and desktop media controls:** play/pause/next/previous/seek from your keyboard and from the media widgets of your desktop (MPRIS on Linux: KDE, GNOME, Noctalia, Waybar's `mpris` module, `playerctl`; System Media Transport Controls on Windows). Shows title, artist and cover.
- **Tray icon:** StatusNotifierItem on Linux (KDE, Waybar, XFCE, … and GNOME with the AppIndicator extension), and the classic X11 system tray where that is all there is (left click shows/hides, middle click plays/pauses); notification-area icon on Windows. Left click shows/hides the window, the menu has play/pause, next, previous and quit. Optionally keeps running in the tray when you close the window (closed, the window gives back its memory). Without any tray, Oxytide says once how to get the window back. Media keys and tray are configured in *Settings → System*.
- **Updates:** checks GitHub for new releases (at startup and every few hours) and can download, verify (SHA-256) and install them itself, for the Linux binary, the AppImage and Windows; *Settings → System → Updates* has a switch for the check and for automatic installation.
- **Now-playing overlay:** an optional local web page (cover, title, artist, progress, bottom left, transparent) for recordings and streams, served on `127.0.0.1` and used as a browser source; switch it on in *Settings → Overlay*. There is also a read-only JSON API on the same local server (`/api/now` with the current and next track, cover, progress; `/api/cover` for the picture), which you can switch on and off separately. It answers only under an IP address or `localhost`, and other websites may only read it if you allow that (see [API.md](API.md#who-may-ask)).
- **Output device selection** (PipeWire/PulseAudio sinks on Linux, WASAPI devices on Windows).
- **Single instance:** starting Oxytide again brings the running window to the front (on Wayland too). The launcher entry has *Play/Pause*, *Next*, *Previous*, *Show window* and *Quit* actions, also available as command-line flags (below).
- Keyboard shortcuts: `Space` play/pause, `Ctrl+→/←` next/previous, `→/←` seek ±10 s, `↑/↓` volume, `M` mute, `Ctrl+F` or `/` search.

## Install

### Linux (one line)

```sh
curl -fsSL https://raw.githubusercontent.com/wildesPepega/oxytide/main/install.sh | bash
```

This downloads the latest release binary to `~/.local/bin/oxytide`, and adds a menu entry, the icon and the `tidal:`/`spotify:` link handler. No root needed. Requires ALSA (`libasound`), which every desktop distribution has.

### Linux (AppImage)

Download `oxytide-x86_64.AppImage` from the [latest release](https://github.com/wildesPepega/oxytide/releases/latest), then:

```sh
chmod +x oxytide-x86_64.AppImage
./oxytide-x86_64.AppImage
```

### Windows

Download `oxytide-windows-x86_64.exe` from the [latest release](https://github.com/wildesPepega/oxytide/releases/latest) and run it. Signing in opens your default browser. On its first start it copies itself to `%LOCALAPPDATA%\Programs\Oxytide` and runs from there, with a Start menu entry and an entry in *Installed apps* to remove it again; the downloaded file can then be deleted. To keep it where it is (a USB stick, say), put an empty `portable.txt` next to it or start it with `--no-install`.

### Command line

| | |
| --- | --- |
| `oxytide <link>` | Open a TIDAL, Spotify or YouTube link (in the running instance, if there is one) |
| `oxytide --show` | Show the window of the running instance (or start) |
| `oxytide --play-pause`, `--next`, `--previous` | Control the running instance (does nothing if none runs) |
| `oxytide --quit` | End the running instance |
| `oxytide --register` | Linux: add the application-menu entry and icon |
| `oxytide --no-install` | Windows: run from where the file is |
| `oxytide --uninstall` | Windows: remove the installed copy and its entries (settings and downloads stay) |

`RUST_LOG` sets the log detail (default `warn,oxytide=info`). SIGTERM, SIGINT and SIGHUP end Oxytide like *Quit*.

### Build from source

```sh
git clone https://github.com/wildesPepega/oxytide
cd oxytide
cargo build --release
```

The binary ends up in `target/release/oxytide`. `oxytide --register` adds the application-menu entry and icon. Debug builds have a demo mode for screenshots: `OXYTIDE_DEMO=1` swaps TIDAL for made-up music (use throwaway `XDG_CONFIG_HOME`, `XDG_CACHE_HOME` and `XDG_DATA_HOME` so your settings stay untouched), `OXYTIDE_SHOT=out.png` with `OXYTIDE_SHOT_OPEN`, `_PLAY`, `_NOW`, `_QUEUE`, `_SEARCH`, `_ARTIST`, `_SETTINGS` and `_TAB` saves a picture of the window. On Linux you need the ALSA development headers (`libasound2-dev` / `alsa-lib`). The Windows build is cross-compiled with `cargo build --release --target x86_64-pc-windows-gnu` (MinGW).

## Signing in

On first start Oxytide shows a code and opens TIDAL's device-login page in your browser. Confirm there, and the app signs in. Your tokens are stored locally in `settings.json` in your config directory (`~/.config/oxytide/` on Linux, `%APPDATA%\oxytide\` on Windows). Your password never touches Oxytide.

## Project layout

| File | Purpose |
| --- | --- |
| `src/main.rs` | Entry point, window and icon setup |
| `src/app.rs` | The egui application: views, queue, settings, event handling |
| `src/ui.rs` | Shared widgets and the theme |
| `src/tidal.rs` | TIDAL API client: device login, token refresh, search, library, stream resolving |
| `src/net.rs`, `src/http.rs`, `src/manifest.rs` | Background network thread; bounded HTTP helpers; stream manifests (files and DASH) |
| `src/audio/` | Playback engine: `stream.rs` reads a stream while it downloads, `decode.rs` decodes (symphonia) and resamples, `output.rs` mixes the decks on the audio device (cpal), `mod.rs` drives them |
| `src/download/` | Downloads and offline mode: encrypted files (`crypto.rs`), the store on disk (`store.rs`), the download manager (`mod.rs`) |
| `src/transition.rs` | Gapless/crossfade planning and the fade source |
| `src/eq.rs` | Equalizer and spectrum analysis |
| `src/discord.rs` | Discord Rich Presence worker |
| `src/presence.rs` | The status texts: templates, variables, release type |
| `src/import.rs`, `src/link.rs` | Spotify import and Spotify/TIDAL link parsing |
| `src/demo.rs` | Debug builds only: the made-up music behind the screenshots |
| `src/overlay.rs` | The optional now-playing overlay: a small localhost web server with a transparent page and a JSON endpoint |
| `src/system.rs` | Media keys / MPRIS / Windows media controls and the tray icon |
| `src/mpris.rs` | The MPRIS player interface (Linux) |
| `src/ipc.rs`, `src/desktop.rs`, `src/activation.rs` | Single instance (Unix socket, Windows named pipe), desktop entries and Windows install, Wayland window activation |
| `src/xembed.rs` | The X11 system-tray icon, for panels without StatusNotifierItem |
| `src/wake.rs`, `src/egl.rs`, `src/lru.rs` | Waking the core loop, the window's GPU context, size-bounded caches |
| `src/config.rs`, `src/cache.rs`, `src/model.rs` | Settings, on-disk cache and data types |
| `install.sh` | Linux installer used by the curl command |

## Themes

Oxytide can be restyled with **themes** (a colour file, no code). See [API.md](API.md) for the format, and [`examples/themes/`](examples/themes/) for themes to start from. *Settings → Appearance → Theme* picks one.

## Credits

- **[SONE](https://github.com/lullabyX/sone) by lullabyX**: Oxytide builds on the work of this TIDAL desktop application. The TIDAL login flow (device authorization and the client configuration) and the way streams are resolved so that music playback works are taken from SONE. Thank you!
- **[linkhop](https://github.com/paul-wtf/linkhop) by [paul-wtf](https://github.com/paul-wtf)**: the link conversion service Oxytide uses to open and share links across TIDAL, Spotify and YouTube. Thank you!
- [egui / eframe](https://github.com/emilk/egui), [symphonia](https://github.com/pdeljanov/Symphonia), [rubato](https://github.com/HEnquist/rubato), [rtrb](https://github.com/mgeier/rtrb), [cpal](https://github.com/RustAudio/cpal), [RustCrypto](https://github.com/RustCrypto) (XChaCha20-Poly1305, HKDF), [x11rb](https://github.com/psychon/x11rb), [wayland-rs](https://github.com/Smithay/wayland-rs), [discord-rich-presence](https://crates.io/crates/discord-rich-presence), [souvlaki](https://github.com/Sinono3/souvlaki), [ksni](https://github.com/iovxw/ksni), [tray-icon](https://github.com/tauri-apps/tray-icon), [Phosphor icons](https://phosphoricons.com/) and [reqwest](https://github.com/seanmonstar/reqwest), and [OpenH264](https://github.com/cisco/openh264) (via the [openh264](https://crates.io/crates/openh264) crate, built from source) with the [mp4](https://crates.io/crates/mp4) crate for the animated covers. H.264 can be subject to patent licensing in some countries; if that matters to you, switch off *Animated covers* and build without them.
- **[Radiant Lyrics](https://radiant-lyrics.org) by [meowarex](https://github.com/meowarex/TidaLuna-Plugins)**: the *Wave* cover transition (a glowing wave with ripples sweeping across the cover) is a port of its cover swap shader, which in turn is based on the DJ cover transitions by [visiuun](https://github.com/visiuun/tidaluna-plugins). Based on [Radiant Lyrics](https://radiant-lyrics.org) by meowarex. Thank you!
- The TIDAL name and logo belong to TIDAL.

## License

[GPL-3.0](LICENSE) for the Oxytide code (up to and including 0.6.6 it was MIT; it changed because the *Wave* transition is derived from the GPL-3.0 project Radiant Lyrics, see Credits). TIDAL content and services are subject to TIDAL's own terms.
