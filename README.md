<p align="center"><picture><source media="(prefers-color-scheme: dark)" srcset="assets/rivet-wordmark-dark.svg"><img src="assets/rivet-wordmark.svg" width="333" alt="Rivet"></picture></p>
<h1 align="center">rivet</h1>
<p align="center">Schneller, stabiler Mail-Client in Rust (egui) – mit Push und Anhängen.</p>

## Funktionen

- Drei Spalten: Ordner · Nachrichtenliste · Lesebereich (oder Liste mit Vollansicht)
- **Mehrere Konten** mit **gemeinsamem Posteingang** („Alle Posteingänge“, nach Datum gemischt, Farbstreifen je Konto);
  Ordner jedes Kontos in der Seitenleiste; Antworten gehen automatisch vom Empfängerkonto aus, beim Verfassen „Von“ wählbar
- Eigene Fensterleiste (Logo, Minimieren, Maximieren, Schließen; Ziehen und Doppelklick auf die Kopfzeile)
- **Push**: neue Mails sofort per IMAP IDLE auf eigener Verbindung, mit Desktop-Benachrichtigung
- **Anhänge**: öffnen, speichern, alle speichern; beim Verfassen über „Anhängen“ oder per Drag & Drop
- **HTML-Mails originalgetreu** mit WebKitGTK (wie GNOME Web/Evolution/Geary), live ins Fenster eingebettet:
  Text markieren, Strg+C/Strg+A (nach Klick in die Mail), Kontextmenü (Kopieren, Link kopieren/öffnen, Bild kopieren),
  Suchen in der Nachricht (Lupe bzw. Strg+F nach Klick in die Mail, F3), Drucken (Strg+P), Bild↑/Bild↓/Leertaste/Pos1/Ende,
  Linkziel in der Statusleiste, Rechtsklick „Bild speichern unter …“; Umschalter HTML/Text.
  Unter Wayland startet Rivet über XWayland, weil die eingebettete Ansicht X11 braucht
  (`RIVET_WAYLAND=1` erzwingt Wayland; dann werden HTML-Mails als Bild dargestellt, ohne Markieren).
- **Quelltext anzeigen** (Strg+U): komplette Nachricht mit Kopfzeilen, kopieren oder als .eml speichern
  Ohne WebKit (Paket `libwebkit2gtk-4.1-0`) greift ein eingebauter, schlanker Renderer.
- **Datenschutz**: externe Inhalte (Bilder, Zählpixel, CSS-Hintergründe, Webfonts) erst nach Klick auf „Laden“ –
  doppelt gesperrt (Content-Security-Policy + Netzsperre); kein JavaScript, keine Weiterleitungen, Sandbox (bubblewrap)
- **Schnell**: Ordnerlisten liegen zwischengespeichert in `~/.cache/rivet/headers/` (nur Kopfzeilen: Absender,
  Betreff, Datum; nur für dich lesbar) und erscheinen sofort, auch beim Start. Abgeglichen werden nur Änderungen –
  mit CONDSTORE gar nichts, wenn sich nichts getan hat. Neue ungelesene Mails (bis 1 MB) werden im Hintergrund
  vorgeladen, ohne sie als gelesen zu markieren. Ordner werden nach dem Start im Hintergrund abgeglichen.
  Mehrfachauswahl mit Strg/Umschalt+Klick, Strg+A
- Antworten, Allen antworten, Weiterleiten (inkl. Anhängen), Löschen in den Papierkorb
- **Regeln** (Einstellungen → Regeln, oder Rechtsklick auf eine Mail → „Regel erstellen …“): Bedingungen auf
  Von, An/Cc, Betreff (enthält / enthält nicht / ist / beginnt mit / endet mit; alle oder eine), Aktionen:
  verschieben, als gelesen markieren, Stern, Papierkorb, **automatisch antworten**. Wirkt auf neue Mails im Posteingang –
  auch auf solche, die ankommen, während Rivet geschlossen ist; „Jetzt auf Posteingang anwenden“ für vorhandene Mails.
  Automatische Antworten: höchstens alle 4 Tage je Absender, nie an Newsletter/Listen/automatische Absender/noreply/dich
  selbst, mit `Auto-Submitted: auto-replied` (RFC 3834). Gespeichert in `~/.config/rivet/rules.toml`.
- **Signatur** je Konto (Einstellungen → Signatur), wird beim Wechsel des Absenders mitgetauscht
- **Eigene Ordner zum Sortieren**: „+ Neuer Ordner“ unter den Ordnern eines Kontos, Rechtsklick auf einen Ordner für
  Unterordner, Umbenennen und Löschen (Umlaute erlaubt). Mails per Rechtsklick → „Verschieben nach“ oder per Drag & Drop
  auf einen Ordner in der Seitenleiste einsortieren
- Ordner werden per SPECIAL-USE erkannt (Gesendet, Entwürfe, Papierkorb, Spam, Archiv)
- Gesendete Mails landen automatisch im Gesendet-Ordner
- Suche, Filter „Ungelesen“, Kontextmenü, Tastenkürzel
- 7 Farbschemata (Rivet, Papier, Patina, Graphit, Nord, Mitternacht, Hell), Zoom, kompakte Zeilen
- TLS über rustls, automatischer Verbindungsneuaufbau, Zeitlimits, nichts blockiert die Oberfläche

## Installation

Fertige Pakete unter [Releases](https://github.com/ToFu03777/rivet/releases):

| System | Datei | Installieren |
|---|---|---|
| Arch, CachyOS, Manjaro, EndeavourOS | `rivet-<ver>-1-x86_64.pkg.tar.zst` | `sudo pacman -U rivet-*.pkg.tar.zst` |
| Debian 11+, Ubuntu 20.04+, Mint | `rivet_<ver>_amd64.deb` | `sudo apt install ./rivet_*.deb` |
| Fedora, openSUSE, RHEL/Alma/Rocky 9 | `rivet-<ver>-1.x86_64.rpm` | `sudo dnf install ./rivet-*.rpm` |
| alle anderen (glibc ≥ 2.30) | `rivet-<ver>-x86_64-linux.tar.gz` | entpacken, `./install.sh` (oder `./install.sh --user`) |

Für originalgetreue HTML-Mails zusätzlich WebKitGTK 4.1 installieren (Arch: `webkit2gtk-4.1`, Debian/Ubuntu: `libwebkit2gtk-4.1-0`).

Aus dem Quelltext:

```sh
./packaging/install.sh     # baut und installiert nach ~/.local (inkl. Icon + Starter)
./packaging/build.sh       # baut alle Pakete nach dist/ (braucht docker, für Arch makepkg)
rivet
```

Beim ersten Start fragt Rivet nach dem Konto. Adresse und Passwort genügen – die Server ermittelt Rivet automatisch
wie Thunderbird: Konfiguration des Anbieters (`autoconfig.<domain>`, `/.well-known/autoconfig`), Mozilla-Anbieterdatenbank
(dorthin geht nur die Domain), DNS-SRV-Einträge, MX-Eintrag (Hoster wie IONOS, Strato …) und zuletzt übliche Servernamen.
Der Knopf „Server automatisch ermitteln“ sucht jederzeit neu; eigene Angaben unter „Server“ bleiben sonst unangetastet.
Weitere Konten: Menü → „Konto hinzufügen“; bearbeiten/entfernen per Klick auf die Kontokarte unten links.
Gespeichert wird in `~/.config/rivet/config.toml` (Rechte 600, ein `[[account]]`-Block je Konto;
ältere Dateien mit einem Konto werden weiter gelesen und beim nächsten Speichern umgestellt), die Darstellung in `ui.toml`.
Statt eines Passworts kann `password_cmd` gesetzt werden (siehe `config.example.toml`).

## Tastenkürzel

| Taste | Aktion |
|---|---|
| Strg+N | Neue Nachricht |
| Strg+R / Strg+Umschalt+R | Antworten / Allen antworten |
| Strg+L | Weiterleiten |
| Strg+Enter | Senden (im Verfassen-Fenster) |
| ↑ ↓ / J K | Nachricht wechseln |
| Entf | Löschen (mit Rückfrage) |
| U | Gelesen/Ungelesen |
| Strg+F | Suchen |
| F5 | Aktualisieren |
| Strg+, | Einstellungen |
| Strg+Plus/Minus | Größe |

## Entwicklung

```sh
cargo test
cargo build --release
# Ende-zu-Ende gegen einen lokalen Testserver (unverschlüsselt, nur 127.0.0.1):
cargo build --release --features testing && RIVET_TEST_PLAIN=1 ./target/release/rivet
```

Das Feature `testing` ist im normalen Build nicht enthalten. Ordner-Test gegen GreenMail: siehe Kommentar über `mod live` in `src/backend.rs`.

`vendor/` enthält `imap-proto` 0.10.2 und `nom` 5.1.3 mit einer kleinen Korrektur
(überzählige Semikolons in Makros), damit künftige Rust-Versionen sie weiter übersetzen.
Eingebunden über `[patch.crates-io]` in `Cargo.toml`.

## Logos

Alle Varianten liegen in `assets/`: Icon (`rivet-icon.svg`, ab ~40 px), vereinfachtes Icon für kleine Größen
(`rivet-icon-small.svg`), jeweils mit `-dark`-Variante für dunkle Hintergründe, Schriftzug (`rivet-wordmark*.svg`),
PNG von 16 bis 1024 px und `rivet.ico`. `assets/app/` enthält die daraus gerenderten Grafiken für die Oberfläche.
Farben: Rost `#B5562E` (dunkel `#C96A40`) · Grün `#3F8F7F` (dunkel `#4FA893`) · Tiefgrün `#2C6A5E` · Niete `#8A4A2A` ·
Schrift `#1B1F1E` / `#F4F1EA`.
Symbole: [Phosphor Icons](https://phosphoricons.com) (MIT).
Schrift: Inter (SIL OFL 1.1), eingebettet, siehe `assets/fonts/README.md`.

## Lizenz

MIT, siehe [LICENSE](LICENSE). Mitgelieferte Teile behalten ihre Lizenzen: `vendor/imap-proto` (MIT/Apache-2.0), `vendor/nom` (MIT), Schriften (SIL OFL 1.1), Phosphor Icons (MIT).
