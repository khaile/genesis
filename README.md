# Genesis

<p align="center">
  <img src="assets/logo/genesis-icon-256.png" width="112" alt="Genesis icon">
</p>

A quiet, local-first PDF reader built with [GPUI](https://gpui.rs) (the Rust UI
framework behind Zed), SQLite, and optional Hugging Face Storage Bucket sync.

![Library](docs/library.png)

## Features

- **Library** – import PDFs with the native file picker or drag & drop; every
  file is stored content-addressed under the app's data directory, with a
  cached first-page cover thumbnail.
- **Reader** – crisp page rendering with [hayro](https://github.com/LaurenzV/hayro)
  (pure Rust, CPU rasterizer), page navigation, zoom, fit-to-width, and native
  full screen (`⌃⌘F` / `F11`).
- **Resume where you left off** – the current page and zoom are written to
  SQLite on every change, so reopening a document continues exactly where you
  stopped. Reading progress is shown in the library.
- **Table of contents** – reads the PDF's own outline into a left sidebar,
  with nested entries, page numbers, and the current page highlighted.
- **Bookmarks** – press `b` to mark a page and `m` to open the marks panel;
  bookmarks are stored in SQLite and survive restarts.
- **Text selection** – drag over a page to select its text and copy it with
  `⌘C` / `Ctrl+C`.
- **Hugging Face bucket sync (optional)** – pulls new or changed PDFs from a
  Storage Bucket over its S3-compatible API and uploads local documents that
  aren't in the bucket yet.
- **macOS and Linux**, one codebase, on both x86_64 and arm64. On macOS,
  Genesis can also be used as an alternate PDF handler ("Open With").

![Reader](docs/reader.png)

![Table of contents](docs/contents.png)

## Quick start

```sh
cargo run
# or open a file directly
cargo run -- /path/to/book.pdf
```

Requires Rust 1.92 or newer.

### macOS

If the build fails with `cannot execute tool 'metal' due to missing Metal
Toolchain`, install the Metal toolchain once:

```sh
xcodebuild -downloadComponent MetalToolchain
```

### Linux

GPUI needs a Wayland/X11 desktop stack, fontconfig, and a Vulkan-capable driver.
On Debian/Ubuntu, roughly:

```sh
sudo apt install build-essential clang pkg-config \
  libfontconfig1-dev libfreetype-dev \
  libwayland-dev libxkbcommon-dev \
  libx11-xcb-dev libxcb1-dev libxcb-render0-dev libxcb-shm0-dev \
  libvulkan-dev
```

Package names vary by distribution; consult your distro's GPUI/Zed notes if a
header is missing.

### Arch Linux

The generic Linux release tarball runs on Arch. To build and install a package
from a checkout, use the included `PKGBUILD`:

```sh
sudo pacman -S --needed base-devel rust clang cmake pkgconf \
  fontconfig freetype2 wayland wayland-protocols \
  libxkbcommon libxkbcommon-x11 libxcb xcb-util libx11 \
  vulkan-icd-loader vulkan-headers mesa

cd packaging/arch
makepkg -si
```

## Connecting a Hugging Face bucket

1. Create a Storage Bucket (in the web UI, or `hf buckets create <namespace>/<bucket>`).
2. Create a Hugging Face access token with read (or write) access.
3. In [Access Tokens settings](https://huggingface.co/settings/tokens), open the
   token's menu and choose **Generate S3 credentials**. Copy the `HFAK…` access
   key and the secret (shown once).
4. In Genesis, open **Settings** and fill in the namespace, bucket, folder
   prefix (default `pdfs`), access key, and secret key.
5. **Test connection**, then **Sync now** (or `⌘S` / `Ctrl+S`).

Credentials can also come from the environment, which overrides the saved
settings:

```sh
export HF_BUCKET=namespace/bucket
export HF_S3_ACCESS_KEY=HFAK...
export HF_S3_SECRET_KEY=...
```

The endpoint is `https://<namespace>.s3.hf.co`, region `us-east-1`, path-style
addressing, as documented in the
[Hugging Face S3 compatibility guide](https://huggingface.co/docs/hub/en/storage-buckets-s3).

![Settings](docs/settings.png)

### How sync behaves

- Lists everything under `<prefix>/` in the bucket.
- Downloads PDFs whose ETag or size changed since the last sync (tracked in the
  `sync_state` table), hashing contents so the same file always maps to the
  same document.
- Uploads local documents that have no remote key yet.
- Reading positions stay local to each machine.

## Where your data lives

- macOS: `~/Library/Application Support/genesis/` (database and PDFs),
  `~/Library/Caches/genesis/covers/` (cover thumbnails)
- Linux: `$XDG_DATA_HOME/genesis/` (usually `~/.local/share/genesis/`) and
  `$XDG_CACHE_HOME/genesis/covers/`

The SQLite database (`genesis.sqlite3`) contains:

| Table           | Purpose                                             |
| --------------- | --------------------------------------------------- |
| `documents`     | PDFs in the library, content hash as id             |
| `reading_state` | last page and zoom per document                     |
| `bookmarks`     | bookmarked pages per document                      |
| `settings`      | bucket connection settings                         |
| `sync_state`    | ETag/size bookkeeping for objects already synced     |

## Architecture

```
src/
  main.rs        entry point: fonts, menus, key bindings, window
  app.rs         root entity: state, actions, event pumps
  views/         library, reader and settings screens
  components/    button and single-line text input
  pdf.rs         hayro rasterizer on a dedicated thread + bitmap cache
  db.rs          SQLite access
  sync.rs        Hugging Face bucket (S3) listing, download and upload
  import.rs      content-addressed import into the library
  config.rs      bucket settings and environment overrides
  paths.rs       platform data/cache directories
```

PDF rendering runs on its own thread because `hayro::Pdf` is not `Send` and
rasterization is CPU-bound; finished pages travel back to the UI as GPUI
`RenderImage`s. The last few rendered pages are kept in memory so page-flipping
and zooming stay responsive.

## Releases

Pushing a version tag builds and publishes a GitHub release:

```sh
git tag v0.1.0
git push origin v0.1.0
```

Artifacts:

- **macOS** – `Genesis.app` as a universal binary (Apple Silicon + Intel), zipped.
- **Linux** – `.tar.gz` for x86_64 and arm64, containing the binary, the
  desktop entry, the icon, and an `install.sh` helper (installs into
  `~/.local` by default).

Every archive is listed in `SHA256SUMS`. The CI workflow runs formatting,
clippy, and the test suite on macOS and on Linux (x86_64 and arm64) for every
push and pull request; the arm64 Linux job uses the `ubuntu-24.04-arm` runner.

## License

Application code is [MIT licensed](LICENSE). Bundled fonts are under the SIL Open Font
License: Instrument Serif for display and IBM Plex Mono for the interface (see
`assets/fonts/LICENSE-*`).
