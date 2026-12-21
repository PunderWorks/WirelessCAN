//! Build-time facts the firmware reports:
//!
//! - `WCAN_VCS_COMMIT`: the short git hash of HEAD, as 8 hex digits, for the boot log, the app
//!   descriptor and GetNodeInfo. `00000000` outside a git checkout.
//! - `WCAN_ROLLBACK`: `true` if the committed bootloader (`bootloader/sdkconfig`) was built with
//!   `CONFIG_BOOTLOADER_APP_ROLLBACK_ENABLE`. Without it, the board refuses updates over CAN (a bad
//!   image could never roll back). A runtime check can't tell: an image flashed over USB has no OTA
//!   state either way.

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

    let sdkconfig = root.join("bootloader/sdkconfig");
    let rollback = std::fs::read_to_string(&sdkconfig)
        .map(|s| {
            s.lines()
                .any(|l| l.trim() == "CONFIG_BOOTLOADER_APP_ROLLBACK_ENABLE=y")
        })
        .unwrap_or(false);
    println!("cargo:rustc-env=WCAN_ROLLBACK={rollback}");
    println!("cargo:rerun-if-changed={}", sdkconfig.display());
}
