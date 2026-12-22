# Jam: gemeinsam hören

Stand: 2026-12-22 · Status: freigegeben

## Wozu

Freunde sollen in Oxytide gemeinsam dasselbe hören, so wie bei Spotify Jam.
Einer öffnet einen Raum und bekommt einen 16-stelligen Code. Wer den Code in
seinem Oxytide eingibt, ist im Raum. Alle hören denselben Song an derselben
Stelle. Jeder darf Play/Pause drücken, spulen, Songs wechseln und die
gemeinsame Warteschlange ändern.

„Dezentral“ heißt hier: Entweder gibt es gar keinen Server (im LAN), oder man
nutzt einen eigenen kleinen Server. Den kann jeder selbst aufsetzen und trägt
ihn dann im Client ein. Es gibt keinen zentralen Dienst des Projekts und auch
keinen fremden Vermittler.

Die Synchronisation soll so latenzarm wie möglich sein. Ein Songwechsel
wartet, bis alle genug gepuffert haben.

## Ziele

- Raum öffnen, 16-stelligen Code bekommen, per Code beitreten.
- Zwei Betriebsarten:
  - **LAN ohne Server.** Die Clients finden sich per Broadcast. Der Client des
    Erstellers spielt den Server.
  - **Internet über einen eigenen Relay-Server.** Seine Adresse steht in den
    Settings.
- Eigenständige Server-Binary `oxytide-jam-server`:
  - statisch gelinkt, keine Laufzeit-Abhängigkeiten, keine Config-Datei nötig;
  - gebaut für Linux x86_64, aarch64, armv7 und riscv64;
  - gebaut für Windows x86_64 und, falls baubar, aarch64.
- Gemeinsame Warteschlange. Alle Teilnehmer sind gleichberechtigt beim Abspielen.
- Der Ersteller kann Leute rauswerfen. Rausgeworfene kommen mit dem alten
  Code nicht wieder rein.
- Songwechsel und Start warten, bis alle bereit sind. Danach startet ein
  gemeinsamer Zeitpunkt auf einer abgeglichenen Uhr.
- Alle Nachrichten sind Ende-zu-Ende verschlüsselt. Der Server kann nicht
  lesen, wer was hört.

## Nicht-Ziele

- Kein Audio zwischen den Teilnehmern. Jeder streamt mit seinem eigenen
  TIDAL-Account. Ohne Abo kann man nicht teilnehmen.
- Kein Hole-Punching, keine fremden Relays, keine DHT.
- Kein Chat, keine Reaktionen, keine Abstimmungen.
- Keine Rollen außer „Ersteller“. Es gibt keine Gäste mit weniger Rechten.
- Kein macOS-Build des Servers. Oxytide selbst läuft dort auch nicht.
- Kein Einladungslink über ein URL-Schema. Kann später kommen.

## Anti-Ziele (wäre ein Fehlschlag, selbst wenn es technisch läuft)

- Der Server oder ein Mitlauscher im Netz sieht, welche Songs gehört werden.
- Oxytide speichert lokal, was im Jam gehört wurde. Das widerspricht der
  Regel „kein Tracking ohne Zustimmung“.
- Der TIDAL-Name oder Account-Daten werden automatisch an andere gesendet.
- Tokens, Codes oder Schlüssel landen im Log.
- Ein Teilnehmer bringt den Audio-Callback zum Allozieren oder Blockieren.
- Ein böswilliger Client kann den Server mit Speicher oder Verbindungen fluten.
- Der Jam verändert das normale Verhalten ohne Jam.

## Rahmen (bestehende Regeln des Projekts)

- Ohne Jam bleiben Funktion und UI exakt gleich.
- `settings.json` bleibt kompatibel. Es kommen nur neue Felder mit Defaults
  dazu. IPC und CLI werden nur erweitert.
- Kein `unwrap`/`expect` außerhalb von Tests. Alles hat feste Grenzen.
  `cargo clippy --workspace --all-targets -- -D warnings -W clippy::pedantic`
  läuft sauber, auf Linux und mit `--target x86_64-pc-windows-gnu`. Mit dem
  Workspace laufen Tests auch als `cargo test --workspace`. Ohne `--workspace`
  würden nur `oxytide` geprüft.
- `cargo audit` und `cargo deny check` bleiben sauber. Neue Lizenzen müssen in
  `deny.toml` erlaubt sein.
- egui, eframe und egui-phosphor bleiben auf ihren gepinnten Versionen.
- Das Release-Profil bleibt unverändert.
- Der Audio-Callback bleibt ohne Allokation, Locks und I/O.

## Ansätze

| Ansatz | Kurz | Abwägung |
|---|---|---|
| **A: eigener Relay-Server + LAN-Modus (gewählt)** | Clients verbinden sich nur nach außen mit einem kleinen Server, den jeder betreiben kann. Im LAN spielt der Client des Erstellers den Server. | Läuft hinter jedem Router, auch hinter CGNAT oder DS-Lite. Kein schweres neues Framework. Fürs Internet braucht es einen erreichbaren Server. |
| B: reines P2P, der Host öffnet einen Port | Freunde geben IP und Code ein. | Scheitert oft an CGNAT oder DS-Lite, und ohne Portfreigabe geht es gar nicht. Der Code allein reicht nicht. |
| C: iroh (QUIC mit Hole-Punching) | Meist auch ohne Portfreigabe. | Nutzt standardmäßig fremde n0-Relays. Viele neue Abhängigkeiten, die `deny` und `audit` sowie den Windows-Build belasten. |

Der Nutzer hat A gewählt. A ist als einziger Ansatz klein, robust und erfüllt beide
Bedeutungen von „dezentral“.

## Entscheidungen des Nutzers

- Ansatz A.
- Der Server ist eine einzelne Binary mit allem Nötigen und wird für alle
  gängigen Architekturen neben x86 gebaut.
- Die Warteschlange ist gemeinsam:
  - Der Raum startet mit der Queue des Erstellers.
  - Jeder kann anhängen, als nächstes einreihen, sofort abspielen, entfernen
    und umsortieren.
  - Beim Beitreten wird die eigene Queue gesichert. Beim Verlassen kommt sie
    zurück.
- Alle dürfen Play/Pause, Spulen und Skippen.
- Gleichzeitige Aktionen ordnet mit Server der Server, im LAN der Client des
  Erstellers.
- Wer geht:
  - Mit Server läuft der Raum weiter, solange jemand drin ist.
  - Im LAN endet er, wenn der Ersteller geht.
- Synchron bleiben:
  - Uhrabgleich per Ping.
  - Wer später beitritt, springt an die aktuelle Stelle.
  - Wer zu weit danebenliegt, wird nachgezogen.
- Ein Song ist im eigenen Land nicht verfügbar: Hinweis und Stille bis zum
  nächsten Song.
- Shuffle und Repeat gelten für den ganzen Raum. Autoplay holt nur ein Client.
- Lokal bleiben EQ, Lautstärke, Klangqualität und Lyrics-Anzeige.
- **Geändert gegenüber dem Gespräch:** Crossfade sollte ursprünglich auch lokal
  bleiben. Im Jam ist es jetzt aus, siehe Abschnitt Crossfade. Vom Nutzer
  bestätigt.
- Die Anzeige:
  - Jam-Panel mit kopierbarem Code, Teilnehmern und Verlassen-Knopf.
  - In der Queue steht, wer einen Song hinzugefügt hat.
- Der Name im Raum kommt aus einem Settings-Feld, nie vom TIDAL-Account.
- Der Ersteller kann Leute rauswerfen. Dabei bekommt der Raum einen neuen Code,
  siehe Rauswerfen. Vom Nutzer bestätigt.
- Vor einem Songwechsel wird gewartet, bis jeder genug gepuffert hat.
- So latenzarm wie möglich.

## Entwurf

### Teile

```
Cargo-Workspace
├── oxytide            (bestehend, GUI-Client)  ── nutzt jam-proto, neues Modul src/jam/
├── jam-proto/         (neu, lib)  Rahmen-Format, Server-Nachrichten, Relay-Logik (tokio)
└── jam-server/        (neu, bin)  oxytide-jam-server: CLI um die Relay-Logik aus jam-proto
```

- Die Relay-Logik liegt in `jam-proto`.
  - Der Server benutzt sie.
  - Der GUI-Client benutzt sie im LAN-Modus, damit der Client des Erstellers
    der Server ist.
  - So gibt es nur eine Implementierung.
- `jam-proto` und `jam-server` hängen nur ab von:
  - tokio mit `net`, `rt`, `time`, `sync`, `macros`;
  - serde und serde_json, oder ein kompaktes Binärformat. Das wählt der Builder.
  - log.
- Krypto liegt nur im Client. Der Server sieht nur undurchsichtige Bytes.
- Beim GUI-Client kommt das tokio-Feature `net` dazu.

### Code und Schlüssel

- 16 Zeichen Crockford-Base32 = 80 Bit Zufall aus `getrandom`.
  - Angezeigt als `XXXX-XXXX-XXXX-XXXX`.
  - Bei der Eingabe zählen Groß- und Kleinschreibung nicht. Bindestriche und
    Leerzeichen sind egal. `O` wird als `0` gelesen, `I` und `L` als `1`.
- Aus dem Code werden per HKDF-SHA256 zwei Werte abgeleitet:
  - `room_id` (16 Byte, Info `oxytide-jam/1 room`) geht an den Server;
  - `room_key` (32 Byte, Info `oxytide-jam/1 key`) verlässt den Client nie.
- Jede Nachricht wird mit `XChaCha20Poly1305` und `room_key` verschlüsselt.
  `src/download/crypto.rs` nutzt das schon.
  - Die Nonce sind 24 zufällige Byte pro Nachricht. Sie hängt nicht von
    Nummern ab, die der Server vergibt. Der Server ist im Bedrohungsmodell der
    Gegner und könnte Nummern doppelt vergeben.
  - Im verschlüsselten Inhalt stehen Absender-ID und Zähler. Die Absender-ID
    sind 8 zufällige Byte, die der Client pro Raum selbst würfelt. Der Zähler
    zählt pro Absender.
  - Empfänger verwerfen Nachrichten mit schon gesehenem oder älterem Zähler
    desselben Absenders. Das schützt gegen Replays durch den Server.
  - Die Server-Nummer `from` dient nur zur Anzeige und für Join/Leave. Die
    Zuordnung Server-Nummer zu Absender-ID steht im `Hello`-Op.
  - Bei einem neuen Raumschlüssel gibt es eine neue Epoche.
- Den Code nie loggen. Die `room_id` ist kein Geheimnis, wird aber auch nicht
  geloggt.
- Jeder Teilnehmer erzeugt pro Raum ein X25519-Schlüsselpaar und schickt den
  öffentlichen Schlüssel verschlüsselt im Raum herum. Das wird nur für das
  Rauswerfen gebraucht, siehe unten.
  - Neue Abhängigkeit: `x25519-dalek` (BSD-3-Clause, schon erlaubt).

**Bedrohungsmodell:**
- Geschützt ist gegen:
  - den Server;
  - Mitlauscher im Netz;
  - Leute ohne Code, gegen die 80 Bit genügen;
  - Rausgeworfene.
- Nicht geschützt ist gegen Teilnehmer, die den Code haben und absichtlich
  Unsinn senden. Sie gelten als Freunde.
- Server und LAN-Teilnehmer sehen IP-Adressen. Das steht im Jam-Dialog als
  Hinweis.

### Rahmen und Server-Protokoll (jam-proto)

**Rahmen**
- TCP mit `TCP_NODELAY`.
- Jeder Rahmen ist `u32`-Länge plus Inhalt, höchstens 64 KiB.

**Client an Server**
- `Hello { proto_version, room_id, create: bool }`
- `Send { ciphertext }`
- `Ping { client_time }`

**Server an Client**
- `Welcome { member, members: [(member, joined_seq)], server_time }`
- `Joined { member }` und `Left { member }`
- `Deliver { seq, from, ciphertext }`
  - `seq` ist eine streng steigende Nummer pro Raum.
  - Der Absender bekommt seine eigene Nachricht auch zurück.
  - So ist die Reihenfolge bei allen gleich.
- `Pong { client_time, server_time }`
- `Error { kind }`, mit `kind` aus:
  - `NoSuchRoom`
  - `RoomExists`
  - `RoomFull`
  - `ServerFull`
  - `TooOld`
  - `TooNew`
  - `RateLimited`

**Ablauf**
- `Hello` muss innerhalb von 5 s kommen, sonst wird getrennt.
- `create:true` legt den Raum an. Gibt es ihn schon, folgt `RoomExists`, und
  der Client würfelt einen neuen Code.
- `create:false` ohne bestehenden Raum ergibt `NoSuchRoom`. Die UI zeigt dann
  „Kein Raum mit diesem Code auf diesem Server“.
- Die Mitglieds-Nummer vergibt der Server, aufsteigend pro Raum.
- Ein Raum verschwindet, sobald der letzte Teilnehmer weg ist.
- Wer 5 s lang nichts sendet, auch keinen `Ping`, wird getrennt. Clients
  pingen jede Sekunde. Ein weggebrochener Koordinator blockiert den Raum also
  höchstens kurz.
- **Wiederverbinden:** Fällt die Verbindung weg, spielt der Client lokal
  einfach weiter. Er verbindet sich automatisch mit demselben Code neu.
  - Versuche nach 0,5, 1, 2, 4 und 8 s, danach alle 10 s, höchstens 2 min lang.
  - Nach dem Wiederverbinden holt er sich einen Snapshot und richtet sich neu
    aus.
  - Er bekommt eine neue Server-Nummer. Seine Absender-ID und sein Name
    bleiben gleich. So erkennen ihn die anderen wieder, und die
    Ersteller-Rolle bleibt bei ihm, wenn er Ersteller war.
  - Nach 2 min ohne Erfolg: Hinweis „Verbindung zum Jam verloren“, und die
    eigene Queue kommt zurück.
- **Ersteller beim Wiederverbinden:**
  - Ein Raum mit ihm als einzigem Mitglied kann inzwischen verschwunden sein.
    Dann legt er ihn mit `create:true` und demselben Code neu an.
  - Hatte schon jemand anderes den Raum neu angelegt, tritt er normal bei.

**Server-Uhr**
- `server_time` ist eine monotone Uhr des Servers in µs. Sie ist die
  gemeinsame Raumzeit.
- Im LAN ist es die Uhr des Erstellers.

**Grenzen (Default, per CLI änderbar)**
- höchstens 16 Teilnehmer pro Raum;
- höchstens 256 Räume;
- höchstens 8 Verbindungen pro IP;
- höchstens 50 Rahmen pro Sekunde und Verbindung;
- Warteschlangen pro Verbindung sind beschränkt. Wer nicht mitliest, wird
  getrennt.

**Ersteller und Koordinator**
- Der Server weiß nichts von Rollen. Er kennt nur Räume, Verbindungen und
  Reihenfolge.
- Wer Ersteller ist, steht im verschlüsselten Raumzustand, als Absender-ID.
- Ist der Ersteller länger als die Wiederverbinden-Frist weg, rückt das
  Mitglied mit dem ältesten gültigen `Hello` im Raumzustand nach. Es wird
  Ersteller und Koordinator.

### Server-Binary `oxytide-jam-server`

```
oxytide-jam-server [--listen ADDR]... [--max-rooms N] [--max-members N] [--max-per-ip N]
                   [--version] [--help]
Default: --listen [::]:7743   (IPv6 + IPv4, falls das System Dual-Stack kann; sonst 0.0.0.0:7743)
```

- Loggt auf stderr: Start, Bind-Adresse, Zahl der Räume und Verbindungen alle
  10 min. IPs nur auf `debug`. Default `RUST_LOG=info`.
- Beendet sich bei SIGTERM oder Ctrl-C sauber.
- Builds:
  - `cargo zigbuild --release` für `x86_64`, `aarch64` und `riscv64gc` als
    `-unknown-linux-musl`, dazu `armv7-unknown-linux-musleabihf`;
  - `x86_64-pc-windows-gnu`;
  - `aarch64-pc-windows-gnullvm`, nur wenn es baubar ist. Sonst weglassen und
    dem Nutzer sagen.
- Jedes Release bekommt diese Binaries als Assets plus Prüfsummen in
  `SHA256SUMS`. Die Namen sind:
  - `oxytide-jam-server-linux-x86_64`
  - `oxytide-jam-server-linux-aarch64`
  - `oxytide-jam-server-linux-armv7`
  - `oxytide-jam-server-linux-riscv64`
  - `oxytide-jam-server-windows-x86_64.exe`
  - `oxytide-jam-server-windows-aarch64.exe`
- Der Self-Updater sucht sein Asset über den **exakten** Namen
  (`asset_name()` in `src/update.rs`). Installierte Clients ziehen die
  Server-Binaries also nicht versehentlich. Daran darf sich nichts ändern.
- `docs/jam-server.md` erklärt:
  - die Einrichtung mit systemd-Unit;
  - die Portfreigabe;
  - die Firewall;
  - das Bedrohungsmodell in zwei Sätzen.

### LAN-Modus

- Ohne eingetragene Server-Adresse lauscht der Client des Erstellers auf TCP
  `[::]:7743`.
  - Ist der Port belegt, nimmt er einen freien Port.
  - Er nutzt dieselbe Relay-Logik aus `jam-proto`.
- Ein Beitretender sendet per UDP-Broadcast an Port 7744 „wer hat `room_id`?“,
  dazu Multicast `ff02::1` für IPv6.
  - Der Ersteller antwortet mit seinem TCP-Port.
  - Kommt nach 2 s keine Antwort: „Kein Raum mit diesem Code im Netz gefunden“.
- Die Antwort ist nur für den gültig, der die `room_id` kennt. Fremde im LAN
  erfahren nur, dass es einen Jam gibt.
- Geht der Ersteller, endet der Raum. Alle anderen bekommen ihre Queue zurück
  und sehen den Hinweis „Jam beendet“.
  - Ausnahme: Er war nur kurz weg, etwa durch einen WLAN-Wackler. Bis zu 15 s halten die anderen den Raum offen und versuchen
    wiederzuverbinden.
- Die `room_id` geht im LAN offen per Broadcast raus. Wer nur sie kennt, kann
  verbinden, aber nichts entschlüsseln. Solche Verbindungen zählen nicht als
  Mitglied: Mitglied ist nur, wer ein gültig entschlüsseltes `Hello`-Op
  gesendet hat. So kann ein Fremder Songwechsel nicht verzögern.
- Windows fragt beim ersten Lauschen nach der Firewall. Der Hinweis dazu steht
  im Dialog.

### Raumzustand

Jeder Client hält eine vollständige Kopie des Raumzustands. Ändern darf ihn
nur ein **Op**, also eine verschlüsselte Nachricht. Alle wenden die Ops in der
`seq`-Reihenfolge des Servers an. Deshalb ist der Zustand überall gleich.

```
Room {
  epoch, members: [Member { no, name, pubkey }], creator: no, coordinator: no,
  queue: [Entry { entry_id: (member, counter), track: TrackMeta, added_by: no }],   // höchstens 1000
  current: Option<entry_id>, shuffle: bool, shuffle_seed, repeat,
  play: Paused { pos } | Preparing { entry, pos, ready: set<no>, deadline } |
        Playing { entry, pos_at_anchor, anchor_room_time },
}
```

`TrackMeta` enthält, was die UI ohne eigene Anfrage braucht: ID, Titel,
Künstler, Album, Cover-ID, Länge und Explicit-Flag. Der Stream kommt immer vom
eigenen Account.

**Ops (alle beziehen sich auf `entry_id`, nicht auf Indizes)**
- `Add { entries, after: Option<entry_id> | End }`
- `Remove { entry }`
- `Move { entry, after }`
- `PlayEntry { entry, pos }`
- `Pause { pos }`
- `Resume { at_room_time, pos }`
- `Seek { pos, at_room_time }`
- `Next`
- `Prev`
- `SetShuffle`
- `SetRepeat`
- `Ready { entry }`
- `Unavailable { entry }`
- `Start { entry, at_room_time, pos }`
- `Hello { name, pubkey }`

Bezieht sich ein Op auf einen Eintrag, den es nicht mehr gibt, wird er
ignoriert.

Ops, die auf den laufenden Song wirken, tragen den Eintrag mit, den der Absender
für aktuell hält, als `expect: entry_id`. Das sind `Next`, `Prev`, `Pause`,
`Resume` und `Seek`. Stimmt `expect` beim Anwenden nicht mehr, wird der Op
ignoriert.
- Beispiel: Zwei drücken gleichzeitig Skip. Es wird nur ein Song übersprungen.
- Beispiel: Ein später Seek trifft keinen anderen Song.

Jede Vorbereitung bekommt eine eigene ID, nämlich die `seq` des auslösenden Ops
(`prep`). `Ready`, `Unavailable` und `Start` tragen diese `prep`. Ops mit einer
alten `prep` werden ignoriert. So zählt ein altes `Ready` nicht, wenn derselbe
Song neu gestartet wird.

Ergänzungen zur Liste oben:
- `Advanced { from, to, anchor_room_time }`: Der Koordinator hält damit einen
  nahtlosen Übergang fest. Das löst **kein** Preparing aus.
- `Kicked { sender_id }` und `Rekey { per_member: [(sender_id, sealed_code)] }`:
  siehe Rauswerfen.
- `Hello` trägt zusätzlich die Absender-ID und die eigene Latenz:
  Netz-Einweglatenz plus Ausgabe-Latenz des Geräts plus `jam_offset_ms`. Jeder
  Client aktualisiert sie per `Latency { ms }` höchstens alle 10 s, und nur bei
  einer Änderung von mehr als 10 ms.
- `Ready` trägt die genaue Songlänge aus dem Decoder in ms. `Track.duration`
  hat nur ganze Sekunden.

**Beitritt**
- Ein Neuer sendet `Hello`.
- Der Koordinator schickt ihm einen Snapshot des Raumzustands und dazu die
  `seq`, bis zu der der Snapshot gilt. Der Snapshot ist mit dem
  Raumschlüssel verschlüsselt, bei Bedarf in mehreren Rahmen.
- Der Neue puffert, was danach kommt, und wendet es an.

**Koordinator**
- Das ist der Ersteller, oder wer nach ihm nachgerückt ist.
- Er sendet:
  - Snapshots;
  - `Start`, wenn alle bereit sind;
  - die Autoplay-Ergänzung, wenn die Queue zu Ende geht.

### Ablauf eines Songwechsels (der wichtigste Teil für Latenz)

1. Jemand löst einen Wechsel aus, also `PlayEntry`, `Next` oder `Prev`. Damit
   steht der Raum auf `Preparing`.
2. Jeder Client lädt den Song pausiert, also `AudioCmd::Load` mit
   `play: false` und `start_at: pos`.
3. Sobald genug gepuffert ist, sendet er `Ready`. Das ist mindestens
   `JAM_READY_SECS` (2 s), oder der ganze Song, wenn er kürzer ist oder im
   Cache liegt. Kann er den Song nicht laden, sendet er `Unavailable`.
4. Der Koordinator sendet `Start { prep, at_room_time = now + Vorlauf }`,
   sobald alle Mitglieder bereit oder nicht verfügbar sind, spätestens nach 5 s.
   - Mitglieder sind nur die mit gültigem `Hello`.
   - Der Vorlauf ist die größte gemeldete Latenz der Mitglieder plus 30 ms,
     höchstens 500 ms. Er gilt genauso für `Resume` und `Seek`.
   - Die gemeldete Latenz ist Netz plus Ausgabe. Wer Bluetooth nutzt, hat
     einen größeren Wert, und sein Client startet entsprechend früher.
   - Haben alle `Unavailable` gemeldet, geht es sofort zum nächsten Eintrag.
   - Wer nach Ablauf der Frist noch lädt, steigt später an der richtigen
     Stelle ein.
5. Jeder Client rechnet `at_room_time` in seine lokale Uhr um. Die Audio-Engine
   startet dann sample-genau, mit dem neuen Befehl
   `AudioCmd::StartAt { at: Instant, pos }`.
   - Der Start wird im Engine-Thread geplant, nicht im UI-Tick, weil der nur
     etwa auf 16 ms genau ist.
   - Die Engine zieht ihre Ausgabe-Latenz ab. Die kommt aus
     `cpal::OutputCallbackInfo::timestamp()`, also playback minus callback.
     Bisher ignoriert `src/audio/output.rs` das.
   - **Erster Prüfschritt im Plan:** Klären, ob diese Werte unter
     ALSA/PipeWire und WASAPI brauchbar sind. Sind sie es nicht, gilt eine
     feste Schätzung, und `jam_offset_ms` ist der Rückfall.
   - Dazu kommt ein lokaler Ausgleich in ms aus den Settings, für
     Bluetooth-Kopfhörer und Ähnliches.

**Nahtloser Übergang zum nächsten Song**
- Alle Clients laden den nächsten Eintrag schon vorher, wie bisher beim
  Gapless-Preload.
- Die Engine wechselt am Songende von selbst. Weil alle synchron sind,
  wechseln alle gleichzeitig.
- Das Songende kommt aus der **Raumuhr**: Anker plus genaue Länge aus `Ready`.
  Es hängt nicht an der Engine des Koordinators. So geht es auch weiter, wenn
  der Song beim Koordinator selbst nicht verfügbar ist.
- Der Koordinator hält den Wechsel per `Advanced` fest. Der Raumzustand stimmt
  dann mit dem Gehörten überein, ohne dass jemand anhält.
- Wechselt die Samplerate zwischen zwei Songs, öffnet die Engine das Gerät neu.
  Das hängt von der Qualität pro Person ab und kostet Zeit. Nach jedem
  Neuöffnen richtet der Client sich sofort neu aus.

**Crossfade**
- Im Jam ist Crossfade aus, und es läuft nur gapless.
- Grund: Jeder hat eine eigene Crossfade-Einstellung. Dann würde jeder den
  nächsten Song zu einer anderen Zeit starten.
- Nach dem Jam gilt wieder die eigene Einstellung.

### Synchron halten

**Uhrabgleich**
- Pings im Sekundentakt.
- Der Offset kommt aus den 8 letzten Proben mit der kürzesten Laufzeit, wie
  bei NTP.

**Abweichung prüfen**
- Jede Sekunde vergleicht der Client:
  - die Position aus der Engine, also gespielte Frames plus Zeitstempel, mit
  - der Sollposition des Raums: `pos_at_anchor + (room_now − anchor)`.
- Ist die Abweichung größer als 80 ms, springt der Client leise per Seek nach.
  Er meldet das nicht, es ist eine rein lokale Korrektur.
  - Danach prüft er 3 s lang nicht. Sonst würde ein ungenauer Seek jede
    Sekunde einen neuen auslösen.
  - Landet der Seek zweimal hintereinander daneben, wird der Restfehler
    beim nächsten Seek mit eingerechnet.
- Quarzdrift (etwa 3 ms/min) sammelt sich langsam an. Sie wird deshalb nur
  selten nachgezogen.

**Pause, Weiter, Spulen**
- `Pause` gilt sofort, sobald es ankommt.
- `Resume` und `Seek` tragen `at_room_time = Absender-now + Vorlauf`. Jeder
  Client plant sie per `StartAt`. Es gibt kein Warten auf Ready.
  - Der Puffer ist bei Resume meist da.
  - Bei Seek in einen nicht gepufferten Bereich steigt der Client verspätet
    ein und wird nachgezogen.

### Rauswerfen

1. Der Ersteller wählt im Panel bei einem Teilnehmer „Rauswerfen“.
2. Sein Client erzeugt einen **neuen Code** und legt damit einen neuen Raum
   an. Im LAN übernimmt er den neuen Code in seinem lokalen Relay.
3. Er schickt jedem verbliebenen Mitglied den neuen Code einzeln
   verschlüsselt: X25519 von Ersteller und Mitglied, daraus per HKDF ein
   Schlüssel für XChaCha20Poly1305. Der Rausgeworfene bekommt keinen.
4. Er sendet im alten Raum `Kicked { sender_id }`. Der Rausgeworfene erfährt
   so, was passiert ist.
5. Alle wechseln in den neuen Raum. Der Ersteller schickt dort den Snapshot.
6. Das Panel zeigt den neuen Code. Wer Freunde nachholen will, gibt den neuen
   Code weiter.
7. Der Rausgeworfene sieht „Du wurdest aus dem Jam entfernt“ und bekommt seine
   Queue zurück. Der alte Code führt ins Leere. Der Server muss dafür nichts
   tun: Der alte Raum leert sich und verschwindet.
8. Will er zurück, braucht er den neuen Code. Den bekommt er nur, wenn ihn
   jemand weitergibt.

### Einbindung in Oxytide

**Neues Modul `src/jam/`**
- Netz-Task auf dem bestehenden tokio-Runtime.
- Krypto, Raumzustand und Uhrabgleich.
- Es spricht mit `App` über Kanäle, im Muster von `Cmd`/`Ev` in `src/net.rs`.

**Abspiel-Aktionen umleiten**
- Im Jam gehen alle Abspiel-Aktionen nicht mehr direkt an die Engine, sondern
  werden zu Ops:
  - Play/Pause, Seek, Next/Prev;
  - „Play“ in Listen;
  - Queue-Änderungen;
  - MPRIS-Steuerung;
  - IPC-Befehle;
  - Medientasten.
- Ausnahmen, die lokal bleiben:
  - Lautstärke, EQ und Klangqualität;
  - das Ausgabegerät.
- **„Play all“ und Song anklicken im Jam:** Die Songs werden hinter dem
  aktuellen eingefügt, und der erste spielt sofort. Was andere schon
  eingereiht haben, bleibt dahinter erhalten.
- **Queue-Ansicht:** Bei jedem Eintrag steht in klein, wer ihn hinzugefügt hat.

**Jam-Panel**
- Platz: neben der Queue-Ansicht, als eigener Reiter oder eigene Seite. Die
  genaue Stelle entscheidet der Builder im Stil der bestehenden UI.
- Inhalt:
  - Code groß, mit Kopier-Knopf;
  - welcher Modus läuft, LAN oder Server;
  - Teilnehmer mit Namen und Ersteller-Markierung;
  - „Rauswerfen“, nur beim Ersteller sichtbar;
  - „Jam verlassen“.

**Einstieg**
- Im Profilmenü stehen „Jam starten“ und „Jam beitreten“.
- Beim Beitreten gibt man den Code ein, dazu den Server.
- Das Server-Feld ist mit dem Wert aus den Settings vorausgefüllt. Leer
  bedeutet LAN.

**Settings: neuer Abschnitt „Jam“**
- `jam_server: String` (Default leer = LAN);
- `jam_name: String`:
  - Default leer.
  - Beim ersten Start oder Beitritt fragt ein Dialog danach.
  - Er wird nie aus TIDAL oder dem OS-Namen vorbelegt.
- `jam_offset_ms: i32` (Default 0, Bereich ±500).
- Alle drei Felder sind neue Felder mit serde-Default, damit `settings.json`
  kompatibel bleibt.

**Eigene Queue**
- Die eigene Queue wird beim Beitreten nur im Speicher gesichert und beim
  Verlassen zurückgeholt.
- Nichts aus dem Jam wird auf Platte geschrieben, auch kein Verlauf.

**Andere Dienste**
- Discord-Presence, Scrobbling und MPRIS funktionieren wie bisher für den
  Song, der gerade läuft.

**Demo-Modus (`demo.rs`)**
- Der Jam funktioniert dort auch.
- So lassen sich zwei Demo-Instanzen auf einem Rechner im LAN-Modus testen.

### Testen

**Unit-Tests**
- Code-Parsing und Normalisierung.
- HKDF-Ableitung mit festen Testvektoren.
- Rahmen-Format.
- Determinismus des Raumzustands: dieselbe Op-Folge ergibt denselben Zustand,
  auch mit Ops auf entfernte Einträge.
- Uhrabgleich mit simulierten Laufzeiten.
- Kick und Schlüsselwechsel.

**Integrationstest mit In-Process-Server und mehreren Clients**
- Reihenfolge der Ops.
- Grenzen und Rate-Limit.
- `NoSuchRoom`.
- Ersteller geht, und ein Nachfolger übernimmt.
- Kick.

**Manuell**
- Zwei Demo-Instanzen im LAN.
- Zwei Instanzen über einen lokal gestarteten `oxytide-jam-server`, der
  `--listen 127.0.0.1:...` nutzt.
- Gemessen wird der Abstand der Startzeitpunkte über die Engine-Zeitstempel im
  Debug-Log.

**Hinweise**
- Gegen echte TIDAL-Accounts wird nur getestet, wenn der Nutzer es erlaubt.
- Die Server-Binaries für ARM, RISC-V und Windows-aarch64 werden gebaut, aber
  nur auf x86_64 ausgeführt. Das muss im Release stehen.

## Dem Builder überlassen

- Serialisierung: JSON oder ein kompaktes Binärformat.
- Die genaue UI-Platzierung und Optik des Jam-Panels, im Stil der bestehenden
  Views.
- Die genauen Schwellwerte: Ready-Puffer, Vorlauf, 80 ms Toleranz,
  Ping-Takt. Die Werte hier sind Startwerte.
- Wie die Engine `StartAt` umsetzt. Der Callback bleibt dabei ohne Allokation,
  Locks und I/O, zum Beispiel über einen atomaren Zielzeitpunkt, und gibt bis
  dahin Stille aus.
- Ob Raumzustand und Ops in `jam-proto` oder nur im Client liegen.
- Die Aufteilung in Commits und Zwischenschritte.

## Abweichungen in der Umsetzung

- Rahmen höchstens 1 MiB statt 64 KiB: ein Schnappschuss mit voller Queue
  (1000 Einträge) passt so in einen Rahmen, auch unkomprimiert.
- `READY_SECS` 0,5 s statt 2 s: der Start wartet ohnehin, bis alle bereit
  sind; 0,5 s reichen für einen Start ohne Aussetzer und kosten weniger
  Wartezeit beim Songwechsel.
- Vorlauf: größte Latenz plus 250 ms statt 30 ms, höchstens 1 s: das `Start`
  muss erst durch den Relay und vom Client umgesetzt sein, bevor die Ausgabe
  ihren Puffer nimmt; mit 30 ms begann der Ersteller messbar zu spät.
- Neue Op `Length { entry, ms }`: ein per Gapless erreichter Song hat kein
  `Ready`, also keine genaue Länge; das erste Mitglied, das sie kennt, meldet
  sie einmal.
- Abweichung unter 80 ms wird nicht nachgezogen, auch nicht per Seek:
  gemessen liegt sie nach jedem Start unter 1 ms; Quarzdrift zwischen zwei
  Rechnern wird erst ab 80 ms korrigiert (mit kurzem Aussetzer).
