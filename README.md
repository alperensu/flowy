<div align="center">

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="assets/readme/banner-dark.svg">
  <img alt="Flowy: ad-free music for Windows and Android. No account needed." src="assets/readme/banner-light.svg" width="100%">
</picture>

**English** · [Türkçe](README.tr.md) · [Español](docs/i18n/README.es.md) · [Deutsch](docs/i18n/README.de.md) · [Português (BR)](docs/i18n/README.pt-BR.md) · [Français](docs/i18n/README.fr.md) · [Русский](docs/i18n/README.ru.md) · [日本語](docs/i18n/README.ja.md)

A music player for Windows and Android that plays YouTube Music without the ads, the browser tab or the account.<br>
Pair your phone with your computer and they share one library over your home network, with no cloud server in between.<br>
Open source, written in Rust, and it keeps everything on your own devices.

[![Release](https://img.shields.io/github/v/release/alperensu/flowy?style=flat-square&color=ff8a72&label=release)](https://github.com/alperensu/flowy/releases/latest)
[![Downloads](https://img.shields.io/github/downloads/alperensu/flowy/total?style=flat-square&color=ff8a72&label=downloads)](https://github.com/alperensu/flowy/releases)
[![Stars](https://img.shields.io/github/stars/alperensu/flowy?style=flat-square&color=ff8a72)](https://github.com/alperensu/flowy/stargazers)
[![License](https://img.shields.io/badge/license-GPL--3.0--or--later-ff8a72?style=flat-square)](LICENSE)
![Platform](https://img.shields.io/badge/platform-Windows%2010%20%7C%2011%20%C2%B7%20Android%208%2B-ff8a72?style=flat-square)
![Built with](https://img.shields.io/badge/built%20with-Rust%20%2B%20Slint-ff8a72?style=flat-square)
![Interface](https://img.shields.io/badge/interface-8%20languages-ff8a72?style=flat-square)

<a href="https://github.com/alperensu/flowy/releases/latest"><img alt="Download for Windows" height="56" src="https://img.shields.io/badge/Download%20for%20Windows-installer%20or%20portable-ff8a72?style=for-the-badge&logo=windows&logoColor=0e0f13&labelColor=0e0f13"></a>
<a href="#android"><img alt="Get the Android app" height="56" src="https://img.shields.io/badge/Android-APK%20from%20GitHub-ff8a72?style=for-the-badge&logo=android&logoColor=0e0f13&labelColor=0e0f13"></a>

[Why Flowy](#why-flowy) · [Themes](#themes) · [Features](#features) · [Phone and computer](#phone-and-computer) · [Install](#install) · [Shortcuts](#keyboard-shortcuts) · [Privacy](#privacy) · [FAQ](#faq) · [Roadmap](#roadmap) · [Build](#build-from-source)

<br>

<img alt="Flowy home page with demo data" src="assets/readme/home.webp" width="100%">

<sub>Every screenshot in this README is rendered by Flowy's own offscreen test harness with demo data and generated cover art, not taken from anyone's library. The interface comes in eight languages; see <a href="#faq">FAQ</a>.</sub>

</div>

## Why Flowy

- **No ads, no account.** Flowy takes its catalogue from YouTube Music and plays it in a native window. There is nothing to sign up for and nothing to pay for. Signing in is optional, for example to bring your YouTube Music liked songs and playlists across.
- **One library on your phone and your computer.** Scan a QR code once and the two behave as a single account: playlists stay in step both ways, likes are shared, the phone can play the computer's songs and control its playback, and either device can hand the queue to the other. It all runs over your home network, with no cloud server in between (the devices need to be on the same network; see [Phone and computer](#phone-and-computer)).
- **Your data stays with you.** Your history, library and settings live in a local database. No analytics or tracking. The only things that ever leave your devices besides the music requests are opt-in: an anonymous play counter and crash reports, both off until you say yes (details in [Privacy](#privacy)).
- **A real native app.** Rust and [Slint](https://slint.dev), with no browser engine inside. On Windows it has a game mode that keeps the music playing while a game runs, performance presets, and a software-rendering fallback for machines where OpenGL cannot start.
- **Made for listening.** A 10-band equalizer, crossfade, synced lyrics, local chord detection, a smart shuffle, offline downloads, your own music files and a quick search palette are built in. The interface is available in Turkish, English, Spanish, German, Portuguese (Brazil), French, Russian and Japanese.

## Themes

A theme changes the whole layout, not only the colours. Pick one during first-run setup and switch any time in Settings > Appearance. New installs start with Plakçı selected; updating never changes the theme you have.

<table>
  <tr>
    <td width="33%" valign="top"><img alt="Klasik" src="assets/readme/home.webp"><br><b>Klasik</b><br>The familiar player: sidebar, shelves and a bar at the bottom. Light and dark.</td>
    <td width="33%" valign="top"><img alt="Plakçı" src="assets/readme/theme-plakci.webp"><br><b>Plakçı</b><br>A record shop. Flip through sleeves in a crate, keep your playlists as spines on a shelf and watch the turntable play.</td>
    <td width="33%" valign="top"><img alt="Sinema" src="assets/readme/theme-sinema.webp"><br><b>Sinema</b><br>The cover fills the window, the lyrics run across it and every control sits in one floating bar.</td>
  </tr>
</table>

**Hi-Fi** is a metal cabinet with a lit display, a volume knob and spectrum bars. Its display glows green, amber, ice blue or red.

**Flowfy** keeps your library on the left and the playing song on the right, with green accents and pages that take their colour from the cover. **Simsiyah** ("pitch black") is Klasik on a pure black background, with thin lines and no shadows or blur. New in 0.6.4, **Flowtube** has a search box on top, a slim library column on the left, a full-width player at the bottom and a playing page with the cover next to the queue and lyrics.

Every theme is on the phone too, each with its own phone layout:

<img alt="Klasik, Plakçı and Sinema on a phone" src="assets/readme/phones.webp" width="100%">

## Features

<table>
  <tr>
    <td width="50%" valign="top">
      <img alt="Home page" src="assets/readme/home.webp"><br>
      <b>Personalised home</b><br>
      Shelves follow your listening history, which stays on your own devices. Switch to generic lists or hide artists you do not want to see.
    </td>
    <td width="50%" valign="top">
      <img alt="First-run setup, theme step" src="assets/readme/setup.webp"><br>
      <b>Set up once</b><br>
      On a fresh install you pick a language, a theme and a few artists, bring in your music and pair your phone. Every step can be skipped.
    </td>
  </tr>
  <tr>
    <td width="50%" valign="top">
      <img alt="A local playlist" src="assets/readme/playlist.webp"><br>
      <b>Local playlists and drag-and-drop</b><br>
      Drag tracks onto a playlist in the sidebar, into the queue or onto the player bar. Filter, sort and reorder by dragging.
    </td>
    <td width="50%" valign="top">
      <img alt="Now playing with synced lyrics" src="assets/readme/now-playing.webp"><br>
      <b>Synced lyrics</b><br>
      Time-synced lyrics from LRCLIB, a full-screen mode and a timing offset you can nudge by a tenth of a second.
    </td>
  </tr>
  <tr>
    <td width="50%" valign="top">
      <img alt="Chord and instrument panel" src="assets/readme/chords.webp"><br>
      <b>Chords and instrument panel</b><br>
      Chords and key are detected locally from the audio, with no network involved. Guitar, ukulele and piano diagrams, transposing and capo.
    </td>
    <td width="50%" valign="top">
      <img alt="Queue with a smart shuffle suggestion" src="assets/readme/queue.webp"><br>
      <b>Queue and smart shuffle</b><br>
      The shuffle button cycles Off, Shuffle and Smart shuffle. Smart shuffle mixes recommended tracks into the queue and marks them as suggestions.
    </td>
  </tr>
  <tr>
    <td width="50%" valign="top">
      <img alt="Quick search palette" src="assets/readme/palette.webp"><br>
      <b>Quick search</b><br>
      Press Ctrl+K anywhere to jump to a song, artist, album or playlist.
    </td>
    <td width="50%" valign="top">
      <img alt="Artist page with statistics" src="assets/readme/artist.webp"><br>
      <b>Artist pages with statistics</b><br>
      Public audience numbers, the opt-in Flowy play count and your own listening stats, which are computed on your computer.
    </td>
  </tr>
  <tr>
    <td width="50%" valign="top">
      <img alt="Equalizer settings" src="assets/readme/settings-audio.webp"><br>
      <b>10-band equalizer</b><br>
      Presets, a preamp and a live frequency-response curve. Also crossfade, loudness normalisation, skip silence and a sleep timer.
    </td>
    <td width="50%" valign="top">
      <img alt="Appearance settings" src="assets/readme/settings-appearance.webp"><br>
      <b>Looks you can tune</b><br>
      Accent colour from the cover art or a fixed palette, Mica or Acrylic window background on Windows 11, text size, density and cover corners.
    </td>
  </tr>
</table>

Also in the box: search and browse for songs, videos, artists, albums and playlists; liked songs; downloads and offline playback with a quality choice; playing your own music files (MP3, FLAC, M4A, OGG, Opus, WAV); playlist import from Spotify and YouTube by pasting a link; Discord Rich Presence, ListenBrainz and Last.fm scrobbling (you bring your own Last.fm API key); Windows media controls and taskbar buttons; a private session; and signed automatic updates for the installer version.

## Phone and computer

Flowy for Android is the same player on your phone. The computer is the home of your library; a paired phone keeps a full copy and edits it directly. Nothing goes through a Flowy server.

- **Pair with a QR code.** On the computer, open Settings > Devices (Cihazlar), turn on sharing and choose "Add device" (Cihaz ekle). It shows a QR code and a pairing text that expire after 2 minutes. Scan the code from the phone (the camera permission is asked only when the scanner opens) and approve the request on the computer. Nothing is shared until you approve, and "Remove access" cuts a device off at once.
- **One shared account.** Library changes on the computer (likes, playlists, shared folders) reach the phone within a couple of seconds. On the phone you can like and unlike songs, create, rename, delete and reorder playlists and add or remove songs; edits made while the computer is out of reach wait in a queue and are sent in order. Each device can be allowed to edit or not, and to control playback or not.
- **One listening history, if you want it.** Turn it on for a device in Settings > Devices and the two share history, statistics, notes and blocked artists. It is off by default, and clearing the history on one device asks before the other deletes anything.
- **Play the computer's music on the phone.** Stream it from the computer or download it for offline listening. Often-played songs can also be downloaded automatically, within a size limit you set.
- **Remote control and handoff.** The phone can play, pause, skip, seek and set the volume on the computer. "Continue on this device" (Bu cihazda devam et) hands the current queue and position to a paired device in either direction.
- **Made for the phone.** Bottom-sheet menus, playlists you can pull down to search and edit in place, swipe to change songs, speed, pitch and loop controls, lock-screen and notification controls, a home-screen widget, a sleep timer, lyrics cards you can save or share as an image, and Android Auto browsing (open Flowy once on the phone first).
- **Private.** Connections use pinned TLS, per-device tokens and private network addresses only. A private session shares nothing with the other device.

<sub>The interface follows the language of your phone. See the [FAQ](#faq) for known limits.</sub>

<details>
<summary><b>The full feature list</b></summary>

- **Search and browse:** songs and videos on YouTube Music, plus artist, album and playlist pages. Artist pages show the latest release and a full discography you can search, filter and sort. Results are ordered with your own listening in mind, and songs from your library show up right away, also offline. This happens on your device and can be turned off in Settings.
- **Personalised home:** the home page can follow your listening history. The history stays on your computer unless you choose to share it with your own paired phone. You can switch to generic lists or hide artists you do not want to see.
- **Playback:** now-playing view, lyrics from LRCLIB with Latin-letter readings for Japanese, Korean and Chinese, a play queue you can reorder, crossfade, loudness normalisation, skip silence, sound effects (such as lo-fi, echo and reverb), speed and pitch saved per song, and a sleep timer.
- **10-band equalizer** with presets and a preamp.
- **Smart shuffle:** mixes recommended tracks into the queue, and the normal shuffle avoids recently played tracks and repeated artists.
- **Downloads and offline play:** download tracks explicitly, choose the quality and listen without a connection.
- **Chords and instrument panel:** chords and key are recognised locally from the audio (no network involved), with guitar, ukulele and piano diagrams, transposing and capo.
- **Library:** liked songs, local playlists, filtering and sorting, a duplicate finder, and a quick search palette (Ctrl+K).
- **Your own music:** add folders in Settings > Library > Local files and Flowy plays MP3, FLAC, M4A, OGG Vorbis, Opus and WAV with their tags and covers, mixed with YouTube Music songs. Files are only read, never copied or uploaded.
- **Smart playlists:** favourites of the last 30 days, forgotten liked songs and new discoveries, all computed on your computer.
- **Share a list with a friend:** an optional setting adds "Send to a friend", which saves a small `.flowy-share` file with song names and YouTube Music links, no audio or account data.
- **Skip non-music parts:** an optional SponsorBlock setting skips talking and intro sections in music videos.
- **Year in review:** the Statistics page can play a "Yılın özeti" story of your listening year, on the computer and on the phone, built from your top song's cover and waveform. Your year, week, month, top songs or a single song can also be turned into a card to save, copy (computer) or share (phone).
- **Settings and playlist files:** Settings > Advanced exports and imports your preferences (with your ratings, notes and tags) as a JSON file, and a playlist's menu exports it as M3U8 or JSON.
- **Phone and computer:** QR pairing, one shared library, remote control, handoff and automatic downloads over your home network (see [Phone and computer](#phone-and-computer)).
- **Interface languages:** Turkish, English, Spanish, German, Portuguese (Brazil), French, Russian and Japanese, chosen automatically from your system or set in Settings (Language).
- **Import:** bring in Spotify and YouTube playlists by pasting a link (Library, then Import playlist). The account-free Spotify route reads at most the first 100 tracks of a list; copying the whole list from Spotify works around that. "Import from file" reads Exportify CSV, Apple Music / iTunes library XML, M3U/M3U8, text lists (one "Artist - Song" per line, either order, also pasted) and the Spotify data archive; files are read only on your device and an interrupted import can be resumed. You can also transfer your YouTube Music profile (liked songs and playlists) by signing in.
- **Connections:** Discord Rich Presence, ListenBrainz and Last.fm scrobbling (you bring your own Last.fm API key). Once Discord is connected, a separate setting lets friends join your session from Discord.
- **Artist statistics:** public figures on artist pages (Spotify monthly listeners via a MusicBrainz match) and the opt-in Flowy play count for the month. Your own listening statistics are computed on your computer.
- **Game mode:** while a game is running, Flowy uses as few resources as possible and the music keeps playing.
- **Performance presets:** Battery-friendly, Balanced and Smooth, plus a light mode that turns off visual effects.
- **Themes:** Klasik, Plakçı, Sinema, Hi-Fi, Flowfy, Flowtube and Simsiyah, on the computer and the phone (see [Themes](#themes)).
- **Look and feel:** custom title bar, accent colour from the cover art, Mica or Acrylic transparency, software rendering on computers where OpenGL cannot start.
- **Mini player (Windows):** a small window that stays on top, in three sizes, with colours taken from the cover, the current lyric line, and like, volume and seek controls. It keeps working in game mode.
- **Lyrics cards:** pick up to five lines and turn them into an image with the cover, its colours and the song's waveform. Choose a look and a size (post or story), then save or copy it on the computer, or save or share it on the phone.
- **Keyboard shortcuts:** press F1 or Ctrl+/ inside the app for the full list.
- **Private session** and **automatic updates** with a signature check (installer version only).

</details>

## How it compares

| | **Flowy** | YouTube Music (web, free tier) | Spotify (free tier) |
|---|---|---|---|
| Ads | None | Yes | Yes |
| Offline downloads | Yes, free | Premium only | Premium only |
| Needs an account to listen | No | | Yes |
| Source code | Open, GPL-3.0-or-later | Closed | Closed |

The other columns describe the providers' public free tiers; blank means this README makes no claim. Flowy is an independent project and is not affiliated with or endorsed by Google, YouTube or Spotify. It reads from YouTube Music and follows its availability.

## Install

### Windows

Get the latest version from the [GitHub Releases page](https://github.com/alperensu/flowy/releases/latest). Windows, Android and Linux downloads are on the same release page. For Windows, choose one of these two files:

- **`Flowy_<version>_x64-setup.exe` (recommended):** the installer. It needs no administrator rights and installs for your user only, into `%LOCALAPPDATA%\Flowy`. It adds Start menu and desktop shortcuts and can be removed from "Apps & features".
- **`Flowy_<version>_x64-portable.zip`:** the portable version. Extract the zip into a folder and run `Flowy.exe`. It does not update itself; download the new zip when a new version comes out.

Windows 10 or 11 (64-bit) is required.

### Android

The Android app is not on Google Play. Download the signed APK from the same GitHub release page as the Windows files. Use `arm64-v8a` for almost every phone; `x86_64` is for emulators and x86 devices. Android 8.0 or newer is required, and Android will ask you to allow installing apps from the browser or file manager you used. You'll find the SHA-256 hashes in `SHA256SUMS.txt` on that page.

The app can check for updates itself and asks the system installer to confirm them.

### Linux (experimental)

Download `Flowy-<version>-x86_64.AppImage` from the same release page, make it executable and run it:

```bash
chmod +x Flowy-<version>-x86_64.AppImage
./Flowy-<version>-x86_64.AppImage
```

It needs a 64-bit (x86_64) system about as recent as Ubuntu 22.04 or newer. It was tried on KDE Plasma and GNOME, on virtual machines only. Media keys, the tray icon and the mini player are included. Global shortcuts, game mode and the AI assistant connection are Windows only for now, and YouTube Music sign-in uses a code you enter in your browser. When a new version is out, Flowy tells you and opens the release page; it does not update itself on Linux.

<details>
<summary><b>The "Windows protected your PC" warning</b></summary>

<br>

Flowy's installer is signed with Flowy's own update key (minisign / Ed25519), not with a paid Windows code-signing certificate. The app checks that signature before it installs an update, but Windows does not know that key, so SmartScreen may show a warning the first time you open the installer. To continue, click **More info, then Run anyway**.

To check that your file is the one on the release page, compare its SHA-256 hash with the one in the release notes:

```powershell
Get-FileHash .\Flowy_<version>_x64-setup.exe -Algorithm SHA256
```

</details>

## Keyboard shortcuts

Press **F1** or **Ctrl+/** inside the app to see this list.

<details>
<summary><b>All shortcuts</b></summary>

<br>

| Keys | Action |
|---|---|
| `Ctrl` + `K` | Open or close quick search |
| `Ctrl` + `L` | Focus the search box |
| `Ctrl` + `F` | Filter the library |
| `F1` / `Ctrl` + `/` | Open or close the shortcut list |
| `Alt` + `Left` / `Right` | Go back / forward (the mouse back and forward buttons work too) |
| `Alt` + `Home` | Go to the home page |
| `Ctrl` + `Shift` + `L` | Open liked songs |
| `Ctrl` + `N` | New playlist |
| `Esc` | Close the open menu or window |
| `Space` | Play / pause |
| `Enter` | Activate the focused button, play the focused row |
| `Ctrl` + `Right` / `Left` | Next / previous song |
| `Ctrl` + `Up` / `Down` | Volume up / down |
| `Shift` + `Right` / `Left` | Seek 5 seconds forward / back |
| `M` | Mute / unmute |
| `Ctrl` + `S` | Cycle the shuffle mode (Off, Shuffle, Smart) |
| `Ctrl` + `R` | Cycle the repeat mode |
| `Ctrl` + `D` | Like or unlike the current song |
| `,` / `.` | Slower / faster playback |
| `A` / `B` / `L` | Loop start / loop end / loop off |
| `Up` / `Down` | Move through quick search results |
| `Menu` / `Shift` + `F10` | Open the menu of the focused item |
| `Alt` + `Up` / `Down` | Move the focused queue item |
| `Delete` / `Backspace` | Remove the focused queue item |
| `Ctrl` + `A` | Select all in the queue or in a playlist |

</details>

## AI agents (MCP)

Flowy can let AI agents on your own computer (Claude Desktop, Claude Code, Cursor and other
[Model Context Protocol](https://modelcontextprotocol.io) clients) control it. It is **off by
default**: turn it on in **Settings > Connections > AI agents**, then copy the JSON snippet shown
there into your agent's MCP configuration. It points at `flowy-mcp.exe`, which ships next to
`Flowy.exe`:

```json
{ "mcpServers": { "flowy": { "command": "C:\\Path\\To\\Flowy\\flowy-mcp.exe" } } }
```

- **What agents can do:** search, play/pause/skip/seek/volume, play a track or playlist, manage the
  queue, create and rename playlists, add and remove tracks, like and unlike, read listening stats
  and change a short list of safe settings (performance preset, theme, accent, crossfade,
  normalization, EQ preset, sleep timer, language, smart playlists, lyrics auto-open).
- **What they cannot do:** delete playlists, clear the library, history or stats, touch accounts,
  cookies, tokens, Discord or listen-together, send anything out of your computer, read file paths,
  update, restart or quit Flowy.
- **How it is protected:** `flowy-mcp.exe` never touches your data; it forwards calls to the running
  Flowy over a local named pipe that only your Windows user can open (remote clients are rejected).
  A random 32-byte key, stored in `mcp.json` in Flowy's data folder with owner-only access, is
  checked on every connection; **Rotate key** in the settings replaces it and drops open
  connections. Messages are capped at 256 KiB, 20 requests per second per connection and 4
  connections, and list results are capped.
- **Visibility:** every change an agent makes shows a "AI agent: ..." toast and a line (action name
  only) in the log.

## Privacy

- Flowy has no server of its own for your data and needs no account. No analytics or tracking: the only things that ever leave your computer besides the music requests are opt-in, an anonymous play counter and crash reports, both off until you say yes.
- Your listening history, library and settings stay on your computer: the database in `%APPDATA%\Flowy`, caches in `%LOCALAPPDATA%\Flowy`.
- **Automatic playlists** are on by default. As with radio, Flowy sends selected seed song and artist IDs to YouTube Music, along with album IDs for new releases, never your listening history, play counts, times or mood tags. YouTube sees normal connection details such as your IP address and visitor ID. Radio requests are anonymous. Release and album requests use the regular client. A background round uses at most 21 song, 15 artist and 10 album IDs, once a day at most, with up to three requests at a time. It waits when offline, on a metered connection or in game mode. Manual refresh can use a metered connection or run in game mode. Turn off Automatic playlists to hide them and stop refreshes. Turning off listening statistics also stops generation. Clearing history or statistics deletes generated lists and keeps saved copies. Private listening is excluded and private snoozes expire when the session ends.
- Sharing with your phone is off until you turn it on and approve a device. It runs over your local network only; no library data goes to a Flowy server.
- You can delete your listening history in Settings > Privacy, and uninstalling does not touch your data folders.

<details>
<summary><b>The full privacy notes: what talks to what</b></summary>

<br>

- For searching and playback the app talks to YouTube Music, and to LRCLIB for lyrics. When you download or refresh the headphone list, Flowy gets the OPRA profile list from opra.roonlabs.net; the model you pick is not sent. Those services have their own privacy terms. Artist pages may also contact MusicBrainz and Spotify's public pages to show artist statistics.
- **Signing in to YouTube is optional.** "Sign in with YouTube Music" opens Google's own page in a separate window (Microsoft Edge WebView2) that only opens Google and YouTube sign-in pages over https. Flowy does not see your password or read the page. It keeps only your YouTube session cookies, in the Windows credential store, and deletes them when you sign out; the window's temporary browser profile is deleted when it closes. The window turns off Chromium's device-bound sessions, because that key would be lost with the temporary profile. Signing in with a code is still available.
- Flowy sets the country and language of YouTube Music requests from your Windows region. If the region cannot be read, it falls back to Turkey.
- It contacts GitHub (api.github.com and the release files) to look for new versions. Automatic updates can be turned off in Settings > Updates. A Spotify or YouTube link you give to the playlist import is sent to that service.
- **Opt-in play counter:** Flowy can count listens per artist. It is off by default and you are asked once. If you agree, only the YouTube channel id of the artist and, optionally, the YouTube video id of the song are sent to a small Cloudflare Worker (source in [`services/sayac`](services/sayac)). No user agent or account is stored. Your IP address is used for rate limits and is not written to the counter database. Nothing is sent in a private session. You can turn it off any time in Settings.
- **Crash and freeze reports:** Settings > Privacy has an option with three states: Ask (the default), Always and Never. A report holds the app version, the Windows version, the error message and the last log lines. Your folders and account details are not included, and memory dumps stay on your computer.
- **Phone and computer:** a paired device receives only the folders, playlists and (if you allow it) likes you chose to share, plus what is playing unless you are in a private session. Listening history, statistics, notes and blocked artists are exchanged only after you turn that on for the device; it is off by default. Connections are encrypted with a pinned certificate, use per-device tokens and only accept private network addresses. Flowy does not add firewall rules.
- **Optional SponsorBlock:** when you turn it on, a short digest of the playing song's id is sent to SponsorBlock to look up non-music sections.
- **Optional listening together through Discord:** when you connect Discord and allow it in Settings > Connections, the playing song and position are relayed through the same Worker as the play counter.
- Discord, ListenBrainz and Last.fm only receive data if you connect them. Secrets such as tokens are kept in the Windows credential store, not in plain files. A private session sends nothing to them.
- If you send feedback from Settings, the rating, the text you wrote and the app version are sent to the same Worker.
- You can delete your listening history in Settings > Privacy.
- Uninstalling does not delete the data folders. To remove everything, delete the two folders by hand.

</details>

## FAQ

<details>
<summary><b>Is it really free?</b></summary>

<br>

Yes. Flowy has no ads, no subscription and no paid tier. It is free software under the GPL-3.0-or-later license.

</details>

<details>
<summary><b>Do I need a Google or YouTube account?</b></summary>

<br>

No. Search, browsing and playback work without one. Signing in is optional, for example to transfer your YouTube Music profile (liked songs and playlists). Playlists from Spotify or YouTube can also be imported by pasting a link.

</details>

<details>
<summary><b>Which languages does the interface support?</b></summary>

<br>

Turkish, English, Spanish, German, Portuguese (Brazil), French, Russian and Japanese. Flowy picks one from your system language and falls back to English; you can change it in Settings (Language). All eight languages are fully translated in this version. If a line reads wrong in your language, a correction is welcome. The translation catalogues are in `crates/flowy-app/lang`, and [CONTRIBUTING.md](CONTRIBUTING.md) explains how to fix or add a language.

</details>

<details>
<summary><b>Does it run on macOS, Linux or iPhone?</b></summary>

<br>

There is an experimental Linux version (see [Install](#install)). There is no macOS or iPhone version. Flowy also runs on Windows 10 and 11 (64-bit) and on Android 8.0 or newer.

</details>

<details>
<summary><b>Do my phone and computer need the internet or an account to sync?</b></summary>

<br>

No account and no Flowy server. They sync directly over your local network, so both need to be on the same network (for example the same Wi-Fi) for changes to move. The phone keeps working without the computer: it shows the last copy and plays your offline downloads, and edits wait until the computer can be reached again. Streaming songs from YouTube Music still needs the internet.

</details>

<details id="known-limits">
<summary><b>What are the known limits?</b></summary>

<br>

- Sharing between devices works on the same local network only.
- Likes made on the phone before you paired it, or before version 0.5.6, reach the computer once you move them (Settings > Devices > "Kitaplığı hesaba taşı"). If you later unlike a moved song on the computer, it stays liked on the phone.
- The Android app is installed from GitHub, not from Google Play.
- The phone and computer features are tested with automated tests and on the Android emulator, not yet on many real phones, and Android Auto has not been tried in a real car.
- Sharing the listening history needs version 0.6.1 or newer on both the phone and the computer.

</details>

<details>
<summary><b>Can I listen offline?</b></summary>

<br>

Yes. Download tracks, albums or playlists yourself, pick the quality in Settings > Downloads, and they play without a connection. Nothing is downloaded unless you ask for it.

</details>

<details>
<summary><b>How do updates work?</b></summary>

<br>

The installer version checks GitHub for new releases and verifies a signature before it installs anything. You can turn this off in Settings > Updates. The portable version never updates itself.

</details>

<details>
<summary><b>Where is my data, and how do I remove it?</b></summary>

<br>

The database is in `%APPDATA%\Flowy` and the caches are in `%LOCALAPPDATA%\Flowy`. Uninstalling leaves them in place, so delete those two folders to remove everything. You can also clear your listening history in Settings > Privacy.

</details>

<details>
<summary><b>Windows says it protected my PC. Is the file safe?</b></summary>

<br>

The installer is signed with Flowy's own key rather than a paid Windows certificate, so SmartScreen does not recognise it. See [the warning explained](#install) above, including how to compare the SHA-256 hash with the one in the release notes.

</details>

## Roadmap

These are planned. None of them has shipped yet; there are no dates and the order is not a promise.

- [ ] **Listen together on the same network:** play the same song in sync on several devices at home.
- [ ] **Chromecast from the desktop:** send playback to a Chromecast.
- [ ] **Backup and restore in one step:** save your whole library and settings and bring them back. Today you can export and import your settings and export a playlist as a file (see the full feature list).
- [ ] **Daily mixes:** personal mixes built from your listening.
- [ ] **Wake-up alarm:** start a playlist at a time you choose.
- [ ] **Shuffle mode per playlist:** each playlist, album, artist page and search remembers its own Off, Shuffle or Smart setting.

Ideas and votes are welcome in the [issues](https://github.com/alperensu/flowy/issues).

## Build from source

You need Rust (stable, MSVC toolchain) and Visual Studio Build Tools (C++ workload). The Android app is built from the `android/` folder with Gradle and the Android NDK.

```
cargo build --workspace
cargo test --workspace
cargo run -p flowy-app --release
```

For the release files (installer, portable zip, signature) see [docs/release.md](docs/release.md) (in Turkish).

<details>
<summary><b>Development flags and how the screenshots are made</b></summary>

<br>

- `FLOWY_DATA_DIR=<folder>`: keeps the database (`flowy.db`) and caches (`images/`, `ytmusic/`) in this folder. Without it, the database lives in `%APPDATA%\Flowy` and the caches in `%LOCALAPPDATA%\Flowy`. Use a temporary folder for manual and demo runs so that real user data is not touched.
- `--demo-play "query"`: searches and plays the first results at low volume (at most 15%), for measurements and screenshots. Debug builds only.
- `--demo-route <page>`: opens a page at startup (`home`, `search:<query>`, `library`, `artist:<id>`, `album:<id>`, `playlist:<id|liked|local:N>`, `now`, `settings`, `queue`, `palette[:<query>]`), for the screenshots in `docs/design/shots/`. Debug builds only.
- `--software-fallback`: the flag the app uses to restart itself when OpenGL cannot start. It opens with software rendering and shows the fallback notice. The persistent `ui.gl_failed` flag is written only by a real OpenGL start-up failure, not by this flag; the "Retry OpenGL" option in Settings > Appearance clears it.
- **Screenshots:** `crates/flowy-app/tests/readme_shots.rs` renders the real interface with the offscreen software renderer and invented demo data, so no window opens and no user data is read. Run it with `FLOWY_README_DIR=<folder> cargo test -p flowy-app --test readme_shots`, then `python scripts/readme-shots.py <folder>` crops and compresses the images into `assets/readme/`. Mica and Acrylic are operating-system effects that this renderer cannot draw, and glass blur is switched off for the queue and quick search shots for the same reason.

</details>

## Contributing

Bug reports, ideas and pull requests are welcome. **Translations are welcome too**, both for these README files and for the app interface (the missing texts are listed by `python scripts/i18n-extract.py --stats`). See [CONTRIBUTING.md](CONTRIBUTING.md) for how to build, test and send a change. CI runs `cargo fmt --all --check`, `cargo clippy --workspace --all-targets -- -D warnings` and `cargo test --workspace`.

## Star history

<a href="https://star-history.com/#alperensu/flowy&Date">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="https://api.star-history.com/svg?repos=alperensu/flowy&type=Date&theme=dark">
    <source media="(prefers-color-scheme: light)" srcset="https://api.star-history.com/svg?repos=alperensu/flowy&type=Date">
    <img alt="Star history chart" src="https://api.star-history.com/svg?repos=alperensu/flowy&type=Date" width="600">
  </picture>
</a>

## License

GPL-3.0-or-later. See the [LICENSE](LICENSE) file for details.

## Acknowledgements

Flowy stands on a lot of open-source work:

- [RustyPipe](https://crates.io/crates/rustypipe) for talking to YouTube Music.
- [Slint](https://slint.dev) for the user interface, and [window-vibrancy](https://crates.io/crates/window-vibrancy) for the Mica and Acrylic window backgrounds.
- [Symphonia](https://crates.io/crates/symphonia) for decoding, [cpal](https://crates.io/crates/cpal) for audio output and [rubato](https://crates.io/crates/rubato) for resampling.
- [RustFFT](https://crates.io/crates/rustfft) for the chord analysis.
- [SQLite](https://www.sqlite.org) through [rusqlite](https://crates.io/crates/rusqlite) for your library.
- [minisign-verify](https://crates.io/crates/minisign-verify) for checking update signatures.
- [LRCLIB](https://lrclib.net) for synced lyrics, [MusicBrainz](https://musicbrainz.org) for artist matching, and [ListenBrainz](https://listenbrainz.org) and [Last.fm](https://www.last.fm) for scrobbling.
- [Lucide](https://lucide.dev) for the icons (ISC license).
