# Flowy

[English](../../README.md) · [Türkçe](../../README.tr.md) · [Español](README.es.md) · **Deutsch** · [Português (BR)](README.pt-BR.md) · [Français](README.fr.md) · [Русский](README.ru.md) · [日本語](README.ja.md)

Flowy ist ein werbefreier, schlanker Open-Source-Musikplayer für den Windows-Desktop, geschrieben in Rust und Slint. Als Musikquelle dient YouTube Music, ein Konto brauchst du nicht.

> Die Oberfläche der App gibt es derzeit nur auf Türkisch. Übersetzungen der Oberfläche sind willkommen, siehe [Mitmachen](#mitmachen).

## Funktionen

- **Suchen und Stöbern:** Songs und Videos auf YouTube Music sowie Seiten für Künstler, Alben und Playlists.
- **Personalisierte Startseite:** Die Startseite kann sich an deinem Hörverlauf orientieren. Der Verlauf verlässt deinen Rechner nie. Wenn du magst, wechselst du zu allgemeinen Listen oder blendest Künstler aus, die du nicht sehen willst.
- **Wiedergabe:** Ansicht „Jetzt läuft“, Songtexte von LRCLIB, eine Warteschlange mit änderbarer Reihenfolge, Überblenden (Crossfade), Lautstärkeangleichung, Stille überspringen und Einschlaf-Timer.
- **10-Band-Equalizer** mit Voreinstellungen und Vorverstärker.
- **Intelligentes Mischen:** Mischt empfohlene Titel in die Warteschlange; auch der normale Zufallsmodus schiebt zuletzt gespielte Titel und denselben Künstler hintereinander nach hinten.
- **Downloads und Offline-Wiedergabe:** Lade Titel gezielt herunter, wähle die Qualität und höre ohne Verbindung.
- **Akkord- und Instrumentenbereich:** Akkorde und Tonart werden lokal aus dem Audio erkannt (ganz ohne Netzwerk), mit Diagrammen für Gitarre, Ukulele und Klavier, Transponieren und Kapodaster.
- **Bibliothek:** Lieblingssongs, lokale Playlists, Filtern und Sortieren sowie eine Schnellsuche (Strg+K).
- **Import:** Spotify- und YouTube-Playlists importierst du, indem du einen Link einfügst (Bibliothek, dann Liste importieren). Der kontolose Spotify-Weg liefert höchstens die ersten 100 Titel einer Liste; wer die ganze Liste aus Spotify kopiert, umgeht das. Mit einer Anmeldung kannst du außerdem dein YouTube-Music-Profil (Gefällt-mir-Titel und Playlists) übertragen.
- **Verbindungen:** Discord Rich Presence sowie Scrobbling zu ListenBrainz und Last.fm (für Last.fm trägst du deinen eigenen API-Schlüssel ein).
- **Künstlerstatistiken:** öffentliche Zahlen auf Künstlerseiten (monatliche Spotify-Hörer über einen MusicBrainz-Abgleich) und die freiwillige monatliche Flowy-Abspielzahl. Deine eigenen Hörstatistiken werden auf deinem Rechner berechnet.
- **Spielemodus:** Läuft ein Spiel, braucht Flowy so wenig Ressourcen wie möglich, die Musik läuft weiter.
- **Leistungsprofile:** Akkuschonend, Ausgewogen und Flüssig, dazu ein Leichtmodus, der visuelle Effekte abschaltet.
- **Optik:** eigene Titelleiste, Akzentfarbe aus dem Cover, Mica- oder Acrylic-Transparenz und Software-Rendering auf Rechnern, auf denen OpenGL nicht startet.
- **Tastenkürzel:** In der App zeigt F1 oder Strg+/ die vollständige Liste.
- **Privater Modus** und **automatische Updates** mit Signaturprüfung (nur in der mit dem Installer installierten Version).

## Download

Die neueste Version findest du auf der [GitHub-Releases-Seite](https://github.com/alperensu/flowy/releases/latest). Es gibt zwei Dateien:

- **`Flowy_<Version>_x64-setup.exe` (empfohlen):** der Installer. Er braucht keine Administratorrechte und installiert nur für deinen Benutzer nach `%LOCALAPPDATA%\Flowy`. Er legt Verknüpfungen im Startmenü und auf dem Desktop an und lässt sich unter „Apps & Features“ deinstallieren.
- **`Flowy_<Version>_x64-portable.zip`:** die portable Version. Entpacke das Zip in einen Ordner und starte `Flowy.exe`. Sie aktualisiert sich nicht selbst; bei einer neuen Version lädst du das neue Zip von Hand herunter.

Voraussetzung ist Windows 10 oder 11 (64 Bit).

### Die Warnung „Der Computer wurde durch Windows geschützt“

Der Installer von Flowy ist mit Flowys eigenem Update-Schlüssel (minisign / Ed25519) signiert, nicht mit einem kostenpflichtigen Windows-Codesignatur-Zertifikat. Die App prüft diese Signatur, bevor sie ein Update installiert. Windows kennt den Schlüssel aber nicht, deshalb kann SmartScreen beim ersten Öffnen des Installers eine Warnung zeigen. Klicke zum Fortfahren auf **Weitere Informationen, dann Trotzdem ausführen**.

Ob deine Datei mit der auf der Release-Seite übereinstimmt, prüfst du, indem du den SHA-256-Hash mit dem aus den Release-Notizen vergleichst:

```powershell
Get-FileHash .\Flowy_<Version>_x64-setup.exe -Algorithm SHA256
```

## Datenschutz

- Flowy hat keinen eigenen Server für deine Daten: kein Konto, keine Analyse, keine Telemetrie.
- Hörverlauf, Bibliothek und Einstellungen bleiben auf deinem Rechner: die Datenbank in `%APPDATA%\Flowy`, die Caches in `%LOCALAPPDATA%\Flowy`.
- Für Suche und Wiedergabe verbindet sich die App mit YouTube Music, für Songtexte mit LRCLIB. Für diese Dienste gelten deren eigene Datenschutzbestimmungen. Künstlerseiten können außerdem MusicBrainz und die öffentlichen Seiten von Spotify abfragen, um Statistiken anzuzeigen.
- Land und Sprache der YouTube-Music-Anfragen richtet Flowy nach der Windows-Region. Lässt sich die Region nicht lesen, gilt die Türkei als Standard.
- Zur Suche nach neuen Versionen verbindet sich die App mit GitHub (api.github.com und die Release-Dateien). Automatische Updates lassen sich unter Einstellungen > Updates abschalten. Ein Spotify- oder YouTube-Link, den du dem Playlist-Import gibst, wird an den jeweiligen Dienst gesendet.
- **Freiwilliger Abspielzähler:** Flowy kann Wiedergaben pro Künstler zählen. Er ist standardmäßig aus, und du wirst einmal gefragt. Stimmst du zu, gehen nur die YouTube-Kanal-ID des Künstlers und optional die YouTube-Video-ID des Songs an einen kleinen Cloudflare Worker (Quellcode in [`services/sayac`](../../services/sayac)). IP-Adresse, User-Agent und Konto werden nicht gespeichert. Im privaten Modus wird nichts gesendet. Du kannst den Zähler jederzeit in den Einstellungen abschalten.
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
