# CR-D-16 — Staging file lifecycle and orphan-reaping policy

Status: **implemented** — `import::reap_orphaned_staging_files` is wired into
`Library::open` and `sync::sync`; regression tests live in
`crates/genesis-core/src/library.rs`.
Implements: `t_38ce46f9`; regression tests: `t_793f1e3e`.

## 1. Inventory: every staging/temp path in the library code

### 1.1 Library staging files — the CR-D-16 population

**Pattern:** `.import.<pid>.<seq>.pdf.part`
**Directory:** the `library_dir` root itself, **not** a subdirectory. It is the same
directory that holds committed `<sha256>.pdf` files
(`AppPaths::discover`, `crates/genesis-core/src/paths.rs:29-49`; macOS
`~/Library/Application Support/Genesis/library`, Linux
`$XDG_DATA_HOME/genesis/library`).

Created only by `staging_pdf_path` (`crates/genesis-core/src/import.rs:51-57`):

```rust
library_dir.join(format!(
    ".import.{}.{}.pdf.part",
    std::process::id(),
    NEXT_STAGING.fetch_add(1, Ordering::Relaxed)
))
```

- `<pid>` is the creating process's decimal `u32` (`std::process::id()`).
- `<seq>` is a process-local `AtomicU64` starting at 0 (`import.rs:366`), decimal,
  no padding. It resets on every process start.
- **There is no separate `.download.*` pattern.** Sync's `download_object` calls
  the same `staging_pdf_path(library_dir)` (`library.rs`/`sync.rs:562`), so a
  "download staging file" is also `.import.<pid>.<seq>.pdf.part` in `library_dir`.

All producers/consumers of this pattern:

| Path | Allocates | Writes | Publishes / deletes |
|---|---|---|---|
| `import_pdf_file` (`import.rs:22-48`) | `staging_pdf_path` (:36) | `copy_file_with_hash` (:37, :306-331): `File::create` + 64 KiB chunked write + `flush` (no fsync here) | `commit_staging(&staged, &library_dir/{id}.pdf, ...)` (:46). On copy error: best-effort `remove_file(&staged)` (:40) |
| `import_pdf_bytes` (`import.rs:64-82`, `#[cfg(test)]` only) | `staging_pdf_path` (:75) | `std::fs::write` (:76) | `commit_staging` (:80); remove on write error (:77) |
| `download_object`, non-mounted bucket (`library/sync.rs:523-604`) | `staging_pdf_path` (:562) | `bucket.download_to_file` (:563) → `S3Store::download_to_file` (`object_store.rs:268-290`) → `stream_to_file` (`object_store.rs:637-672`, `tokio::fs::File::create`; rejects short/oversized streams and removes destination on error at `object_store.rs:286`) | `spawn_blocking(import_staged_pdf_file_from_bucket)` (:570-579) → `sha256_file` + `commit_staging` (`import.rs:87-117`). Staged file removed best-effort on download error (:564), import error (:584), join error (:588), hash error (`import.rs:98`), or `commit_staging` error (`import.rs:239`) |
| `download_object`, mounted bucket (`sync.rs:538-560`) | no staging file | reads mounted path in place (`import_pdf_reference_from_bucket`) | n/a |

`commit_staging` (`import.rs:210-242`) is the only publisher:

1. `sync_file(staged)` — fsync (`F_FULLFSYNC` on macOS).
2. If the content-addressed target already holds the expected bytes
   (`file_matches_content`), it removes the staged copy (`import.rs:223`) and
   returns `Ok(false)`.
3. Otherwise `replace_staging_file` (`import.rs:293-302`) = `std::fs::rename(staged, target)`
   (on Windows removes an existing target first), then fsyncs the parent dir.
4. On **any** error it does `let _ = std::fs::remove_file(staged)` (`import.rs:239`)
   and returns the error.

Orphan windows (why the `.part` files leak):

- Process death (crash, force-quit, power loss) at any point after `File::create`
  until the rename in step 3 — the staged path is never visited again.
- Any failed `let _ = remove_file` on an error path (permission, sharing
  violation, etc.) is silently ignored and leaves the file behind too.
- A crash **after** the rename leaves a committed `<sha256>.pdf` without a DB
  row, not a `.part`; it is reusable by the next import/sync of the same bytes
  (`commit_staging` sees the matching target) and **must never be swept**.

`Library::open`, `Library::entries` and sync only consult the DB and the
content-addressed `<id>.pdf` names; nothing ever reads the directory, so an
`.import.*.pdf.part` file is invisible forever. (`LocalStore::walk`,
`object_store.rs:429-433`, separately ignores dotfiles, but that is the mounted
bucket, see §1.2.)

### 1.2 Mounted-bucket staging files — different directory, out of scope for this sweep

`LocalStore` (`crates/genesis-core/src/library/object_store.rs`) uses its own
helper, `staging_path` (`:714-726`):

```text
.<object-basename>.<pid>.<seq>.tmp      // e.g. mount/pdfs/.book.pdf.12345.0.tmp
```

- Lives **beside the destination object inside the mounted bucket** (possibly in
  nested key directories), not in `library_dir`.
- Used by `LocalStore::put` (`:504-510`, `#[cfg(test)]`) and
  `LocalStore::copy_into` (`:520-531`) ← `LocalStore::put_file` (`:512-515`,
  sync uploads) and `LocalStore::copy` (`:579-587`, sync renames).
- `LocalStore::commit` (`:543-552`) renames it onto the real key; on error it
  best-effort removes it; process death before rename leaves it behind, hidden
  from `LocalStore::list`.
- `LocalStore::download_to_file` (`:488-500`) writes the caller-supplied
  `destination` directly via `copy_file` (removing it only on a size mismatch);
  `download_object` does not reach it because mounted objects are registered in
  place (`sync.rs:538-560`). It is currently exercised only by tests.
- **Decision: not reaped by this sweep.** A mount is a user/bucket-owned tree
  (often hf-mount/NFS, potentially shared across hosts) and may not be walkable
  cheaply; a recursive sweep on every `Library::open` would be expensive and
  cross-host `kill(pid, 0)` checks are meaningless. Recommendation: handle this
  as a separate per-directory cleanup in `LocalStore` (only in directories it
  writes) with the same pid/age rules, or leave to `hf-mount`. Do not walk mounts
  from the library reaper.

### 1.3 Other temp files explicitly out of scope

- Updater staging (`crates/genesis-ui/src/update/install.rs`: `.genesis-update-*.app`,
  `.genesis-update-*`, `.genesis-update-probe-*`, install lock) lives beside the
  installed binary and has its own lock/cleanup; unrelated to the library.
- `tempfile::tempfile()` in the updater (`install.rs:146`) is an anonymous OS
  temp file.
- `tempfile` is a dev-dependency in `genesis-core`; its only production use in
  the workspace is the anonymous `tempfile::tempfile()` in the updater
  (`genesis-ui`). There is no other production temp-file helper in
  `genesis-core`.

## 2. Reaping policy (normative)

### 2.1 Eligible filenames

Only entries **directly in `library_dir`** (one non-recursive `read_dir`) that:

1. Are **regular files**: `entry.file_type()` returns `is_file()` (do not follow
   symlinks; skip directories, sockets, symlinks with matching names).
2. Have a UTF-8 filename that matches the exact shape
   `.import.<pid>.<seq>.pdf.part`:
   - `name.strip_prefix(".import.")` and `name.strip_suffix(".pdf.part")` both succeed;
   - the middle splits on `.` into exactly two parts `<pid>`, `<seq>`;
   - both parts are non-empty and all ASCII digits (`0-9`, no sign, whitespace, or
     extra dots);
   - `<pid>` parses as `u32` and satisfies `1 <= pid <= i32::MAX` (reject 0 and
     anything above `i32::MAX` before it can reach `kill(2)` — see §2.4);
   - `<seq>` parses as `u64` (value is not otherwise used).
3. Anything else is **never touched**: committed `<64-hex>.pdf`, `.DS_Store`,
   `*.pdf`, `.import.*` with malformed middle (`.import.foo.1.pdf.part`,
   `.import.0.0.pdf.part`, `.import.1.1.pdf.part.bak`), unrelated dotfiles,
   subdirectories. An unparseable name is **not** eligible even if very old; the
   age threshold is never an authorization to delete a name we cannot parse.
   Log at `debug` when skipping a malformed `.import.*` name; do not warn-spam.

### 2.2 Constants

| Constant | Value | Role |
|---|---|---|
| `STAGING_MIN_AGE` | **1 hour** (`Duration::from_secs(3_600)`) | Absolute grace period: no candidate is deleted while younger than this, whatever its pid says |
| `STAGING_MAX_AGE` | **24 hours** (`Duration::from_secs(86_400)`) | Ceiling / PID-reuse backstop: a candidate at least this old is reaped even if its embedded pid is currently alive (except our own pid) |

Age is `SystemTime::now() - mtime` taken from `entry.metadata()` (not following
symlinks). If the mtime is unreadable, or is in the future (clock skew), treat
age as zero and keep the file.

### 2.3 Decision rule

For each eligible regular file `F`:

1. If `pid == std::process::id()` → **keep** (always, regardless of age). This
   protects every staging file of the current process (in-flight imports,
   downloads, and tests) and also a PID-reuse collision where the recycled pid
   is our own.
2. Compute `age` from mtime; if missing/future → keep.
3. If `age < STAGING_MIN_AGE` → **keep**.
4. If `age >= STAGING_MAX_AGE` → **delete**.
5. Otherwise (`STAGING_MIN_AGE <= age < STAGING_MAX_AGE`): **delete iff the
   embedded pid is not alive**.

Equivalently: delete iff

```text
pid != current_pid
AND age >= 1 hour
AND (age >= 24 hours OR pid_is_dead(pid))
```

### 2.4 `pid_is_alive` (conservative, same host only)

- **Unix** (`libc` is already a `genesis-core` dependency):
  `libc::kill(pid as libc::pid_t, 0)`:
  - returns `0` → **alive** (also true for zombies);
  - returns `-1` with `last_os_error() == ESRCH` → **dead**;
  - returns `-1` with `EPERM` → **alive** (process exists, owned by another user);
  - any other error → **alive** (conservative default).
  - Safety guard before the call: the parser already rejects `pid == 0`
    (`kill(0, 0)` probes the caller's process group and returns success!) and
    `pid > i32::MAX` (casting to `pid_t` would go negative and `kill(negative, 0)`
    probes a process group). Never let a malformed pid reach `kill(2)`.
- **Non-Unix** (the crate has no Windows process-liveness dependency): treat the
  pid as **alive**; only the `STAGING_MAX_AGE` ceiling can reap. This degrades
  safely to the age backstop.
- `kill(pid, 0)` is a point-in-time check; see §5 for the residual TOCTOU.

### 2.5 PID reuse and unparseable names

- **PID reused by an unrelated live process**: the file is skipped while that
  process lives (steps 1/5), then reaped once by the 24 h ceiling (step 4) or
  when that pid dies. Bounded, conservative, never depends on the recycled
  process being Genesis.
- **PID reused by a new Genesis process**: its own live staging files carry the
  same pid, so they are protected by the current-pid rule in that process. A
  stale file from an earlier process with the same pid and a *different* `<seq>`
  is still reaped after `STAGING_MIN_AGE` if the pid is dead again, or after
  `STAGING_MAX_AGE` if the new process is alive. A stale file that happens to
  have the exact same `<pid>.<seq>` is harmless: `File::create` truncates it
  when the new process allocates that name, and the new process's own sweep
  skips it.
- **Unparseable names** (malformed pid/seq, wrong extension, `pid == 0`,
  non-UTF-8, non-regular): **left untouched forever**; no age-based deletion.
  They may be user files or a future naming scheme. This is deliberate: only
  the exact pattern is provably app-owned staging.
- **Own-pid stale file**: a failed in-process cleanup leaves a same-pid file
  that we skip during this run; it is reaped by the next process's sweep after
  the grace period.

### 2.6 Justification of the age values

- **1 h minimum** is far wider than any plausible race between checking pid
  liveness and unlinking (process exit, PID recycling, filesystem timestamp
  granularity/clock slew), yet costs at most a delayed sweep for a dead
  process's file. Nothing urgent depends on instant reclamation.
- **24 h maximum** is orders of magnitude longer than any legitimate single-file
  import/download (even 10 GB at 1 MB/s is < 3 h; uploads/downloads are a single
  streaming copy), so a live import older than 24 h is not a real case. A false
  positive is also safe: if a writer's staging path is unlinked mid-transfer,
  the writer keeps writing to the unlinked inode, then `sync_file`/rename into
  the content-addressed target fails with `ENOENT`; `commit_staging` returns an
  error, the transfer is reported failed, the target is never partially written,
  and the next sync/import retries. The only cost is lost progress on that one
  transfer, never a corrupt or half-published library PDF.

### 2.7 Reference implementation shape

Place next to `staging_pdf_path` in `crates/genesis-core/src/import.rs` (so the
name grammar lives in one module), `pub(crate) fn reap_orphaned_staging_files(library_dir: &Path)`:

```rust
const STAGING_MIN_AGE: Duration = Duration::from_secs(60 * 60);      // 1 h
const STAGING_MAX_AGE: Duration = Duration::from_secs(24 * 60 * 60); // 24 h

pub(crate) fn reap_orphaned_staging_files(library_dir: &Path) {
    let Ok(entries) = std::fs::read_dir(library_dir) else {
        return; // best-effort: missing/unreadable dir never blocks open/sync
    };
    let now = SystemTime::now();
    let own_pid = std::process::id();
    for entry in entries.flatten() {
        let Ok(file_type) = entry.file_type() else { continue };
        if !file_type.is_file() { continue; } // no symlinks, dirs, etc.
        let Some(name) = entry.file_name().to_str().map(str::to_owned) else { continue };
        let Some(pid) = parse_staging_pdf_name(&name) else { continue };
        if pid == own_pid { continue; }
        let Ok(modified) = entry.metadata().and_then(|m| m.modified()) else { continue };
        let age = now.duration_since(modified).unwrap_or(Duration::ZERO);
        if age < STAGING_MIN_AGE { continue; }
        if age < STAGING_MAX_AGE && pid_is_alive(pid) { continue; }
        match std::fs::remove_file(entry.path()) {
            Ok(()) => tracing::debug!(path = %entry.path().display(), "reaped orphaned staging file"),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => tracing::warn!(
                path = %entry.path().display(), %error,
                "could not remove orphaned staging file"
            ),
        }
    }
}
```

`parse_staging_pdf_name(name: &str) -> Option<u32>` implements §2.1 (returns the
pid; rejects `pid == 0 || pid > i32::MAX as u32`), and `pid_is_alive` implements
§2.4 (`#[cfg(unix)]` `libc::kill`, `#[cfg(not(unix))]` → `true`).

## 3. Exact invocation sites

1. **`Library::open`** — `crates/genesis-core/src/library.rs:322-336`.
   Call once after the `Core` is built and `assign_bucket_scopes` runs, just
   before `start_worker(core.clone())` (line 334):
   ```rust
   core.assign_bucket_scopes(&config);
   crate::import::reap_orphaned_staging_files(&core.paths.library_dir);
   let (commands, events) = start_worker(core.clone());
   ```
   In the real app the single-instance lock (`main.rs:75-85`) is already held at
   this point. Keep the call synchronous so callers/tests observe cleanup when
   `open` returns; it is one non-recursive directory listing, no locks, no I/O
   beyond `entry.metadata()` for matching names.
2. **`sync::sync` start** — `crates/genesis-core/src/library/sync.rs:49`.
   Call immediately after the existing `create_dir_all(&core.paths.library_dir)`
   (lines 62-63), before the retry loops and before any `download_object` task is
   spawned (line 213):
   ```rust
   std::fs::create_dir_all(&core.paths.library_dir) ...?;
   crate::import::reap_orphaned_staging_files(&core.paths.library_dir);
   ```
   This covers the long-running-app case, `Command::Sync`
   (`library.rs:647-658`) and test `Library::sync_now()`.

Do **not** invoke it from `Library::import_file` (per-import syscall cost is
unnecessary; open + sync cover it), and not from `Library::configure`.
The test-only `open_with_s3_bucket` / `open_with_mounted_bucket` constructors
(`library.rs:571-599`) need no call unless a test uses them to assert the sweep
(use the real `Library::open` for that).

## 4. Best-effort / non-blocking requirements

- Signature returns `()` — never a `Result`; never `unwrap`/`expect`/panic.
  A failed `read_dir`, unreadable entry, bad metadata, or failed `remove_file`
  is logged (warn for removal failure, debug otherwise) and the loop continues.
- `NotFound` from `remove_file` is success (another sweeper or a commit won the
  race).
- Single non-recursive `read_dir` of `library_dir`; no content reads, no
  hashing, no fsync, no DB access, no sleeps/retries, no locks. Cost is bounded
  by the number of directory entries (the library root normally holds committed
  PDFs plus a handful of staging entries).
- It must never prevent `Library::open` from returning and must not touch
  committed `<sha256>.pdf` entries or any non-matching file.

## 5. Locking and concurrency

- **Normal app path:** `main.rs:75-85` acquires `InstanceLock` (an advisory
  `flock` on `<data_dir>/instance.lock`, `crates/genesis-core/src/lock.rs:38-67`)
  before `Library::open`. However `acquire_instance_lock` logs and continues
  without the lock if it errors (`main.rs:145-148`), and tests/library handles
  can create multiple `Library` instances. **The sweep must therefore be safe
  with two live processes opening/syncing the same library, and takes no lock
  of its own** (no sweep lock, no `InstanceLock`, no DB transaction — locking
  could block open).
- **Sweeper vs. sweeper:** both may pick the same orphan; one `remove_file`
  succeeds, the other gets `NotFound`, which is ignored. No coordination needed.
- **Sweeper vs. live importer in another process:** that importer's staging file
  embeds its live pid; the current-pid rule and `pid_is_alive` keep it (and the
  file is being written, so its mtime is fresh anyway). Only after 24 h is a
  live-pid file reaped, on the assumption of pid reuse.
- **Residual TOCTOU:** `kill(pid, 0)` and `remove_file(path)` are not atomic. A
  pid can be recycled and a new process can create the same `.import.<pid>.0.pdf.part`
  between our liveness check and our unlink. The 1 h grace gate narrows this to
  dead files that are already old, but cannot eliminate it without file locks
  (not portable/cheap). Impact is bounded and benign: if a live writer's staging
  file is unlinked, its fsync/rename fails with `ENOENT`, `commit_staging`
  returns an error, that one transfer fails and is retried; no partial or
  corrupt file is ever published under `<sha256>.pdf` (rename is the only
  publisher of a target). Document this in a code comment.
- **Same-content concurrent imports:** distinct pids make distinct staging names;
  `commit_staging` already handles two writers converging on the same
  content-addressed target (`file_matches_content` → remove staged; else atomic
  rename). Unchanged by reaping.
- **Shared filesystem caveat:** `pid_is_alive` is only meaningful inside one
  host's pid namespace. `library_dir` is local app data (`paths.rs:41` sets the
  data dir to 0700), so that assumption holds. Do not apply this sweep to a
  network-shared/container-shared library directory; there, disable the pid rule
  and use the age ceiling only. This is also why mounted-bucket `.tmp` files
  (§1.2) are not swept by this policy.

## 6. Deterministic test fixtures (for `t_793f1e3e`)

- **Dead-pid orphan:** spawn a short child (e.g. `sh -c true` / `Command::new("true")`),
  `wait()` for it, take its `id()`, create `.import.<that-pid>.0.pdf.part` in
  `library_dir`, set its mtime at least 1 h in the past via
  `std::fs::File::options().write(true).open(&path)?.set_modified(now - 2h)`
  (same API already used at `library.rs:2115-2120`), then `Library::open(...)`
  / `sync_now()` and assert the file is gone.
- **Alive-pid negative:** create `.import.<current test process id>.0.pdf.part`
  (own-pid rule) or a spawned `sleep` child's pid with a fresh mtime; assert it
  survives both `Library::open` and sync.
- **Ceiling:** a spawned live child's pid + mtime 25 h old → reaped on sweep
  (pid-reuse backstop), while an own-pid file with the same old mtime survives.
- **Unparseable/foreign:** `.import.foo.1.pdf.part`, `.import.0.0.pdf.part`,
  `.import.99999999999.0.pdf.part`, `.import.1.1.pdf.part.bak`, `.DS_Store`,
  and a committed `<hash>.pdf` all untouched, even with old mtimes.
- **Unremovable file / open never throws:** make the staging name a directory
  (skipped as non-regular) or chmod the directory read-only (skip all; open
  still returns `Ok`). Note tests running as root ignore chmod.
- **Happy path:** import a PDF with the sweep active; it still commits to
  `<id>.pdf` and leaves no `.import.*` file.
