//! Embeds the commit this binary was built from, for the About dialog.
//!
//! `GENESIS_COMMIT` can be set by packaging to describe a release exactly;
//! otherwise the commit comes from the checkout, when there is one.

use std::{
    env,
    path::{Path, PathBuf},
    process::Command,
};

fn main() {
    println!("cargo:rerun-if-env-changed=GENESIS_COMMIT");
    let root = workspace_root();
    if let Some(root) = &root {
        for path in [".git/HEAD", ".git/refs", ".git/packed-refs"] {
            println!("cargo:rerun-if-changed={}", root.join(path).display());
        }
    }

    let commit = env::var("GENESIS_COMMIT")
        .ok()
        .map(|commit| commit.trim().to_string())
        .filter(|commit| !commit.is_empty())
        .or_else(|| root.and_then(|root| git_commit(&root)))
        .unwrap_or_else(|| "unknown".to_string());
    println!("cargo:rustc-env=GENESIS_COMMIT={commit}");
}

/// The workspace root: the nearest ancestor of this package with a `.git`.
fn workspace_root() -> Option<PathBuf> {
    let manifest = PathBuf::from(env::var("CARGO_MANIFEST_DIR").ok()?);
    manifest
        .ancestors()
        .find(|dir| dir.join(".git").exists())
        .map(Path::to_path_buf)
}

/// The short hash of the checked-out commit, if this is a git checkout.
fn git_commit(root: &Path) -> Option<String> {
    let output = Command::new("git")
        .arg("-C")
        .arg(root)
        .args(["rev-parse", "--short=12", "HEAD"])
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    let commit = String::from_utf8(output.stdout).ok()?.trim().to_string();
    (!commit.is_empty()).then_some(commit)
}
