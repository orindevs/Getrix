<div align="center">

<img src="docs/assets/logo.png" alt="Getrix logo" width="128" height="128">

# Getrix

**Every download, under your control.**

A fast, private download manager for **Windows, Linux, macOS and Android** —
direct files, video & audio, and torrents in one place.
No account. No ads. No tracking. Your downloads stay on your device.

[![Latest release](https://img.shields.io/github/v/release/orindevs/Getrix?label=release&color=F97316)](https://github.com/orindevs/Getrix/releases/latest)
[![Downloads](https://img.shields.io/github/downloads/orindevs/Getrix/total?color=F97316)](https://github.com/orindevs/Getrix/releases)
[![License: MIT](https://img.shields.io/badge/license-MIT-blue.svg)](LICENSE)
[![Platforms](https://img.shields.io/badge/platforms-Windows%20%7C%20Linux%20%7C%20macOS%20%7C%20Android-555555)](#download)
[![Version](https://img.shields.io/badge/version-v1.0.1-F97316)](https://github.com/orindevs/Getrix/releases/tag/v1.0.1)

[**⬇ Download Getrix**](https://github.com/orindevs/Getrix/releases/latest) ·
[Features](#features) ·
[Screenshots](#screenshots) ·
[Browser extensions](#browser-extensions) ·
[FAQ](#faq)

<img src="docs/assets/desktop-hero-frameless.png" alt="Getrix desktop — downloads, queues and categories, dark theme with custom titlebar" width="880">

</div>

---

## Why Getrix?

Most browsers download one file at a time, slowly, and forget everything when
something goes wrong. Getrix is built to do the opposite:

- **Faster** — files are split across parallel connections so you get the full
  speed your connection can deliver.
- **Resumable** — pause, restart, lose your connection, close the laptop:
  Getrix picks up where it left off instead of starting from zero.
- **Everything in one list** — direct links, media pages and torrents are
  managed side by side, on desktop and on Android, with the same look.
- **Private by default** — no account, no cloud, no analytics. History,
  settings and files live on your device, and permissions like notifications
  and clipboard watching are opt-in.

## Features

### ⚡ Downloads that don't give up
- Multi-connection (segmented) downloading with per-download connection counts
- Pause / resume / retry, including after a restart or a dropped connection
- Speed limits — global or per download — so a big file never hogs your call
- Batch add: paste many links at once, or let Getrix offer links you copy
  (only if you turn clipboard watching on)
- Checksum / integrity details, link refresh for expired URLs, and honest
  error messages when a server refuses a download

### 🎬 Video & audio
- Paste a media page link, see the available qualities with real thumbnails,
  and pick **Best / 1080p / 720p / Audio** — or an exact format
- Best video and audio streams are fetched and merged for you automatically
- Extras where the source provides them: subtitles, SponsorBlock segments,
  split chapters, embedded thumbnails and filename templates
- Login cookies support for sites that need you signed in
- Media tools update themselves in the background — no manual installs

### 🧲 Torrents
- Magnet links and `.torrent` files, managed alongside regular downloads
- File selection before you start, plus peers, trackers and speed views
- Sequential download and **torrent streaming** on desktop, so supported
  media can start playing before the download finishes

### 🗂 Organisation & automation
- **Queues** with concurrency limits and priorities
- **Scheduler** for off-peak hours, with completion actions (notify, sleep,
  shut down)
- **Categories & rules** that sort downloads into the right folders
  automatically (Video, Music, Documents, Programs…)
- Auto-extract archives when they finish, site grabber for pulling files
  from a page, and powerful search/filter/sort across your whole history

### 🌐 Browser integration
- Extensions for **Chrome, Firefox, Brave, Edge, Opera and Vivaldi** hand
  downloads to Getrix automatically — including video and audio from media
  pages (see [Browser extensions](#browser-extensions))
- Guided first-run setup checks your browser connection live

### 📱 Android, done properly
- One merged **Home** list (downloads + history) with a simple
  **Home · + · Settings** bottom bar
- **Quick download**: share a link to Getrix from any app and it lands ready
  to start, with formats and thumbnail already fetched
- Background downloads via a foreground service, with notification
  pause / resume / cancel / retry — screen off, app swiped away, it keeps going
- Share-sheet and `.torrent` intake, ember-glass dark & light themes,
  skeleton loading states, and in-app update checks

### 📡 Remote control (LAN)
- Control desktop Getrix from another device on your **local network** —
  add links and watch progress without sitting at the computer
- Pair by QR code; nothing goes through a Getrix server, because there isn't one

### 🎨 Yours to look at
- Light and dark themes with accent colours, on every platform
- Clean, consistent UI shared between desktop and Android

## Download

Get the latest build from the
[**Releases page**](https://github.com/orindevs/Getrix/releases/latest).

| Platform | Package | Notes |
|---|---|---|
| **Windows** (x64) | `Getrix_x.y.z_x64-setup.exe` | Installer, signed. All six supported browsers verified. |
| **Linux** — Debian/Ubuntu | `Getrix_x.y.z_amd64.deb` | |
| **Linux** — Fedora/RHEL | `Getrix-x.y.z-1.x86_64.rpm` | |
| **Linux** — portable | `Getrix_x.y.z_amd64.AppImage` | Make it executable, then run. |
| **macOS** (Apple Silicon + Intel) | `.dmg` | Currently unsigned/ad-hoc signed — see the note below. Check the latest release for availability. |
| **Android — Full** | `Getrix-android-arm64-full-release.apk` | Complete app including the media engine. Signed; install from GitHub Releases. |
| **Android — Play-safe** | `Getrix-android-arm64-play-release.apk` | Store-compliant build (see below). |

> **Unsigned builds:** some builds are not code-signed yet, so Windows
> SmartScreen may warn (*More info → Run anyway*) and macOS Gatekeeper will
> ask on first open (*right-click → Open*). Every release publishes SHA-256
> checksums — verify them if in doubt.

### Android: Full vs Play-safe — which one do I want?

Getrix for Android ships in two flavours with the **same UI**:

- **Full** (GitHub Releases) — the complete app. Includes the bundled media
  engine (yt-dlp + QuickJS) for video/audio downloads from media pages,
  plus everything else: direct downloads, torrents, quick download,
  background service.
- **Play-safe** — a build prepared to comply with Google Play policy. It
  leaves out the bundled media-extraction engine, so media-page downloading
  is limited, while direct downloads, torrents, organisation and the rest
  of the app work the same.

If you are installing from GitHub, **choose Full**. The Play-safe build
exists so Getrix can also be distributed through Google Play without
policy conflicts.

## Screenshots

### Desktop

| Downloads (dark) | Downloads (light) |
|---|---|
| <img src="docs/assets/desktop-main-dark.png" alt="Getrix desktop main window, dark theme" width="440"> | <img src="docs/assets/desktop-main-light.png" alt="Getrix desktop main window, light theme" width="440"> |

| Transfer details | Add download |
|---|---|
| <img src="docs/assets/desktop-details.png" alt="Getrix desktop transfer details panel" width="440"> | <img src="docs/assets/desktop-add.png" alt="Getrix desktop add-download dialog" width="440"> |

| Settings | Torrents |
|---|---|
| <img src="docs/assets/desktop-settings-dark.png" alt="Getrix desktop settings, dark theme" width="440"> | <img src="docs/assets/desktop-torrents.png" alt="Getrix desktop torrents view" width="440"> |

| Welcome setup | Appearance & accent colors |
|---|---|
| <img src="docs/assets/desktop-onboarding.png" alt="Getrix desktop welcome setup" width="440"> | <img src="docs/assets/desktop-appearance.png" alt="Getrix desktop appearance settings" width="440"> |

### Android

| Home (dark) | Home (light) | Add download | Quick download settings |
|---|---|---|---|
| <img src="docs/assets/android-home-dark.png" alt="Getrix Android home, dark theme" width="200"> | <img src="docs/assets/android-home-light.png" alt="Getrix Android home, light theme" width="200"> | <img src="docs/assets/android-add-sheet.png" alt="Getrix Android add-download sheet" width="200"> | <img src="docs/assets/android-quick-download.png" alt="Getrix Android quick download settings" width="200"> |

| Fetching formats (skeleton + glass) | Settings & appearance | Welcome tour |
|---|---|---|
| <img src="docs/assets/android-skeleton-glass.png" alt="Getrix Android fetching media formats" width="200"> | <img src="docs/assets/android-settings-dark.png" alt="Getrix Android settings, dark theme" width="200"> | <img src="docs/assets/android-onboarding-dark.png" alt="Getrix Android welcome tour" width="200"> |

## Getting started

1. **Install** Getrix for your platform from the
   [latest release](https://github.com/orindevs/Getrix/releases/latest) and
   open it — the setup guide walks you through your download folder, browser
   extension and preferences in under a minute.
2. **Connect your browser** (desktop): install the Getrix extension when
   prompted, then click any download link as usual — Getrix takes over
   automatically.
3. **Or just paste a link**: click/tap **Add download** and paste anything —
   a file URL, a video page, a magnet link or a `.torrent`. Getrix works out
   what it is and shows you the options (files, size, quality, save location)
   before anything starts.
4. **On Android**, you can also **share** a link to Getrix from any app —
   with Quick download on, it arrives ready to start.

## Browser extensions

Extensions hand browser downloads (and media pages) straight to the desktop
app. Grab the zip for your browser from the
[latest release](https://github.com/orindevs/Getrix/releases/latest):

| Browser | Package | Install |
|---|---|---|
| Chrome | `getrix-chrome.zip` | Unzip → `chrome://extensions` → Developer mode → *Load unpacked* |
| Brave | `getrix-brave.zip` | Unzip → `brave://extensions` → Developer mode → *Load unpacked* |
| Edge | `getrix-edge.zip` | Unzip → `edge://extensions` → Developer mode → *Load unpacked* |
| Opera | `getrix-opera.zip` | Unzip → `opera://extensions` → Developer mode → *Load unpacked* |
| Vivaldi | `getrix-vivaldi.zip` | Unzip → `vivaldi://extensions` → Developer mode → *Load unpacked* |
| Firefox | `getrix-firefox.zip` | `about:debugging` → *This Firefox* → *Load Temporary Add-on* |

The desktop app's setup guide also walks you through this and verifies the
connection live, so you know it works before you rely on it.

## Privacy

- **No account, no cloud, no tracking, no ads.** There is no Getrix server
  collecting your downloads or history.
- Your download list, history and settings are stored **locally** on your
  device.
- Clipboard watching and notifications are **opt-in**; nothing is watched
  unless you turn it on.
- Remote control works over your **local network** only, paired by QR code.
- The only network traffic Getrix makes is the downloads you ask for, the
  media/torrent connections they need, and update checks (app releases and
  media tools). Torrent peers can see your IP address, as with any torrent
  client — Getrix warns you about this where it matters.

## FAQ

**Is Getrix free?**
Yes — free and open source under the MIT license.

**Why does my browser warn about the installer?**
Some builds aren't code-signed yet (see the note under
[Download](#download)). Verify the published SHA-256 checksum if you want
to be sure the file is genuine.

**A video site says "sign in" or blocks the download. What now?**
Some sites rate-limit or bot-check certain networks and require a signed-in
session. Use Getrix's login-cookies option for that site, and make sure the
media tools are up to date (they update automatically; you can also check
in Settings). Getrix shows an honest error rather than pretending.

**What's the difference between the two Android APKs?**
See [Full vs Play-safe](#android-full-vs-play-safe--which-one-do-i-want) —
short version: installing from GitHub, take **Full**.

**Does Getrix work when the app is closed / screen is off (Android)?**
Yes. Downloads run in a foreground service with a notification you can
pause/resume/cancel from, so they continue with the screen off or the app
swiped away.

**Can I control Getrix from my phone or another computer?**
Yes — enable [remote control](#-remote-control-lan) on desktop and pair
over your local Wi-Fi/LAN by QR code. It never leaves your network.

**Can I watch a torrent before it finishes?**
On desktop, supported media torrents can stream while downloading
(sequential download). How well it plays depends on peer speed and the
file format.

**Does Getrix upload anything?**
Only what torrents inherently do (seeding to peers while a torrent is
active, which you can pause/stop) and the requests needed to fetch your
downloads and check for updates. No telemetry.

## Building from source

Getrix is written in **Rust** with a **Tauri 2** shell and a
React/TypeScript UI; Android uses Tauri with an embedded Python media
runtime (Full flavour).

Prerequisites: Rust (stable, MSRV 1.89 — see `rust-toolchain.toml`),
Node.js, and the
[Tauri 2 system dependencies](https://tauri.app/start/prerequisites/) for
your OS.

```bash
git clone https://github.com/orindevs/Getrix.git
cd Getrix

# Desktop app (development)
#   see app/ for the Tauri project and UI
cargo check --workspace        # core crates

# Browser extensions
cd extensions && npm install && npm run build   # see extensions/package.json
```

Release installers/APKs are produced by the GitHub Actions workflows in
this repository. Note that Android Full builds bundle third-party media
components (below), and Play-safe builds are produced with the
corresponding flavour flag.

## License & attribution

Getrix is released under the **[MIT License](LICENSE)** —
© 2026 The Getrix Contributors. Publisher: **Orin Developers**.

Getrix bundles or downloads third-party components, each under its own
license:

- **[yt-dlp](https://github.com/yt-dlp/yt-dlp)** — media extraction engine
  (Full builds), under the Unlicense.
- **[FFmpeg](https://ffmpeg.org/)** — merging/converting media, under the
  **LGPL** (builds used by Getrix are LGPL; FFmpeg source is available from
  ffmpeg.org). Getrix does not modify FFmpeg.
- **[QuickJS](https://bellard.org/quickjs/)** (+ ejs) — JavaScript runtime
  used by the media engine, under the MIT license.
- Rust and npm dependencies retain their respective licenses; see
  `docs/licenses/` and the release SBOM in this repository.

Getrix is a general-purpose download tool. Please only download content
you have the right to download, and respect the terms of the sites you
use it with.

---

<div align="center">

**Getrix** — every download, under your control.
[Download](https://github.com/orindevs/Getrix/releases/latest) ·
[Report an issue](https://github.com/orindevs/Getrix/issues)

</div>
