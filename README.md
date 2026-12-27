# Genesis

<p align="center">
  <img src="assets/logo/genesis-icon-256.png" width="112" alt="Genesis icon">
</p>

A quiet, local-first PDF reader built with [GPUI Kit](https://gpui-kit.com) on
[GPUI](https://gpui.rs), SQLite, and optional Hugging Face Storage Bucket sync.

Runs on macOS and Linux, on both x86_64 and arm64.

![reader-screen](assets/docs/reader-screen.png)

## Features

- **Library** – import PDFs with the file picker or drag & drop; files are
  stored content-addressed with cached cover thumbnails.
- **Categories** – label documents in the library and filter by category, with
  chips under the search bar. Categories are local to this device and are not
  uploaded to the bucket.
- **Reader** – crisp page rendering with [hayro](https://github.com/LaurenzV/hayro)
  (pure Rust), page navigation, zoom, fit-to-width and full screen.
- **Resume where you left off** – page and zoom are saved per document and
  shown as progress in the library.
- **Contents, bookmarks, highlights, text selection** – the PDF outline in a
  sidebar, `b`/`m` for bookmarks, drag to select text, highlight or underline it
  in seven colors, and `⌘C` to copy.
- **Explain a passage** – select text and ask any OpenAI-compatible model
  (llama.cpp, Ollama, LM Studio, or a hosted API) to explain it inline.
  Thinking, reasoning effort, and sampling parameters are configurable in
  Settings.
- **Optional bucket sync** – pull and upload PDFs through a Hugging Face
  Storage Bucket's S3-compatible API, or through a local mount of the bucket
  (for example [hf-mount](https://github.com/huggingface/hf-mount)) to skip the
  network round trips, with optional auto sync at launch and every five minutes.
- **In-app updates** – check for a newer GitHub release from **Genesis →
  Check for Updates…**, download and verify it, install
  it in place, and restart.

## Install

Prebuilt releases are available for macOS and Linux (x86_64 and arm64):

```sh
curl -fsSL https://genesis.khaile.dev/install.sh | sh
```

On macOS this puts `Genesis.app` in `/Applications` (or `~/Applications`); on
Linux it installs the binary, desktop entry and icon under `~/.local`. Pin a
version or change the prefix with `sh install.sh v0.1.0` or
`PREFIX=/opt/genesis sh install.sh`; `sh install.sh --help` lists everything.

> **macOS Gatekeeper:** releases are ad-hoc signed, not notarized. If the app
> was downloaded in a browser, Control-click it in Finder and choose **Open**.
> Downloads made by the install script are not quarantined.

## Build from source

```sh
cargo run # or: cargo run -- /path/to/book.pdf
```

Requires Rust 1.88 or newer.

The project is a Cargo workspace:

- `crates/genesis` – the binary entry point that wires services together.
- `crates/genesis-ui` – the GPUI application layer: views, theme, fonts, and
  shared UI state.
- `crates/genesis-core` – documents, library state, preferences, bucket sync,
  and the LLM client.
- `crates/genesis-pdf` – page layout, rendering, text, and covers.
- `crates/genesis-types` – shared domain types used across the crates.

Use `cargo nextest run --workspace` to run every crate's tests.

- **macOS:** if the build reports a missing Metal toolchain, run
  `xcodebuild -downloadComponent MetalToolchain` once.
- **Linux:** needs a Wayland/X11 stack, fontconfig and a Vulkan driver. On
  Debian/Ubuntu:

```sh
sudo apt install build-essential clang pkg-config \
  libfontconfig1-dev libfreetype-dev \
  libwayland-dev libxkbcommon-dev \
  libx11-xcb-dev libxcb1-dev libxcb-render0-dev libxcb-shm0-dev \
  libvulkan-dev
```

## Sync with a Hugging Face bucket

Create a Storage Bucket and an access token with read (or write) access, then
choose **Generate S3 credentials** from the token's menu. In Genesis, open
**Settings** (`⌘,`), fill in the namespace, bucket, folder prefix (default
`pdfs`), access key and secret, then **Save**. **Test connection** probes the
values on the form without applying or saving them; **Sync now** (`⌘S`) runs
with the values on the form without saving them. Settings opens as a modal
over the page you are on, so you can change a setting mid-document and keep
your reading position.

The same Settings dialog also changes the theme, interface font family and
text size, and the AI assistant's model settings. Everything is stored
locally in the app database.

The same values can come from the environment:

```sh
export HF_BUCKET=namespace/bucket
export HF_S3_ACCESS_KEY=HFAK...
export HF_S3_SECRET_KEY=...
```

Environment values override the stored settings for that run and are never
saved into the app database.

## Where your data lives

- macOS: `~/Library/Application Support/genesis/` and
  `~/Library/Caches/genesis/covers/`
- Linux: `$XDG_DATA_HOME/genesis/` and `$XDG_CACHE_HOME/genesis/covers/`

The library database is `genesis.db`; cover thumbnails are cached separately.

## License

Application code is [MIT licensed](LICENSE). Bundled fonts (Inter and
Literata) are under the SIL Open Font License; see `assets/fonts/LICENSE-*`.
