# Genesis

<p align="center">
  <img src="assets/logo/genesis-icon-256.png" width="112" alt="Genesis icon">
</p>

A quiet, local-first PDF reader built with [GPUI Kit](https://gpui-kit.com) on
[GPUI](https://gpui.rs), SQLite, and optional Hugging Face Storage Bucket sync.
Runs on macOS and Linux.

![reader-screen](assets/docs/reader-screen.png)

## Features

- **Library** – import PDFs, browse covers, and filter by local categories.
- **Reader** – crisp page rendering, zoom, fit-to-width, full screen, and
  resume where you left off.
- **Contents & annotations** – outline sidebar, bookmarks, highlights, and
  text selection with copy.
- **Explain a passage** – ask any OpenAI-compatible model about selected text.
- **Optional sync** – sync PDFs through a Hugging Face Storage Bucket.

## Install

```sh
curl -fsSL https://genesis.khaile.dev/install.sh | sh
```

On macOS this installs `Genesis.app` in `/Applications` (or `~/Applications`);
on Linux it installs under `~/.local`. Releases are ad-hoc signed, so if macOS
blocks a browser-downloaded copy, Control-click it in Finder and choose **Open**.

## Build

```sh
cargo run # or: cargo run -- /path/to/book.pdf
```

Requires Rust 1.88 or newer. On Linux you also need a Wayland/X11 stack,
fontconfig, and a Vulkan driver. On macOS, if the build reports a missing Metal
toolchain, run `xcodebuild -downloadComponent MetalToolchain` once.

## Sync

Configure a Hugging Face Storage Bucket and credentials in **Settings** (`⌘,`),
or set `HF_BUCKET`, `HF_S3_ACCESS_KEY`, and `HF_S3_SECRET_KEY` in the
environment. See the in-app **Test connection** and **Sync now** (`⌘S`)
actions.

## Data

- macOS: `~/Library/Application Support/genesis/` and
  `~/Library/Caches/genesis/covers/`
- Linux: `$XDG_DATA_HOME/genesis/` and `$XDG_CACHE_HOME/genesis/covers/`

## License

Application code is [MIT licensed](LICENSE). Bundled fonts (Inter and
Literata) are under the SIL Open Font License; see `assets/fonts/LICENSE-*`.
