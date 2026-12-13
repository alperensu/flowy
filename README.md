# Flowy

**English** · [Türkçe](README.tr.md) · [Español](docs/i18n/README.es.md) · [Deutsch](docs/i18n/README.de.md) · [Português (BR)](docs/i18n/README.pt-BR.md) · [Français](docs/i18n/README.fr.md) · [Русский](docs/i18n/README.ru.md) · [日本語](docs/i18n/README.ja.md)

Flowy is an ad-free, lightweight, open-source desktop music player for Windows, written in Rust and Slint. It uses YouTube Music as its music source and needs no account.

> The app interface is currently in Turkish only. Translations of the UI are welcome, see [Contributing](#contributing).

## Features

- **Search and browse:** songs and videos on YouTube Music, plus artist, album and playlist pages.
- **Personalised home:** the home page can follow your listening history. The history never leaves your computer. You can switch to generic lists or hide artists you do not want to see.
- **Playback:** now-playing view, lyrics from LRCLIB, a play queue you can reorder, crossfade, loudness normalisation, skip silence and a sleep timer.
- **10-band equalizer** with presets and a preamp.
- **Smart shuffle:** mixes recommended tracks into the queue, and the normal shuffle avoids recently played tracks and repeated artists.
- **Downloads and offline play:** download tracks explicitly, choose the quality and listen without a connection.
- **Chords and instrument panel:** chords and key are recognised locally from the audio (no network involved), with guitar, ukulele and piano diagrams, transposing and capo.
- **Library:** liked songs, local playlists, filtering and sorting, and a quick search palette (Ctrl+K).
- **Import:** bring in Spotify and YouTube playlists by pasting a link (Library, then Import playlist). The account-free Spotify route reads at most the first 100 tracks of a list; copying the whole list from Spotify works around that. You can also transfer your YouTube Music profile (liked songs and playlists) by signing in.
- **Connections:** Discord Rich Presence, ListenBrainz and Last.fm scrobbling (you bring your own Last.fm API key).
- **Artist statistics:** public figures on artist pages (Spotify monthly listeners via a MusicBrainz match) and the opt-in Flowy play count for the month. Your own listening statistics are computed on your computer.
- **Game mode:** while a game is running, Flowy uses as few resources as possible and the music keeps playing.
- **Performance presets:** Battery-friendly, Balanced and Smooth, plus a light mode that turns off visual effects.
- **Look and feel:** custom title bar, accent colour from the cover art, Mica or Acrylic transparency, software rendering on computers where OpenGL cannot start.
- **Keyboard shortcuts:** press F1 or Ctrl+/ inside the app for the full list.
- **Private session** and **automatic updates** with a signature check (installer version only).

## Download

Get the latest version from the [GitHub Releases page](https://github.com/alperensu/flowy/releases/latest). There are two files:

- **`Flowy_<version>_x64-setup.exe` (recommended):** the installer. It needs no administrator rights and installs for your user only, into `%LOCALAPPDATA%\Flowy`. It adds Start menu and desktop shortcuts and can be removed from "Apps & features".
- **`Flowy_<version>_x64-portable.zip`:** the portable version. Extract the zip into a folder and run `Flowy.exe`. It does not update itself; download the new zip when a new version comes out.

Windows 10 or 11 (64-bit) is required.

### The "Windows protected your PC" warning

Flowy's installer is signed with Flowy's own update key (minisign / Ed25519), not with a paid Windows code-signing certificate. The app checks that signature before it installs an update, but Windows does not know that key, so SmartScreen may show a warning the first time you open the installer. To continue, click **More info, then Run anyway**.

To check that your file is the one on the release page, compare its SHA-256 hash with the one in the release notes:

```powershell
Get-FileHash .\Flowy_<version>_x64-setup.exe -Algorithm SHA256
```

## Privacy

- Flowy has no server of its own for your data: no account, no analytics, no telemetry.
- Your listening history, library and settings stay on your computer: the database in `%APPDATA%\Flowy`, caches in `%LOCALAPPDATA%\Flowy`.
- For searching and playback the app talks to YouTube Music, and to LRCLIB for lyrics. Those services have their own privacy terms. Artist pages may also contact MusicBrainz and Spotify's public pages to show artist statistics.
- Flowy sets the country and language of YouTube Music requests from your Windows region. If the region cannot be read, it falls back to Turkey.
- It contacts GitHub (api.github.com and the release files) to look for new versions. Automatic updates can be turned off in Settings > Updates. A Spotify or YouTube link you give to the playlist import is sent to that service.
- **Opt-in play counter:** Flowy can count listens per artist. It is off by default and you are asked once. If you agree, only the YouTube channel id of the artist and, optionally, the YouTube video id of the song are sent to a small Cloudflare Worker (source in [`services/sayac`](services/sayac)). No IP address, user agent or account is stored. Nothing is sent in a private session. You can turn it off any time in Settings.
- Discord, ListenBrainz and Last.fm only receive data if you connect them. Secrets such as tokens are kept in the Windows credential store, not in plain files. A private session sends nothing to them.
- If you send feedback from Settings, the rating, the text you wrote and the app version are sent to the same Worker.
- You can delete your listening history in Settings > Privacy.
- Uninstalling does not delete the data folders. To remove everything, delete the two folders by hand.

## Build from source

You need Rust (stable, MSVC toolchain) and Visual Studio Build Tools (C++ workload).

```
cargo build --workspace
cargo test --workspace
cargo run -p flowy-app --release
```

For the release files (installer, portable zip, signature) see [docs/release.md](docs/release.md) (in Turkish).

### Development

- `FLOWY_DATA_DIR=<folder>`: keeps the database (`flowy.db`) and caches (`images/`, `ytmusic/`) in this folder. Without it, the database lives in `%APPDATA%\Flowy` and the caches in `%LOCALAPPDATA%\Flowy`. Use a temporary folder for manual and demo runs so that real user data is not touched.
- `--demo-play "query"`: searches and plays the first results at low volume (at most 15%), for measurements and screenshots. Debug builds only.
- `--demo-route <page>`: opens a page at startup (`home`, `search:<query>`, `library`, `artist:<id>`, `album:<id>`, `playlist:<id|liked|local:N>`, `now`, `settings`, `queue`, `palette[:<query>]`), for the screenshots in `docs/design/shots/`. Debug builds only.
- `--software-fallback`: the flag the app uses to restart itself when OpenGL cannot start. It opens with software rendering and shows the fallback notice. The persistent `ui.gl_failed` flag is written only by a real OpenGL start-up failure, not by this flag; the "Retry OpenGL" option in Settings > Appearance clears it.

## Contributing

Bug reports, ideas and pull requests are welcome. **Translations are welcome too**, both for these README files and for the app interface. See [CONTRIBUTING.md](CONTRIBUTING.md) for how to build, test and send a change. CI runs `cargo fmt --all --check`, `cargo clippy --workspace --all-targets -- -D warnings` and `cargo test --workspace`.

## License

GPL-3.0-or-later. See the [LICENSE](LICENSE) file for details.
