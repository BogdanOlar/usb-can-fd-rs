//! Passes the git commit the firmware is built from to the code (`GIT_DESCRIBE`, see `src/version.rs`).

use std::process::Command;

fn main() {
    // `-dirty` when tracked files differ from the commit; "unknown" without git (e.g. a source archive).
    let describe = Command::new("git")
        .args(["describe", "--always", "--dirty", "--abbrev=7"])
        .output()
        .ok()
        .filter(|o| o.status.success())
        .and_then(|o| String::from_utf8(o.stdout).ok())
        .map(|s| s.trim().to_owned())
        .unwrap_or_else(|| "unknown".to_owned());
    println!("cargo:rustc-env=GIT_DESCRIBE={describe}");
    // A new commit, staging, or a change to the sources.
    for path in [".git/HEAD", ".git/index", ".git/refs", "src", "Cargo.toml", "build.rs"] {
        println!("cargo:rerun-if-changed={path}");
    }
}
