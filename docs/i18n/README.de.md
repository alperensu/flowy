# Flowy

[English](../../README.md) · [Türkçe](../../README.tr.md) · [Español](README.es.md) · **Deutsch** · [Português (BR)](README.pt-BR.md) · [Français](README.fr.md) · [Русский](README.ru.md) · [日本語](README.ja.md)

Flowy ist ein werbefreier, schlanker Open-Source-Musikplayer für Windows und Android, geschrieben in Rust und Slint. Als Musikquelle dient YouTube Music, ein Konto brauchst du nicht. Koppelst du dein Smartphone mit dem Computer, teilen beide über dein Heimnetz eine gemeinsame Bibliothek, ganz ohne Cloud-Server.

> Die Oberfläche gibt es auf Türkisch, Englisch, Spanisch, Deutsch, Portugiesisch (Brasilien), Französisch, Russisch und Japanisch. Sie richtet sich nach der Systemsprache und fällt sonst auf Englisch zurück. Hilfe bei Übersetzungen ist willkommen, siehe [Mitmachen](#mitmachen).

## Funktionen

- **Suchen und Stöbern:** Songs und Videos auf YouTube Music sowie Seiten für Künstler, Alben und Playlists. Künstlerseiten zeigen die neueste Veröffentlichung und die vollständige Diskografie zum Durchsuchen, Filtern und Sortieren. Die Ergebnisse richten sich nach dem, was du hörst, und Songs aus deiner Bibliothek erscheinen sofort, auch offline. Das geschieht auf deinem Gerät und lässt sich in den Einstellungen abschalten.
- **Personalisierte Startseite:** Die Startseite kann sich an deinem Hörverlauf orientieren. Der Verlauf verlässt deinen Rechner nie. Wenn du magst, wechselst du zu allgemeinen Listen oder blendest Künstler aus, die du nicht sehen willst.
- **Wiedergabe:** Ansicht „Jetzt läuft“, Songtexte von LRCLIB mit lateinischer Umschrift für Japanisch, Koreanisch und Chinesisch, eine Warteschlange mit änderbarer Reihenfolge, Überblenden (Crossfade), Lautstärkeangleichung, Stille überspringen, Klangeffekte (etwa Lo-Fi, Echo und Hall), pro Song gespeicherte Geschwindigkeit und Tonhöhe sowie Einschlaf-Timer.
- **10-Band-Equalizer** mit Voreinstellungen und Vorverstärker.
- **Intelligentes Mischen:** Mischt empfohlene Titel in die Warteschlange; auch der normale Zufallsmodus schiebt zuletzt gespielte Titel und denselben Künstler hintereinander nach hinten.
- **Downloads und Offline-Wiedergabe:** Lade Titel gezielt herunter, wähle die Qualität und höre ohne Verbindung.
- **Akkord- und Instrumentenbereich:** Akkorde und Tonart werden lokal aus dem Audio erkannt (ganz ohne Netzwerk), mit Diagrammen für Gitarre, Ukulele und Klavier, Transponieren und Kapodaster.
- **Bibliothek:** Lieblingssongs, lokale Playlists, Filtern und Sortieren sowie eine Schnellsuche (Strg+K).
- **Eigene Musik:** Füge in den Einstellungen (Bibliothek, Lokale Dateien) Ordner hinzu; Flowy spielt MP3, FLAC, M4A, OGG Vorbis, Opus und WAV mit Tags und Covern, gemischt mit Songs von YouTube Music. Dateien werden nur gelesen, nie kopiert oder hochgeladen.
- **Oberflächensprachen:** Türkisch, Englisch, Spanisch, Deutsch, Portugiesisch (Brasilien), Französisch, Russisch und Japanisch, automatisch nach Systemsprache oder in den Einstellungen gewählt.
- **Jahresrückblick und Dateien:** Die Statistikseite spielt einen Jahresrückblick („Yılın özeti“) auf Computer und Smartphone ab; Jahr, Monat, Woche, Top-Songs oder ein einzelner Song lassen sich als Karte speichern, am Computer kopieren und am Smartphone teilen. Einstellungen lassen sich als JSON-Datei exportieren und importieren, Playlists als M3U8 oder JSON exportieren.
- **Smartphone und Computer:** Kopplung per QR-Code, eine gemeinsame Bibliothek, Fernsteuerung, Übergabe der Wiedergabe und automatische Downloads über dein Heimnetz (siehe unten).
- **Import:** Spotify- und YouTube-Playlists importierst du, indem du einen Link einfügst (Bibliothek, dann Liste importieren). Der kontolose Spotify-Weg liefert höchstens die ersten 100 Titel einer Liste; wer die ganze Liste aus Spotify kopiert, umgeht das. Mit einer Anmeldung kannst du außerdem dein YouTube-Music-Profil (Gefällt-mir-Titel und Playlists) übertragen.
- **Verbindungen:** Discord Rich Presence sowie Scrobbling zu ListenBrainz und Last.fm (für Last.fm trägst du deinen eigenen API-Schlüssel ein).
- **Künstlerstatistiken:** öffentliche Zahlen auf Künstlerseiten (monatliche Spotify-Hörer über einen MusicBrainz-Abgleich) und die freiwillige monatliche Flowy-Abspielzahl. Deine eigenen Hörstatistiken werden auf deinem Rechner berechnet.
- **Spielemodus:** Läuft ein Spiel, braucht Flowy so wenig Ressourcen wie möglich, die Musik läuft weiter.
- **Leistungsprofile:** Akkuschonend, Ausgewogen und Flüssig, dazu ein Leichtmodus, der visuelle Effekte abschaltet.
- **Themes:** Klasik, Plakçı (ein Plattenladen mit Plattenspieler) und Sinema (Cover im ganzen Fenster, darüber der Songtext), am Computer und am Smartphone.
- **Optik:** eigene Titelleiste, Akzentfarbe aus dem Cover, Mica- oder Acrylic-Transparenz und Software-Rendering auf Rechnern, auf denen OpenGL nicht startet.
- **Mini-Player (Windows):** ein kleines Fenster, das im Vordergrund bleibt, in drei Größen, mit Farben aus dem Cover, der aktuellen Songtextzeile sowie Like, Lautstärke und Songposition. Es funktioniert auch im Spielemodus.
- **Songtext-Karten:** Wähle bis zu fünf Zeilen und mach daraus ein Bild mit Cover, dessen Farben und der Wellenform des Songs. Aussehen und Format (Beitrag oder Story) wählen, dann am Rechner speichern oder kopieren, am Smartphone speichern oder teilen.
- **Tastenkürzel:** In der App zeigt F1 oder Strg+/ die vollständige Liste.
- **Privater Modus** und **automatische Updates** mit Signaturprüfung (nur in der mit dem Installer installierten Version).

## Smartphone und Computer

Flowy für Android ist derselbe Player auf dem Smartphone. Der Computer ist das Zuhause deiner Bibliothek; ein gekoppeltes Smartphone hält eine vollständige Kopie und bearbeitet sie direkt. Nichts läuft über einen Flowy-Server.

- **Kopplung per QR-Code:** Öffne am Computer Einstellungen > Geräte, schalte die Freigabe ein und wähle „Gerät hinzufügen“. Der QR-Code und der Kopplungstext verfallen nach 2 Minuten. Scanne den Code mit dem Smartphone (die Kamerarechte werden erst beim Öffnen des Scanners abgefragt) und bestätige die Anfrage am Computer. Ohne deine Bestätigung wird nichts geteilt.
- **Eine gemeinsame Bibliothek:** Änderungen am Computer (Likes, Playlists, freigegebene Ordner) erreichen das Smartphone binnen weniger Sekunden. Am Smartphone kannst du Playlists anlegen, umbenennen, löschen und sortieren sowie Songs hinzufügen und entfernen. Änderungen, während der Computer nicht erreichbar ist, warten in einer Warteschlange und werden der Reihe nach gesendet. Jedes Gerät darf bearbeiten bzw. die Wiedergabe steuern oder eben nicht.
- **Fernsteuerung und Übergabe:** Das Smartphone kann am Computer abspielen, pausieren, springen und die Lautstärke ändern. „Auf diesem Gerät fortsetzen“ übergibt Warteschlange und Position in beide Richtungen an ein gekoppeltes Gerät.
- **Für das Smartphone gemacht:** Bottom-Sheet-Menüs, Wischen zum Songwechsel, Sperrbildschirm- und Benachrichtigungssteuerung, Homescreen-Widget, Einschlaf-Timer, Songtext-Karten und Android Auto (öffne Flowy davor einmal am Smartphone).

**Bekannte Grenzen:** Das Teilen funktioniert nur im selben lokalen Netzwerk. Likes, die vor dem Koppeln oder vor Version 0.5.6 auf dem Smartphone entstanden sind, musst du einmal übertragen. Die Android-App wird von GitHub installiert, nicht über Google Play. Die Funktionen sind mit automatisierten Tests und im Android-Emulator geprüft, noch nicht auf vielen echten Smartphones; Android Auto wurde nicht in einem echten Auto getestet.

## Download

Die neueste Version findest du auf der [GitHub-Releases-Seite](https://github.com/alperensu/flowy/releases/latest). Die Downloads für Windows und Android findest du auf derselben Release-Seite. Für Windows hast du die Wahl zwischen zwei Dateien:

- **`Flowy_<Version>_x64-setup.exe` (empfohlen):** der Installer. Er braucht keine Administratorrechte und installiert nur für deinen Benutzer nach `%LOCALAPPDATA%\Flowy`. Er legt Verknüpfungen im Startmenü und auf dem Desktop an und lässt sich unter „Apps & Features“ deinstallieren.
- **`Flowy_<Version>_x64-portable.zip`:** die portable Version. Entpacke das Zip in einen Ordner und starte `Flowy.exe`. Sie aktualisiert sich nicht selbst; bei einer neuen Version lädst du das neue Zip von Hand herunter.

Voraussetzung ist Windows 10 oder 11 (64 Bit).

### Die Warnung „Der Computer wurde durch Windows geschützt“

Der Installer von Flowy ist mit Flowys eigenem Update-Schlüssel (minisign / Ed25519) signiert, nicht mit einem kostenpflichtigen Windows-Codesignatur-Zertifikat. Die App prüft diese Signatur, bevor sie ein Update installiert. Windows kennt den Schlüssel aber nicht, deshalb kann SmartScreen beim ersten Öffnen des Installers eine Warnung zeigen. Klicke zum Fortfahren auf **Weitere Informationen, dann Trotzdem ausführen**.

Ob deine Datei mit der auf der Release-Seite übereinstimmt, prüfst du, indem du den SHA-256-Hash mit dem aus den Release-Notizen vergleichst:

```powershell
Get-FileHash .\Flowy_<Version>_x64-setup.exe -Algorithm SHA256
```

### Android

Die Android-App gibt es nicht bei Google Play. Lade die signierte APK von derselben GitHub-Releases-Seite wie die Windows-Dateien herunter. Für fast alle Smartphones passt `arm64-v8a`; `x86_64` ist für Emulatoren und x86-Geräte. Es wird Android 8.0 oder neuer benötigt, und Android fragt, ob du Installationen aus deinem Browser oder Dateimanager erlauben willst. Die SHA-256-Werte stehen in der Datei `SHA256SUMS.txt` auf derselben Seite.

## Datenschutz

- Flowy hat keinen eigenen Server für deine Daten: kein Konto, keine Analyse, keine Telemetrie.
- Hörverlauf, Bibliothek und Einstellungen bleiben auf deinem Rechner: die Datenbank in `%APPDATA%\Flowy`, die Caches in `%LOCALAPPDATA%\Flowy`.
- Das Teilen mit dem Smartphone ist aus, bis du es einschaltest und ein Gerät bestätigst. Es läuft nur im lokalen Netzwerk; keine Bibliotheksdaten gehen an einen Flowy-Server. Verbindungen sind mit einem festgelegten Zertifikat verschlüsselt und nehmen nur private Netzwerkadressen an.
- Optional: Schaltest du SponsorBlock ein, geht eine kurze Kennung des laufenden Songs an SponsorBlock. Verbindest du Discord und erlaubst gemeinsames Hören, werden Song und Position über denselben Worker wie der Abspielzähler weitergeleitet.
- Für Suche und Wiedergabe verbindet sich die App mit YouTube Music, für Songtexte mit LRCLIB. Für diese Dienste gelten deren eigene Datenschutzbestimmungen. Künstlerseiten können außerdem MusicBrainz und die öffentlichen Seiten von Spotify abfragen, um Statistiken anzuzeigen.
- **Die Anmeldung bei YouTube ist freiwillig.** „Mit YouTube Music anmelden“ öffnet Googles eigene Seite in einem separaten Fenster (Microsoft Edge WebView2), das nur Anmeldeseiten von Google und YouTube über https öffnet. Flowy sieht dein Passwort nicht und liest die Seite nicht. Gespeichert werden nur deine YouTube-Sitzungscookies im Windows-Anmeldeinformationsspeicher; beim Abmelden werden sie gelöscht, das temporäre Browserprofil beim Schließen des Fensters. Chromiums gerätegebundene Sitzungen sind in diesem Fenster abgeschaltet, weil ihr Schlüssel mit dem temporären Profil verloren ginge. Die Anmeldung per Code bleibt verfügbar.
- Land und Sprache der YouTube-Music-Anfragen richtet Flowy nach der Windows-Region. Lässt sich die Region nicht lesen, gilt die Türkei als Standard.
- Zur Suche nach neuen Versionen verbindet sich die App mit GitHub (api.github.com und die Release-Dateien). Automatische Updates lassen sich unter Einstellungen > Updates abschalten. Ein Spotify- oder YouTube-Link, den du dem Playlist-Import gibst, wird an den jeweiligen Dienst gesendet.
- **Freiwilliger Abspielzähler:** Flowy kann Wiedergaben pro Künstler zählen. Er ist standardmäßig aus, und du wirst einmal gefragt. Stimmst du zu, gehen nur die YouTube-Kanal-ID des Künstlers und optional die YouTube-Video-ID des Songs an einen kleinen Cloudflare Worker (Quellcode in [`services/sayac`](../../services/sayac)). User-Agent und Konto werden nicht gespeichert. Deine IP-Adresse wird für die Begrenzung der Anfragen verwendet und nicht in die Zähler-Datenbank geschrieben. Im privaten Modus wird nichts gesendet. Du kannst den Zähler jederzeit in den Einstellungen abschalten.
- Discord, ListenBrainz und Last.fm erhalten nur dann Daten, wenn du sie verbindest. Geheimnisse wie Tokens liegen im Windows-Anmeldeinformationsspeicher, nicht in Klartextdateien. Ein privater Modus sendet ihnen nichts.
- Wenn du in den Einstellungen Feedback sendest, gehen Bewertung, dein Text und die App-Version an denselben Worker.
- Den Hörverlauf kannst du unter Einstellungen > Datenschutz löschen.
- Beim Deinstallieren bleiben die Datenordner erhalten. Um alles zu entfernen, lösche die beiden Ordner von Hand.

## Aus dem Quellcode bauen

Du brauchst Rust (stabile Version, MSVC-Toolchain) und die Visual Studio Build Tools (C++-Workload).

```
cargo build --workspace
cargo test --workspace
cargo run -p flowy-app --release
```

Zu den Release-Dateien (Installer, portables Zip, Signatur) siehe [docs/release.md](../release.md) (auf Türkisch).

### Entwicklung

- `FLOWY_DATA_DIR=<Ordner>`: Datenbank (`flowy.db`) und Caches (`images/`, `ytmusic/`) liegen in diesem Ordner. Ohne Angabe liegt die Datenbank in `%APPDATA%\Flowy` und liegen die Caches in `%LOCALAPPDATA%\Flowy`. Nimm bei manuellen Tests und Demos einen temporären Ordner, damit echte Nutzerdaten unberührt bleiben.
- `--demo-play "Suchbegriff"`: sucht und spielt die ersten Treffer leise ab (höchstens 15 %), für Messungen und Screenshots. Nur in Debug-Builds.
- `--demo-route <Seite>`: öffnet beim Start eine Seite (`home`, `search:<Suchbegriff>`, `library`, `artist:<ID>`, `album:<ID>`, `playlist:<ID|liked|local:N>`, `now`, `settings`, `queue`, `palette[:<Suchbegriff>]`), für die Screenshots in `docs/design/shots/`. Nur in Debug-Builds.
- `--software-fallback`: der Schalter, mit dem sich die App neu startet, wenn OpenGL nicht starten kann. Sie öffnet mit Software-Rendering und zeigt den Fallback-Hinweis. Das dauerhafte Flag `ui.gl_failed` schreibt nur ein echter OpenGL-Startfehler, nicht dieser Schalter; die Option „OpenGL erneut versuchen“ unter Einstellungen > Darstellung löscht es.

## Mitmachen

Fehlerberichte, Ideen und Pull Requests sind willkommen. **Übersetzungen ebenfalls**, sowohl für diese README-Dateien als auch für die Oberfläche der App. Wie du baust, testest und eine Änderung einreichst, steht in [CONTRIBUTING.md](../../CONTRIBUTING.md) (auf Englisch). Die CI führt `cargo fmt --all --check`, `cargo clippy --workspace --all-targets -- -D warnings` und `cargo test --workspace` aus.

## Lizenz

GPL-3.0-or-later. Details findest du in der Datei [LICENSE](../../LICENSE).
