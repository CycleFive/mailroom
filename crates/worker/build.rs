//! Puts the commit being built into `MAILROOM_COMMIT`, for `mailbox_info`.

use std::process::Command;

/// The trimmed output of a git command run at the repository's root; `None` when it fails.
fn git(args: &[&str]) -> Option<String> {
    let root = concat!(env!("CARGO_MANIFEST_DIR"), "/../..");
    let out = Command::new("git").arg("-C").arg(root).args(args).output().ok()?;
    out.status
        .success()
        .then(|| String::from_utf8_lossy(&out.stdout).trim().to_string())
}

fn main() {
    // Changes to the files the build reads that no commit holds. A build with any is not the
    // build of that commit.
    let changed = git(&[
        "status",
        "--porcelain",
        "--untracked-files=no",
        "--",
        "crates",
        "Cargo.toml",
        "Cargo.lock",
    ]);
    let commit = match (git(&["rev-parse", "HEAD"]), changed) {
        (Some(head), Some(changed)) if changed.is_empty() => head,
        (Some(head), _) => format!("{head}-dirty"),
        (None, _) => "unknown".to_string(),
    };
    println!("cargo:rustc-env=MAILROOM_COMMIT={commit}");
    // Neither HEAD nor the tree's state is a file cargo could watch, and a stale answer would be
    // worse than none: a path that never exists makes this run on every build.
    println!("cargo:rerun-if-changed=always");
}
