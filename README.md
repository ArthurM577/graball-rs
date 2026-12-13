<div align="center">

<img src="docs/icon.png" width="96" alt="GrabAll icon">

# GrabAll

**Download anything, fast.** A tiny download manager written in Rust.
MEGA files & folders, Gofile, Pixeldrain, MediaFire, Google Drive, Dropbox, YouTube, Kick, Twitch, X and plain links,
all in **one ~6 MB `.exe`**, with no Java, no Electron, no installer and no ads.

![Rust](https://img.shields.io/badge/made%20with-Rust-orange?logo=rust)
![Size](https://img.shields.io/badge/size-~6%20MB-blue)
![RAM](https://img.shields.io/badge/RAM-~90%20MB-teal)
![License](https://img.shields.io/badge/license-MIT-green)
![Platform](https://img.shields.io/badge/platform-Windows%20%7C%20Linux%20(CLI)-lightgrey)

<img src="docs/screenshot.png" width="760" alt="GrabAll window">

</div>

---

## Why

Most "MEGA downloaders" need Java (MegaBasterd, JDownloader) or are 100+ MB Electron apps.
GrabAll is a single native program that opens instantly, and does more:

| | GrabAll | MegaBasterd | JDownloader 2 | Browser |
|---|---|---|---|---|
| Needs Java | **no** | yes | yes | no |
| One file, no installer | **yes (~6 MB)** | jar + Java | installer + Java | — |
| MEGA files and folders | ✅ | ✅ | ✅ | ✅ (slow, in memory) |
| Checks MEGA's integrity MAC | ✅ | ✅ | ✅ | ✅ |
| Many connections per file | ✅ | ✅ | ✅ | ❌ |
| Resume after closing | ✅ | ✅ | ✅ | ❌ (MEGA) |
| Gofile / Pixeldrain / MediaFire / Drive / Dropbox | ✅ | ❌ | ✅ | manual |
| YouTube, Kick, Twitch, X… (via yt-dlp) | ✅ | ❌ | ✅ | ❌ |
| Shows how much faster it is, measured | ✅ | ❌ | ❌ | — |

## Features

- **Paste and go.** Paste one link or a hundred. GrabAll figures out what each one is.
- **Notices what you copy.** Copy a link anywhere and a "Download?" bar appears.
- **Many connections at once.** Each file is split into pieces fetched in parallel (8 by default, up to 16).
- **Honest speed-up meter.** Every download starts on a single connection (that's how a browser downloads),
  measures that speed, then opens the other connections and shows the real gain, e.g. `⚡ 4.2× faster than the browser`.
- **Resume anything.** Pause, close the app, turn off the PC: it continues where it stopped.
- **MEGA done right.** Files and whole folders (pick which files), decryption on the fly,
  integrity check with MEGA's own MAC, and automatic waiting when the free transfer quota runs out.
- **File hosts.** Pixeldrain (files and lists), Gofile (folders), MediaFire, Google Drive (large files too) and Dropbox.
- **Video sites.** YouTube, Kick, Twitch, X/Twitter, TikTok, Instagram, Reddit, Vimeo and more through
  [yt-dlp](https://github.com/yt-dlp/yt-dlp) + ffmpeg, both fetched from their official releases the first time you need them.
- **Tidy folders.** Optional auto-sorting into Videos, Music, Pictures, Archives, Programs, Documents, Other.
- **When done:** shut down, sleep, or close the app (with a cancel countdown).
- **Keeps the PC awake** while downloading, plays a sound when a file is ready, flashes the taskbar.
- **Speed limit**, downloads at the same time, connections per file.
- **Drop a `.txt`** full of links on the window (or on the `.exe`) to queue them all.
- **SHA-256 button** to check a finished file. "Open" and "Show in folder" buttons.
- **Lifetime counter**: how much you've downloaded so far.
- Big, readable dark interface. Opens instantly, uses about 90 MB of RAM (most of it is the GPU driver).

## Install

1. Download `GrabAll.exe` from [Releases](https://github.com/ArthurM577/graball-rs/releases/latest).
2. Put it anywhere (e.g. `D:\Apps\GrabAll`) and run it. That's it.

Settings and the download list live in `%APPDATA%\GrabAll`. Delete that folder and the `.exe` to remove every trace.

## Command line

There's also `graball-cli` (Windows and Linux), handy for servers and scripts:

```sh
graball-cli get <link> [more links…] [--dest DIR] [--conns 8]
graball-cli info <mega link>        # name and size, or the folder's file list
```

`GrabAll.exe <link>` opens the window and starts the download right away.

## Build from source

```sh
cargo build --release                                   # window (Windows) + CLI
cargo build --release --no-default-features --bin graball-cli   # CLI only, any OS
cargo build --release --target x86_64-pc-windows-gnu    # Windows .exe from Linux (needs mingw-w64)
cargo test --no-default-features --lib
```

## How it works

- `src/mega.rs`: the public MEGA API. It parses links, derives AES-128 keys, decrypts names, lists folders,
  and computes chunk MACs exactly like MEGA's own clients (unit tests encrypt like MEGA's uploader and check the round trip).
- `src/engine.rs`: the queue. It splits each file into 4 MB pieces aligned to MEGA's chunk layout, workers
  pull pieces from a shared queue, write them in place (`seek_write`), and save progress every 2 s.
- `src/hosts.rs`: turns share pages into real file addresses.
- `src/app.rs`: the window, drawn with [egui](https://github.com/emilk/egui) on OpenGL.
  We measured 84 MB of RAM with OpenGL against 476 MB with wgpu/DX12, so OpenGL it is.
- Zero `unsafe` outside three small Windows calls (memory usage, stay awake, sound).

## Legal

GrabAll is a tool. Only download content you have the right to download, and respect each service's terms.
MEGA, YouTube and the other names belong to their owners; this project is not affiliated with any of them.

## Support ☕

If GrabAll saved you time, you can buy me a coffee in Bitcoin:

```
bc1qm69nlrn9fn53s2hn89jfp9f3jvcuhyfl5976ck
```

A ⭐ on the repo helps other people find it, too.

## License

[MIT](LICENSE)
