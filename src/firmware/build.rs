//! Build-time facts the firmware reports:
//!
//! - `WCAN_VCS_COMMIT`: the short git hash of HEAD, as 8 hex digits, for the boot log and later the
//!   app descriptor and GetNodeInfo. `00000000` outside a git checkout.

use std::path::Path;
use std::process::Command;

fn main() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");

    let commit = Command::new("git")
        .args(["rev-parse", "--short=8", "HEAD"])
        .current_dir(&root)
        .output()
        .ok()
        .filter(|o| o.status.success())
        .and_then(|o| String::from_utf8(o.stdout).ok())
        .map(|s| s.trim().to_owned())
        .filter(|s| s.len() == 8 && s.bytes().all(|b| b.is_ascii_hexdigit()))
        .unwrap_or_else(|| "00000000".to_owned());
    println!("cargo:rustc-env=WCAN_VCS_COMMIT={commit}");
    for path in [".git/HEAD", ".git/refs/heads", ".git/packed-refs"] {
        println!("cargo:rerun-if-changed={}", root.join(path).display());
    }
}
