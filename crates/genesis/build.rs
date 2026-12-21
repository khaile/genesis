//! Embeds the commit this binary was built from, for the About dialog.
//!
//! `GENESIS_COMMIT` can be set by packaging to describe a release exactly;
//! otherwise the commit comes from the checkout, when there is one.

use std::{env, path::PathBuf, process::Command};

fn main() {
    println!("cargo:rerun-if-env-changed=GENESIS_COMMIT");
    if let Some(root) = repo_root() {
        println!(
            "cargo:rerun-if-changed={}",
            root.join(".git/HEAD").display()
        );
        println!(
            "cargo:rerun-if-changed={}",
            root.join(".git/refs").display()
        );
        println!(
            "cargo:rerun-if-changed={}",
            root.join(".git/packed-refs").display()
        );
    }

    let commit = env::var("GENESIS_COMMIT")
        .ok()
        .map(|commit| commit.trim().to_string())
        .filter(|commit| !commit.is_empty())
        .or_else(git_commit)
        .unwrap_or_else(|| "unknown".to_string());
    println!("cargo:rustc-env=GENESIS_COMMIT={commit}");
}

/// Workspace root, which holds `.git`. The package lives under `crates/`.
fn repo_root() -> Option<PathBuf> {
    let mut dir = PathBuf::from(env::var("CARGO_MANIFEST_DIR").ok()?);
    loop {
        if dir.join(".git").exists() {
            return Some(dir);
        }
        if !dir.pop() {
            return None;
        }
    }
}

/// The short hash of the checked-out commit, if this is a git checkout.
fn git_commit() -> Option<String> {
    let root = repo_root()?;
    let output = Command::new("git")
        .args(["-C"])
        .arg(&root)
        .args(["rev-parse", "--short=12", "HEAD"])
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    let commit = String::from_utf8(output.stdout).ok()?.trim().to_string();
    (!commit.is_empty()).then_some(commit)
}
