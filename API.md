# Oxytide API

Everything you need to make **themes** for Oxytide and to read what it plays from other programs.

- [Themes](#themes): colours in a small text file, no code. Five minutes.
- [Overlay API](#overlay-api): what plays now and next, as JSON from a small local web server, for stream overlays and other tools.

Example themes to copy from are in [`examples/themes/`](examples/themes/).

---

## Themes

A theme is one `.toml` file. It cannot run anything; it only changes colours.

### Where it goes

| System  | Folder                                              |
|---------|-----------------------------------------------------|
| Linux   | `~/.config/oxytide/themes/`                       |
| Windows | `%APPDATA%\oxytide\themes\`                       |
| macOS   | `~/Library/Application Support/oxytide/themes/`   |

*Settings → Appearance → Theme → Open themes folder* opens it. After adding or editing a file press *Reload* there, then pick the theme. The file name (without `.toml`) is the theme's id: small letters, digits, `-` and `_` only.

### Format

```toml
name = "Midnight"                 # required, shown in the picker
author = "you"                    # optional
description = "Cool blue on navy" # optional, shown as a tooltip
follow_cover = false              # optional, see below

[colors]
accent = "#8ab4f8"                # required: buttons, highlights, active things
panel = "#0f1220"                 # optional: the tint of the glass panels
wallpaper = ["#1a2a6c", "#2b1a5e", "#0b3a5c"]   # optional: 1 to 3 colours of the background
light = 0.0                       # optional: 0 dark ... 1 bright backdrop
```

| Key | Meaning | If left out |
|-----|---------|-------------|
| `name` | Name in the picker (max. 40 characters). | The theme is refused. |
| `follow_cover` | `true`: the colours follow the cover of the playing song like the built-in look does; the colours below are used when there is nothing to follow (nothing playing, grey cover). `false`: always these colours, and no blurred cover behind the app. | `false` |
| `colors.accent` | The accent colour. | The theme is refused. |
| `colors.panel` | Tint of the glass panels. | A very dark version of the accent's hue. |
| `colors.wallpaper` | The colours of the soft background (and of the "Liked Songs" tile). With one colour all three spots use it, with two the second is used twice. | Derived from the accent. |
| `colors.light` | How bright the backdrop is. Bright backdrops get more opaque panels so text stays readable. | Worked out from the wallpaper colours. |

Colours are written `#rrggbb` or `#rgb`.

### What is corrected for you

The text in Oxytide is light on dark glass, so themes cannot make the panels light. To keep everything readable:

- the **panel** colour is darkened if it is lighter than 20 % lightness;
- the **accent** is lightened until it has a contrast of at least 4.5 against the glass (an accent is also used as text and as button fill).

A file that cannot be used (a typo in a colour, a missing `accent`, …) is listed under the theme picker with the reason.

### Tips

- Start from [`examples/themes/midnight.toml`](examples/themes/midnight.toml) or `sunset.toml`.
- `follow_cover = true` with your own `accent` and `wallpaper` gives you a dynamic theme with a nice fallback.
- Share a theme by sending the file. There is nothing to install except putting it in the folder.

---

## Overlay API

*Settings → Overlay* starts a small web server on `127.0.0.1` (port `7788` unless you pick another one; "all interfaces" makes it reachable from other devices on your network). It has two parts that are switched on separately:

| Path | Part | What it answers |
| --- | --- | --- |
| `/` (also `/index.html`) | overlay page | A transparent page with cover, title, artist and progress, for a browser source in OBS and similar programs. |
| `/overlay.json` | overlay page | The same JSON as `/api/now` (the page reads it). |
| `/api/now` | API | What plays now and next, as JSON (below). |
| `/api/cover` | API | The cover of the current song (`image/jpeg` or `image/png`), `404` when there is none. |

Only `GET` and `HEAD` are answered (anything else: `405`). A part that is switched off answers `404` with `{"error":"switched off in Oxytide's settings"}`; an unknown path answers `404`.

### Who may ask

- **Host:** the server answers only when the `Host` header is `localhost` or an IP address (with or without the port), so a web page cannot reach it under a domain name of its own (DNS rebinding). Anything else gets `421`. From other devices, use the computer's IP address.
- **Web pages:** a request without an `Origin` (OBS browser sources, `curl`, scripts), from the overlay page itself, or from a local file (`Origin: null`) is answered, with the matching `Access-Control-Allow-Origin`. A page from any other website gets `403`, unless *Allow any website to read the API* is switched on in the settings (off by default).

### `/api/now`

Nothing playing (or nothing loaded):

```json
{ "active": false, "playing": false, "track": null, "next": null }
```

A song is loaded:

```json
{
  "active": true,
  "playing": true,
  "position": 42.7,
  "duration": 215.0,
  "progress": 0.1986,
  "track": {
    "id": 123456789,
    "title": "Song",
    "artist": "Artist One, Artist Two",
    "artists": ["Artist One", "Artist Two"],
    "album": "Album",
    "duration": 215.0,
    "cover": "https://resources.tidal.com/images/…/640x640.jpg",
    "url": "https://tidal.com/browse/track/123456789"
  },
  "next": { "id": 987654321, "title": "…", "artist": "…", "artists": ["…"], "album": "…", "duration": 180.0, "cover": "…", "url": "…" }
}
```

- `position` and `duration` are seconds; `position` keeps counting between updates while `playing` is true. `progress` is `position / duration` (0 when the length is unknown).
- `next` is `null` when nothing follows.
- New fields may be added; existing ones keep their meaning.

---

## Versions

Themes have no version: unknown keys are ignored, so a theme written today keeps working. The overlay API only ever gains fields.
