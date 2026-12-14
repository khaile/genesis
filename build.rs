//! Embeds the commit this binary was built from, for the About dialog.
//!
//! `GENESIS_COMMIT` can be set by packaging to describe a release exactly;
//! otherwise the commit comes from the checkout, when there is one.

use std::{env, path::Path, process::Command};

fn main() {
    println!("cargo:rerun-if-env-changed=GENESIS_COMMIT");
    println!("cargo:rerun-if-changed=.git/HEAD");
    println!("cargo:rerun-if-changed=.git/refs");
    println!("cargo:rerun-if-changed=.git/packed-refs");

    let commit = env::var("GENESIS_COMMIT")
        .ok()
        .map(|commit| commit.trim().to_string())
        .filter(|commit| !commit.is_empty())
        .or_else(git_commit)
        .unwrap_or_else(|| "unknown".to_string());
    println!("cargo:rustc-env=GENESIS_COMMIT={commit}");
}

/// The short hash of the checked-out commit, if this is a git checkout.
fn git_commit() -> Option<String> {
    if !Path::new(".git").exists() {
        return None;
    }
    let output = Command::new("git")
        .args(["rev-parse", "--short=12", "HEAD"])
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    let commit = String::from_utf8(output.stdout).ok()?.trim().to_string();
    (!commit.is_empty()).then_some(commit)
}
