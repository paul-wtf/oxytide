# Jam: direkte Verbindung (Beta) und Beitreten über Discord (Beta)

## Wozu

Ein Jam übers Internet läuft heute komplett über einen Jam-Server: jede Play/Pause/Seek-Nachricht
geht hin und zurück. Zwei Erweiterungen, beide als **Beta** markiert:

1. **Direkte Verbindung:** Der Server vermittelt nur noch, die Teilnehmer reden direkt mit dem
   Ersteller (UDP Hole Punching). Weniger Latenz, kaum Last auf dem Server, der Server sieht nicht
   mehr, wann wer was schickt. Klappt der Durchschlag nicht, läuft es über den Server weiter.
2. **Über Discord beitreten:** Freunde sehen im Discord-Status den Jam und können über den
   Beitreten-Knopf von Discord direkt mitmachen, ohne Code abzutippen.

Beides sind Einstellungen des Jams: beim Erstellen und im Jam-Panel.

## Ziele

- Jam-Einstellungen beim Erstellen (neuer Dialog „Start a jam“) und im Jam-Panel.
- Direkte Verbindung mit automatischem Rückfall über den Server, ohne dass jemand etwas merkt.
- Discord: Beitreten-Knopf, Beitrittsanfragen annehmen/ablehnen, Oxytide wird von Discord
  gestartet, wenn es nicht läuft.
- Ein Schalter mitten im Jam wirkt sofort, die Musik läuft dabei weiter.
- „Beta“-Abzeichen überall, wo die beiden Funktionen auftauchen.

## Nicht-Ziele

- Kein Hole Punching ohne Server (STUN von Dritten, DHT). Vom Nutzer so entschieden.
- Kein IPv6-Hole-Punching in der Beta (nur IPv4; IPv6-only bleibt beim Server-Relay).
- Keine Mesh-Verbindungen zwischen Gästen: alle reden mit dem Ersteller.
- Kein Weiterleben des Raums ohne Ersteller im direkten Modus (wie heute im LAN).

## Anti-Ziele

- Der Code darf nie unverschlüsselt über den Server gehen, nie geloggt werden.
- Discord bekommt den Code nur, wenn „Über Discord beitreten“ an ist, und der Nutzer sieht das.
- Kein UDP-Verstärker: keine Server-Antwort ist größer als die Frage.
- Ohne die Beta-Schalter verhält sich alles exakt wie in 1.3.0.

## Ansätze (entschieden)

Für die Vermittlung standen drei Wege zur Wahl: der eigene Jam-Server, ein öffentlicher STUN-Server
mit zweifachem Einladungs-Austausch, oder das BitTorrent-DHT. Der Nutzer überließ die Wahl mir:
**der Jam-Server vermittelt**, weil er der einzige Weg mit automatischem Rückfall ist, keinem
Dritten IP-Adressen gibt und beim Code-Eingeben bleibt.

Für den Transport nach dem Durchschlag: TCP-Hole-Punching ist unzuverlässig, ein eigenes
zuverlässiges UDP-Protokoll fehleranfällig. **QUIC (`quinn`, rustls mit `ring`, schon im
Lockfile)**.

Für Discord: das Crate `discord-rich-presence` kann keine Ereignisse lesen (es liest nicht einmal
die Antworten). **Eigene kleine IPC-Verbindung** (Unix-Socket / Windows Named Pipe), die
Activity-Typen des Crates bleiben für das JSON.

## Teil 1: Jam-Einstellungen

- Neues Op `Op::Settings { direct: bool, discord: bool }`, nur vom Ersteller angenommen (wie Kick).
  Steht im Raumzustand (`Room.settings`), kommt mit dem Snapshot.
- **Erstellen:** „Start a jam“ öffnet immer einen Dialog „Start a jam“:
  - „Your name“ (nur wenn noch leer), „Server“ (vorbelegt aus den Settings, leer = lokales Netz,
    wird wie bisher nicht gespeichert),
  - Schalter „Connect directly“ + BETA, Hilfe: „Your friends connect straight to you; the server
    only introduces you. Falls back to the server if your networks don't allow it.“ Ausgegraut ohne
    Server („Needs a server“).
  - Schalter „Join from Discord“ + BETA, Hilfe: „Friends see a Join button on your Discord status.
    Discord gets the jam code.“ Ausgegraut, wenn der Discord-Status in den Settings aus ist
    („Turn on the Discord status first“) oder kein Server eingetragen ist („Needs a server“: im
    lokalen Netz sähen alle Discord-Freunde einen Knopf, der nur zu Hause geht).
  - Knopf „Start“. Die Schalter merken sich ihren letzten Wert in `cfg` (`jam_direct`,
    `jam_discord`, beide Standard aus): das sind Vorlieben, keine Jam-Daten.
- **Jam-Panel:** Abschnitt „Settings“ unter „People“ mit denselben zwei Schaltern. Der Ersteller
  kann sie ändern, alle anderen sehen sie nur. Darunter der eigene Verbindungsweg:
  „Direct“ / „Via server“ / „Local network“.
- **BETA-Abzeichen:** kleine Pille in Akzentfarbe, `BETA`, 9.5 pt, neben dem Schalter-Titel.

## Teil 2: Direkte Verbindung

### Aufbau

- Der Ersteller betreibt den Raum selbst: lokaler Relay wie im LAN-Modus (gleicher Code), LAN-
  Erkennung bleibt an. Gäste erreichen diesen Relay über
  1. das lokale Netz (wie heute), sonst
  2. QUIC über eine durchgeschlagene UDP-Verbindung, sonst
  3. einen Tunnel durch den Jam-Server (TCP, der Server leitet Bytes durch).
- **Tunnel statt Umbau:** Die Session spricht weiter TCP mit Frames. Beim Gast lauscht ein lokaler
  Tunnel auf `127.0.0.1:0`, die Session verbindet sich dorthin; der Tunnel leitet über einen
  QUIC-Bi-Stream (oder den Server-Tunnel) zum Ersteller, der in seinen lokalen Relay weiterleitet.
  Am Jam-Protokoll ändert sich nichts. Der lokale Relay erlaubt pro Adresse so viele Verbindungen
  wie Mitglieder (alle Tunnel kommen von 127.0.0.1).
- **QUIC-Zertifikat:** pro Jam selbst erzeugt (`rcgen`), der Gast prüft es nicht. Begründung: der
  Inhalt ist schon Ende-zu-Ende versiegelt, der Weg ist so wenig vertrauenswürdig wie der Relay
  heute. Ein Angreifer im Weg kann nur stören, was er bei TCP auch kann.

### Vermittlung (Jam-Server)

Neue Nachrichten (Rahmen wie bisher, neue Tags; `PROTO_VERSION` bleibt, alte Server antworten auf
unbekannte Tags mit Verbindungsende → Rückfall, siehe unten):

- `ToServer::Host { room, claim }` auf einer eigenen TCP-Steuerverbindung des Erstellers. Der
  Server merkt sich: Raum → Steuerverbindung und antwortet `Hosting { token, claim }`. Zählt gegen
  `max_rooms`. Ein zweites `Host` für einen belegten Raum wird abgelehnt, außer es bringt den
  `claim` (16 zufällige Bytes aus dem ersten `Hosting`) mit: so holt sich der Ersteller den Raum
  nach einem Verbindungsabbruch zurück, und niemand sonst kann ihn übernehmen.
- **UDP-Probe** auf demselben Port wie TCP: `OXP1` + Token (16 B) = 20 B, **ohne Antwort** (kein
  Verstärker, und `quinn` würde eine rohe Antwort ohnehin verschlucken). Der Server meldet die
  beobachtete Adresse über TCP (`Seen { addr }`); bis dahin wird alle 250 ms wiederholt (max 3 s).
  Proben gehen vom QUIC-Socket aus: der std-Socket wird vor der Übergabe an `quinn` ge-`try_clone`t;
  Probe- und Durchschlagpakete sind so geformt, dass `quinn` sie still verwirft. Pro IP höchstens
  20 Proben/s. Der Ersteller probt bei `Host` und dann alle 15 s (hält die NAT-Zuordnung offen).
  IPv4-gemappte IPv6-Adressen werden normalisiert.
- Gast: `Hello { room, … }` wie heute. Gibt es einen Host für den Raum, antwortet der Server
  `ToClient::Hosted { token }` statt `Welcome`; ein `Host` geht dabei einem übrig gebliebenen Relay-
  Raum mit derselben Id vor. Der Gast probt mit dem Token. Sobald der Server beide Adressen kennt:
  an den Gast `Peer { addr }` (Adresse des Erstellers), an den Ersteller über die Steuerverbindung
  `Incoming { addr }` (Adresse des Gastes).
- Beide schlagen gleichzeitig durch: der Gast baut QUIC zum Ersteller auf, der Ersteller sendet
  kleine Leerpakete an den Gast (öffnet sein NAT). Versuche bis 5 s. Ein gescheiterter Durchschlag
  wird für die Session gemerkt: spätere Reconnects gehen gleich in den Tunnel.
- LAN-Suche und Server-Kontakt laufen beim Beitreten parallel; was zuerst trägt, gewinnt.
- Sitzt der Server im selben Heimnetz wie der Ersteller, sieht er eine private Adresse und der
  Durchschlag scheitert; der Tunnel fängt das auf (steht in den Docs).
- **Rückfall Tunnel:** kein QUIC nach 5 s → Gast schickt `Tunnel { room }` auf einer neuen TCP-
  Verbindung. Server schickt dem Ersteller `Dial { id }` (u64), der Ersteller öffnet eine neue TCP-
  Verbindung `Accept { id }`, der Server verbindet beide Bytestöme. Die `id` ist zufällig (u64).
  Byte-Limits wie beim Relay gelten pro Tunnel (Frame-Limits gehen bei rohen Bytes nicht). Ein
  `Accept`, das zu einem lebenden `Dial` passt, zählt **nicht** gegen `max_per_ip` (alle kämen von
  der IP des Erstellers und würden ihn bei 8 aussperren); stattdessen höchstens `max_members`
  Tunnel pro Host-Raum. Die `Tunnel`-Seite des Gastes zählt normal. Ein `Dial` ohne `Accept` in 5 s
  verfällt.
- Alte Server (1.3.0): `Host` beendet die Verbindung → der Ersteller fällt auf den normalen Relay-
  Modus zurück, Toast „This server can't connect you directly yet, so it carries the jam“, Schalter
  geht aus.

### Schalten mitten im Jam

Ein Umschalten zieht den Raum um, mit derselben Technik wie ein Server-Neustart heute (Session
verbindet neu, der Koordinator schickt den Snapshot, die Uhr wird neu eingemessen):

- **An:** Ersteller startet lokalen Relay + `Host`, tritt selbst bei, schickt dann
  `Settings{direct: true}` im alten Raum. Alle verbinden neu → der Server sagt `Hosted`.
- **Aus** (Reihenfolge wie beim Kick, sonst landen Gäste wieder beim sterbenden Host): Ersteller
  meldet `Host` ab, öffnet den normalen Relay-Raum auf dem Server und tritt bei, schickt erst dann
  `Settings{direct: false}` im alten Raum, schließt den lokalen Relay nach 2 s. Alle verbinden neu
  → normaler Relay-Raum.
- Die Musik läuft während des Umzugs weiter (wie bei jedem Reconnect).

### Kick im direkten Modus

Wie heute: neuer Code. Der lokale Relay des Erstellers hält den neuen Raum zusätzlich, der Ersteller
meldet `Host` für die neue Raum-ID an, bevor er `Kicked`/`Rekey` schickt; die anderen kommen über
die Vermittlung in den neuen Raum. Der alte Raum wird abgemeldet.

### Wer den lokalen Relay erreicht

Über QUIC und Tunnel nimmt der Relay des Erstellers nur `Hello` für die Raum-Ids dieses Jams an
(aktuelle und, kurz nach einem Kick, die neue), nie `create`. Höchstens `max_members` eingehende
Verbindungen über QUIC + Tunnel zusammen.

### Ersteller weg

Wie im LAN: die anderen warten 15 s, dann endet der Jam mit „The jam ended: its host left“. Im
Erstell-Dialog steht das in der Hilfe nicht; im Panel unter dem Schalter: „The jam lives on your
computer while this is on.“ (nur beim Ersteller).

## Teil 3: Über Discord beitreten

> **Entfallen (Entscheidung des Nutzers, 2026-12-23):** Die Probe auf dem echten Status ergab: bei
> „Listening“ zeigt Discord keinen Beitreten-Knopf, nur bei „Playing“ („Ask to Join“, die Anfrage
> kam als `ACTIVITY_JOIN_REQUEST` an). „Playing“ statt „Listening“ will der Nutzer nicht, einen
> Link-Knopf mit sichtbarem Code auch nicht. Es bleibt bei Codes; die Party-Anzeige bleibt. Der
> Schalter „Join from Discord“ und `Settings.discord` sind entfernt. Der Rest dieses Teils ist nur
> noch Hintergrund.

**Vorbedingung:** Ob Discord bei einem „Listening“-Status überhaupt einen Beitreten-Knopf zeigt,
ist nicht belegt. Vor dem Bau von Teil 3 wird das mit einer Wegwerf-Activity (Party +
`secrets.join`, ohne Knopf) geprüft; dazu braucht es den echten Discord-Status des Nutzers und ein
zweites Konto zum Hinsehen. Zeigt Discord den Knopf nicht, entscheidet der Nutzer über den Ausweg
(z. B. Status-Typ „Playing“, solange die Option an ist). Reihenfolge der Umsetzung daher:
Einstellungen → direkte Verbindung → Discord.

### IPC

- `quinn` und `rcgen` nur im Client, nicht im `jam-server` (der braucht nur UDP).
- Neues Modul `src/discord_ipc.rs`: verbinden (gleiche Suchpfade wie das Crate: `XDG_RUNTIME_DIR`,
  `TMPDIR`, `/tmp`, Flatpak/Snap/Vesktop-Unterpfade, `discord-ipc-0..9`; Windows
  `\\.\pipe\discord-ipc-N`), Handshake, Rahmen (Opcode u32 LE + Länge u32 LE + JSON, max 64 KiB),
  nicht blockierendes Lesen (Unix: `set_nonblocking`; Windows: `PeekNamedPipe` vor dem Lesen).
- Der Discord-Thread liest jetzt alles, was kommt: Antworten werden verworfen, Ereignisse
  weitergegeben. Nach `READY`: `SUBSCRIBE` für `ACTIVITY_JOIN` und `ACTIVITY_JOIN_REQUEST`.
- Payloads werden nie geloggt (sie können den Code enthalten).
- Activity-JSON baut weiter `build_activity` mit den Crate-Typen; alle bestehenden Tests bleiben.

### Status

- Ist die Jam-Einstellung `discord` an (und der eigene Discord-Status an): Activity bekommt
  `secrets.join` = `"<CODE>@<server>"` bzw. `"<CODE>"` im LAN (≤ 128 Zeichen, sonst kein Join) und
  die Party (schon da). Der „Listen on TIDAL“-Knopf entfällt dann, weil Discord `secrets` mit
  `buttons` ablehnt.
- Gilt für alle Mitglieder: jeder, dessen Discord-Status an ist, zeigt den Beitreten-Knopf. Im
  Panel steht das bei allen unter dem Schalter.

### Beitreten

- `ACTIVITY_JOIN { secret }` → `JamIntent::Join` mit Code und Server. Ohne Namen: Namensdialog.
  Schon in einem Jam: Dialog „Leave this jam and join the other one?“.
- **Kick:** ein Kick schaltet `discord` im neuen Raum aus (sonst klickt der Entfernte einfach bei
  jemand anderem auf Beitreten) und sagt es dem Ersteller per Toast; er kann es wieder anschalten.
- `ACTIVITY_JOIN_REQUEST { user }` (Discords „Ask to Join“) → Dialog bei dem, dessen Status
  angeklickt wurde: „NAME wants to join the jam“, „Let in“ → `SEND_ACTIVITY_JOIN_INVITE`,
  „Not now“ → `CLOSE_ACTIVITY_REQUEST`. Discord-Name nur angezeigt, nie gespeichert oder geloggt.
  Unbeantwortet nach 30 s: abgelehnt.
- **Start durch Discord:** Oxytide registriert `discord-<APP_ID>` als Link-Handler (Linux:
  `discord-<APP_ID>.desktop` mit `x-scheme-handler/discord-<APP_ID>`; Windows: HKCU
  `Software\Classes\discord-<APP_ID>`), mit dem bestehenden Registrierungsweg, nur solange der
  Discord-Status an ist. Discord startet damit Oxytide und schickt das `ACTIVITY_JOIN`, sobald es
  verbunden ist.

## Beschränkungen und Limits

- Server: Tunnel ≤ `max_per_ip` pro IP, Byte-/Frame-Limits wie Relay; UDP-Proben ≤ 20/s pro IP,
  Antwort 10 B < Frage 24 B; offene Vermittlungen (Token) ≤ 4 × `max_rooms`, verfallen nach 10 s.
- Client: höchstens ein laufender Durchschlag pro Session, QUIC-Streams ≤ Mitglieder, Discord-
  Rahmen ≤ 64 KiB, offene Join-Anfragen ≤ 4.
- Keine neuen Daten auf der Platte außer `cfg.jam_direct`/`cfg.jam_discord` (Vorlieben) und dem
  Link-Handler-Eintrag.

## Verträglichkeit

- 1.3.0-Clients verwerfen ein unbekanntes `Op` still (`decode` → `None`). `Room.settings` bekommt
  `#[serde(default)]`, damit Snapshots von einem 1.3.0-Koordinator lesbar bleiben; 1.3.0 ignoriert
  das neue Feld in Snapshots von 1.4.0. `Settings` wird nur gesendet, wenn es vom Standard abweicht.
- Getestet wird gegen das veröffentlichte 1.3.0-Server-Binary (normaler Jam, `Host` → Rückfall).

- settings.json: zwei neue Felder mit Standardwert, alte Dateien laden unverändert.
- Server 1.3.0 ↔ Client 1.4.0: direkt aus → identisch; direkt an → Rückfall auf Relay.
- Server 1.4.0 ↔ Client 1.3.0: `Hello` bleibt unverändert. Ein alter Gast kann einem direkten
  Jam nicht beitreten (er versteht `Hosted` nicht und meldet einen Verbindungsfehler); bei einem
  Umschalten auf direkt verliert ein alter Gast die Verbindung. Normale Jams gehen weiter.
- Egg/Docs: UDP auf dem Server-Port freigeben.

## Testen

- Einheitentests: neue Rahmen (hin und zurück, Grenzen), Probe-/Antwortformat, Settings-Op nur vom
  Ersteller, Secret-Format (Länge, Parsen), Discord-Rahmen, Join-/Request-Abläufe als reine Funktionen.
- Integration (localhost): Server + Ersteller + 2 Gäste, direkt per QUIC; erzwungener Durchschlag-
  Fehler → Tunnel; Umschalten an/aus mitten im Jam; alter Server (Host abgelehnt) → Rückfall.
- Discord-IPC gegen einen Test-Socket, der Discord spielt (READY, Antworten, ACTIVITY_JOIN).
- Live: drei Demo-Instanzen über den lokalen Server im direkten Modus, Sync-Messung wie bisher.
- **Nicht testbar hier:** echtes NAT, echte Discord-Knöpfe (zwei Discord-Konten nötig), ob Discord
  den Beitreten-Knopf bei einem „Listening“-Status überhaupt zeigt. Darum Beta.

## Dem Umsetzer überlassen

Namen von Typen und Funktionen, Aufteilung in Dateien (Vorgabe: `src/jam/direct.rs` für
Tunnel/QUIC, `jam-proto` für Rahmen und Server-Teil, `src/discord_ipc.rs`), genaue Wiederhol-
Intervalle innerhalb der genannten Grenzen.
