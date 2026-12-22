# Jam: direkte Verbindung (Beta) und Discord-Beitritt (Beta) Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Jams übers Internet verbinden Gäste direkt (QUIC über UDP-Hole-Punching, vom Jam-Server vermittelt, Rückfall Tunnel durch den Server), mit Jam-Einstellungen beim Erstellen und im Panel; Discord-Beitritt folgt nach einer Machbarkeitsprobe.

**Architecture:** Der Jam-Server (`jam-proto::relay`) lernt Vermittlung: `Host`-Registrierung, UDP-Proben, `Hosted`/`Peer`/`Incoming`, Tunnel per `Dial`/`Accept`. Der Ersteller betreibt im direkten Modus seinen lokalen Relay (wie im LAN) und leitet QUIC-Streams und Tunnel dorthin. Gäste ersetzen nur den Transport ihrer Session-Verbindung (`Conn` mit geboxtem Reader/Writer); das Jam-Protokoll bleibt gleich.

**Tech Stack:** Rust, tokio, `quinn` 0.11 (rustls 0.23 + ring), `rcgen` (ring), egui 0.31 (gepinnt).

**Spec:** `docs/superpowers/specs/2026-12-23-jam-direct-discord-design.md`

## Global Constraints

- egui, eframe, egui-phosphor Versionen gepinnt; Release-Profil unverändert.
- Kein `unwrap`/`expect` außerhalb von Tests (außer kommentierte Invarianten); `Command::new` nur mit getrennten Args.
- Nie loggen: Code, room_key, Ops im Klartext, Namen, Discord-Payloads. `room_id` und IPs nur auf debug.
- Alles beschränkt: Kanäle, Maps, Verbindungen (Grenzen aus der Spec, Abschnitt „Beschränkungen und Limits“).
- `quinn`/`rcgen` nur im Client (`oxytide`), nie in `jam-proto` oder `jam-server`.
- `cargo clippy --workspace --all-targets -- -D warnings -W clippy::pedantic` grün auf Linux und `--target x86_64-pc-windows-gnu`; `cargo audit`, `cargo deny check` sauber.
- Ohne die Beta-Schalter verhält sich alles wie 1.3.0; settings.json bleibt ladbar (neue Felder mit Default).
- Nichts von einem Jam auf die Platte außer den Vorlieben `cfg.jam_direct`/`cfg.jam_discord`.
- Die laufende Oxytide-Instanz des Nutzers nie anfassen (kein Start des Release-Binaries ohne Demo-/Screenshot-Variablen, kein IPC).
- UI-Texte Englisch; Code-Kommentare Englisch; Commits enden mit `Co-Authored-By: Claude Opus 5.5 <noreply@anthropic.com>`.

## Review Focus

1. Ein Gast hinter NAT, dessen Durchschlag scheitert, landet ohne Zutun im Tunnel und bleibt bei Reconnects dort (Test `a_failed_punch_goes_through_the_tunnel`).
2. Umschalten an/aus mitten im Jam, während Musik läuft: niemand landet im sterbenden Raum, alle sind nach ≤ 5 s im neuen (Test `switching_direct_off_and_on_keeps_everyone`).
3. Fremde, die den lokalen Relay des Erstellers über QUIC/Tunnel erreichen, können keinen Raum anlegen und keinen fremden betreten (Test `the_host_lets_in_only_its_own_room`).
4. Ein 1.3.0-Server lehnt `Host` ab: der Jam läuft normal über den Server weiter (Test `an_old_server_carries_the_jam`, live gegen das veröffentlichte 1.3.0-Binary).
5. Ein Ersteller mit ≥ 8 Gästen im Tunnel wird nicht durch `max_per_ip` ausgesperrt (Test `tunnels_do_not_count_against_the_hosts_address`).

---

### Task 1: Wire-Format für die Vermittlung

**Files:**
- Modify: `jam-proto/src/frame.rs`

**Interfaces:**
- Produces (in `jam_proto::frame`):
  - `pub type Token = [u8; 16];`
  - `ToServer::Host { room: RoomId, claim: Token }` (claim `[0;16]` = neu), `ToServer::Tunnel`, `ToServer::Accept { id: u64 }`
  - `ToClient::Hosting { token: Token, claim: Token }`, `ToClient::Hosted { token: Token }`, `ToClient::Seen { addr: SocketAddrV4 }`, `ToClient::Peer { addr: SocketAddrV4 }`, `ToClient::Incoming { addr: SocketAddrV4 }`, `ToClient::Dial { id: u64 }`
  - `pub const PROBE_MAGIC: &[u8; 4] = b"OXP1";` `pub fn probe(token: &Token) -> [u8; 20]`, `pub fn read_probe(data: &[u8]) -> Option<Token>` (genau 20 B, Magic)
  - `ErrorKind::HostTaken` (neu, am Ende von `ALL`)
- Adressen: 4 B IPv4 + 2 B Port, big-endian.

- [ ] **Step 1: Failing tests** in `frame.rs`: `the_new_messages_read_back` (jede neue Variante encode→decode gleich), `a_probe_is_twenty_bytes_and_only_that` (`read_probe` lehnt 19/21 B und falsches Magic ab), `old_messages_keep_their_bytes` (Hello/Send/Ping/Welcome/… Encoding byte-gleich zu vorher: feste Byte-Vektoren aus dem aktuellen Stand vor der Änderung erzeugen und einfügen).
- [ ] **Step 2:** `cargo test -p jam-proto frame` → FAIL (fehlende Typen).
- [ ] **Step 3:** Implementieren; neue Kind-Bytes hinter die bestehenden.
- [ ] **Step 4:** `cargo test -p jam-proto` → PASS.
- [ ] **Step 5:** Commit „Jam: wire messages for direct connections“.

### Task 2: Vermittlung im Relay

**Files:**
- Modify: `jam-proto/src/relay.rs`, `jam-server/src/main.rs`, `docs/jam-server.md`, `pterodactyl/egg-oxytide-jam-server.json` (nur Beschreibung: UDP)

**Interfaces:**
- Consumes: Task 1.
- Produces:
  - `Relay::serve_udp(&self, socket: tokio::net::UdpSocket)` — liest Proben, schreibt nie zurück.
  - `Limits` neu: `max_probes_per_ip: u32` (20).
  - Ablauf wie Spec „Vermittlung“: erster Frame `Host` → Host-Steuerverbindung (Ping/Pong erlaubt, sonst nichts); `Hello` auf gehosteten Raum → `Hosted{token}` (Host hat Vorrang vor Relay-Raum gleicher Id; `create` auf gehosteten Raum → `RoomExists`), Verbindung bleibt für `Seen`/`Peer`/`Tunnel`; Probe mit Token → `Seen{addr}` an den Probenden; sobald Gast- und Host-Adresse bekannt: `Peer{host}` an Gast, `Incoming{gast}` an Host. `Tunnel` vom Gast → `Dial{id}` (zufällig) an Host → `Accept{id}` (≤ 5 s) → Bytes in beide Richtungen kopieren, `bytes_per_sec` je Richtung, Ende wenn eine Seite schließt oder 30 s Stille.
  - `Accept` mit gültiger id: die Verbindung wird aus `per_ip` herausgerechnet; höchstens `max_members` Tunnel je Host-Raum.
  - Zweites `Host` für belegten Raum ohne passenden `claim` → `Error(HostTaken)`; mit passendem `claim` ersetzt es den alten Host.
  - Offene Tokens ≤ 4 × `max_rooms`, verfallen nach 10 s; Hosts zählen gegen `max_rooms`.
  - IPv4-gemappte Adressen normalisieren; IPv6-Proben ignorieren.
  - `jam-server`: bindet UDP auf jeder `--listen`-Adresse (gleicher Port); scheitert das, warnt er und läuft ohne Vermittlung. Log ohne IPs außer auf debug.

- [ ] **Step 1: Failing tests** (Loopback, echte Sockets, eigener Runtime-Helfer wie in `relay.rs`-Tests): `a_host_is_told_its_token`, `a_guest_of_a_hosted_room_is_told_so`, `probes_introduce_guest_and_host` (beide Proben → `Seen` an beide, `Peer` an Gast mit Host-Adresse 127.0.0.1:port, `Incoming` an Host), `a_tunnel_carries_bytes_both_ways`, `tunnels_do_not_count_against_the_hosts_address` (Limits `max_per_ip: 2`, 4 Tunnel gehen), `a_second_host_needs_the_claim`, `probes_past_the_limit_are_ignored`, `a_hosted_room_wins_over_a_leftover_relay_room`, `the_server_never_answers_a_probe` (UDP-Socket des Testers bekommt in 300 ms nichts).
- [ ] **Step 2:** `cargo test -p jam-proto relay` → FAIL.
- [ ] **Step 3:** Implementieren. Erst-Frame-Weiche in `connection`; Host-/Gast-/Tunnel-Zustände in `State` (beschränkt wie oben).
- [ ] **Step 4:** `cargo test -p jam-proto && cargo test -p jam-server` → PASS.
- [ ] **Step 5:** Docs: UDP freigeben (`ufw allow 7743/udp`), Hinweis Heimnetz-Server → Tunnel. Egg-Beschreibung: „TCP and UDP on the server port“.
- [ ] **Step 6:** Commit „Jam server: introduce peers and carry tunnels“.

### Task 3: Jam-Einstellungen im Raum

**Files:**
- Modify: `src/jam/room.rs`

**Interfaces:**
- Produces: `#[derive(Serialize, Deserialize, Clone, Copy, Debug, Default, PartialEq, Eq)] pub struct Settings { pub direct: bool, pub discord: bool }`; `Room.settings: Settings` mit `#[serde(default)]`; `Op::Settings(Settings)` — nur vom Ersteller wirksam.

- [ ] **Step 1: Failing tests:** `settings_come_from_the_creator_only`, `a_room_from_an_older_app_reads_with_default_settings` (JSON ohne `settings` → `Settings::default()`), `settings_travel_in_a_snapshot`.
- [ ] **Step 2:** `cargo test --bin oxytide jam::room` → FAIL.
- [ ] **Step 3:** Implementieren.
- [ ] **Step 4:** → PASS.
- [ ] **Step 5:** Commit „Jam: settings in the room“.

### Task 4: Session-Transport austauschbar

**Files:**
- Modify: `src/jam/session.rs`

**Interfaces:**
- Produces: `type Writer = Box<dyn AsyncWrite + Send + Unpin>`; `Conn.writer: Writer`; `async fn read_into<R: AsyncRead + Send + Unpin + 'static>(r: R, tx)`; `fn conn_over<R, W>(r, w, member) -> Conn`; `async fn hello_over(r, w, room, create, clock) -> Result<(Conn, Welcome), Refused>` (der Teil von `connect` nach dem Verbindungsaufbau). Verhalten unverändert.

- [ ] **Step 1:** Bestehende Session-Tests als Absicherung laufen lassen: `cargo test --bin oxytide jam::session` → PASS (Ausgangslage notieren).
- [ ] **Step 2:** Umbau; `connect` nutzt `hello_over`.
- [ ] **Step 3:** Gleicher Testlauf → PASS, gleiche Anzahl.
- [ ] **Step 4:** Commit „Jam: a session's connection over any stream“.

### Task 5: Direkte Verbindung (QUIC, Host-Link, Gast-Weg)

**Files:**
- Create: `src/jam/direct.rs`
- Modify: `src/jam/mod.rs`, `Cargo.toml` (`quinn = { version = "0.11", default-features = false, features = ["runtime-tokio", "rustls-ring"] }`, `rcgen = { version = …, default-features = false, features = ["ring"] }`, `rustls` direkt falls für den Verifier nötig)

**Interfaces:**
- Consumes: Task 1/2 (Nachrichten), Task 4 (`hello_over`, `Writer`).
- Produces:
  - `pub struct HostLink` — `HostLink::open(server: &(String, u16), room: RoomId, relay_port: u16, allowed: Allowed) -> Result<HostLink, Unsupported|String>`; hält Steuerverbindung (Ping 1 s), probt alle 15 s, stanzt bei `Incoming` (10 × 1-Byte-Paket im Abstand 100 ms), nimmt QUIC-Bi-Streams und `Dial`s an, prüft den ersten Frame (`Hello` mit Raum in `allowed`, `create == false`), leitet dann roh an `127.0.0.1:relay_port`. Höchstens `max_members` eingehende Wege gleichzeitig. `Drop` meldet ab.
  - `pub type Allowed = Arc<Mutex<Vec<RoomId>>>` (≤ 2, wie `LAN_ROOMS`).
  - `pub enum Path { Direct, Tunnel, Lan }`
  - `pub async fn reach(server_conn: (OwnedReadHalf, OwnedWriteHalf), token: Token, room: RoomId, cache: &mut Option<quinn::Connection>, punch: bool) -> Result<(Box<dyn AsyncRead…>, Writer, Path), String>` — LAN-Suche und Vermittlung parallel; Probe alle 250 ms bis `Seen`+`Peer` (max 3 s); QUIC bis 5 s; sonst `Tunnel` auf derselben Server-Verbindung. `punch == false` (nach einem Fehlschlag in dieser Session) geht direkt in den Tunnel.
  - QUIC: ALPN `oxytide-jam/1`, Zertifikat pro `HostLink` per `rcgen`, Client-Verifier akzeptiert jedes Zertifikat (Kommentar mit Begründung aus der Spec), Idle-Timeout 15 s, Keep-alive 5 s.

- [ ] **Step 1: Failing tests** (Loopback, echter Relay aus Task 2 + kleiner Relay als lokaler Raum): `a_guest_reaches_the_host_over_quic`, `a_failed_punch_goes_through_the_tunnel` (`punch: false`), `the_host_lets_in_only_its_own_room` (fremde Raum-Id und `create: true` werden geschlossen), `the_host_takes_no_more_than_its_room_holds`, `a_link_ends_with_its_host` (HostLink droppen → Gast-Verbindung endet).
- [ ] **Step 2:** `cargo test --bin oxytide jam::direct` → FAIL.
- [ ] **Step 3:** Implementieren.
- [ ] **Step 4:** → PASS; `cargo deny check` und `cargo audit` → sauber.
- [ ] **Step 5:** Commit „Jam: direct connections over QUIC, with a tunnel to fall back on“.

### Task 6: Direkter Modus in der Session

**Files:**
- Modify: `src/jam/session.rs`, `src/jam/lan.rs` (falls `find` mit kürzerer Zeit gebraucht)

**Interfaces:**
- Consumes: Task 3 (`Settings`, `Op::Settings`), Task 5.
- Produces:
  - `Start.settings: Settings`.
  - `JamCmd::Settings(Settings)` (nur Ersteller wirkt), `JamEv::Path(Path)`, `JamEv::DirectUnsupported`.
  - Ersteller mit `direct` und Server: `LanHost` (Limits `max_per_ip = max_members`) + `HostLink`; eigene Verbindung an den lokalen Relay; `the_host()` wahr; Gäste mit `LAN_GIVE_UP`.
  - `HostLink::open` → `Unsupported` (alter Server): normaler Server-Raum, `Settings.direct = false`, `JamEv::DirectUnsupported`.
  - Gast: `connect` erkennt `Hosted{token}` → `direct::reach` → `hello_over`; `Welcome` direkt → normaler Raum (Cache verwerfen).
  - Umschalten an/aus in der Reihenfolge der Spec; Gäste reagieren auf `Op::Settings` mit geänderter `direct` vom Ersteller mit `lose()` (sofortiger Reconnect, Versuch 0 ohne Wartezeit).
  - Kick im direkten Modus: neue Raum-Id in `Allowed` und `LanHost`, zweiter `HostLink` für sie vor `Kicked`/`Rekey`; alter wird nach `LINGER` abgemeldet.

- [ ] **Step 1: Failing tests:** `a_direct_jam_takes_two_guests`, `switching_direct_off_and_on_keeps_everyone` (Musik-Zustand `Playing` bleibt, alle Mitglieder wieder `server_no.is_some()` in ≤ 5 s), `a_kick_in_a_direct_jam_moves_the_others`, `an_old_server_carries_the_jam` (Relay-Testvariante, die `Host` ablehnt wie 1.3.0: Verbindung zu), `guests_of_a_direct_jam_give_up_when_its_host_is_gone`.
- [ ] **Step 2:** `cargo test --bin oxytide jam::session` → FAIL.
- [ ] **Step 3:** Implementieren.
- [ ] **Step 4:** `cargo test --workspace` → PASS.
- [ ] **Step 5:** Commit „Jam: the direct mode in the session“.

### Task 7: Einstellungen in der App (Dialog, Panel, BETA)

**Files:**
- Modify: `src/config.rs` (`jam_direct`, `jam_discord`, Default false, Test für alte settings.json), `src/app.rs` (`Dialog::JamStart { name: String, server: String, direct: bool, discord: bool }`), `src/app/jam.rs`, `src/app/jam_view.rs`, `src/ui.rs` (`pub fn beta(ui: &mut Ui)`), `docs/jam-server.md`

**Interfaces:**
- Consumes: Task 6.
- Produces: „Start a jam“ öffnet immer `JamStart` (Name-Feld nur wenn `cfg.jam_name` leer; Server vorbelegt aus `cfg.jam_server`; Schalter vorbelegt aus `cfg.jam_direct`/`cfg.jam_discord`; Texte und Ausgrau-Regeln wortgleich aus der Spec Teil 1). „Join from Discord“ bleibt bis Task 9 sichtbar, aber ausgegraut mit Hilfe „Coming soon“. Panel-Abschnitt „Settings“ mit beiden Schaltern (Ersteller bedienbar, sonst nur Anzeige) und Weg-Zeile („Direct“ / „Through the server“ / „Local network“; „Via server“ im normalen Modus); Hinweis beim Ersteller „The jam lives on your computer while this is on.“; Toast bei `DirectUnsupported`: „This server can't connect you directly yet, so it carries the jam“.

- [ ] **Step 1: Failing tests:** `old_settings_have_the_beta_switches_off` (config), `starting_takes_the_dialogs_settings` (reine Funktion, die aus Dialog-Werten `Start`-Teile macht), `direct_needs_a_server` (Ausgrau-Regel als reine Funktion).
- [ ] **Step 2:** → FAIL. **Step 3:** Implementieren. **Step 4:** `cargo test --bin oxytide` → PASS.
- [ ] **Step 5:** Screenshots (Debug-Build, `OXYTIDE_SHOT_DIALOG=jamstart`, `OXYTIDE_SHOT_JAMTAB`) ansehen: Dialog, Panel, BETA-Pille.
- [ ] **Step 6:** Commit „Jam: start dialog and settings, with beta badges“.

### Task 8: Live-Test

- [ ] Lokaler Server (frisch gebaut, `--listen 127.0.0.1:…`, UDP an) + 3 Demo-Instanzen (`scratchpad/jamA|B|C`), Ersteller mit „Connect directly“. Sync-Messung mit `scratchpad/sync.py` nach Beitritt, Pause, Seek, Next; Ziel wie bisher (≤ 1 ms nach Aktionen).
- [ ] Umschalten an/aus mitten im Lied; Kick im direkten Modus.
- [ ] Erzwungener Tunnel (Debug-Hook `OXYTIDE_JAM_NO_PUNCH=1`, nur Debug-Builds): Panel zeigt „Through the server“, Sync gleich gut.
- [ ] Gegen das veröffentlichte `oxytide-jam-server-linux-x86_64` v1.3.0: Toast + normaler Jam.
- [ ] Alle selbst gestarteten Prozesse per PID beenden. Ledger: Messwerte.

### Task 9: Discord (gesperrt bis zur Probe)

**STOP vor dem Bau:** Die Spec verlangt erst die Probe (Wegwerf-Activity mit Party + `secrets.join`, ohne Knopf) auf dem echten Discord-Status des Nutzers, angesehen von einem zweiten Konto. Das braucht das ausdrückliche OK des Nutzers. Ohne OK oder wenn Discord keinen Beitreten-Knopf zeigt: Task 9 nicht bauen, dem Nutzer berichten. Mit OK und sichtbarem Knopf: eigener Plan-Nachtrag für Teil 3 der Spec (IPC, Secret, Join/Request-Dialoge, Link-Handler, Kick schaltet `discord` aus).
