fn main() {
    // ── Version ─────────────────────────────────────────────────────────
    // Expose the app version to the crate as APP_VERSION.
    // Precedence: VERSION env → git describe/tag → CARGO_PKG_VERSION.
    // The GUI Info.plist / DMG filename get their version from ./configure
    // (Makefile @APP_VERSION@); this env var is the Rust-side source of
    // truth for anything that needs the version at runtime.
    let version = std::env::var("VERSION")
        .ok()
        .filter(|v| !v.is_empty())
        .or_else(git_version)
        .unwrap_or_else(|| {
            std::env::var("CARGO_PKG_VERSION").unwrap_or_else(|_| "0.1.1".into())
        });
    println!("cargo:rustc-env=APP_VERSION={}", version);

    #[cfg(target_os = "macos")]
    {
        println!("cargo:rustc-link-lib=framework=IOKit");
        println!("cargo:rustc-link-lib=framework=CoreGraphics");
        println!("cargo:rustc-link-lib=framework=Foundation");
        println!("cargo:rustc-link-lib=framework=AppKit");

        cc::Build::new()
            .file("src/backend/macos/nsevent_helper.m")
            .compile("nsevent_helper");
    }

    // Windows link libraries (setupapi, hid) are declared via #[link(...)]
    // attributes on the extern blocks in src/backend/windows/ffi.rs;
    // kernel32/user32 are linked by default by the Rust toolchain.
}

/// Best-effort version from the nearest git tag (stripped of a leading 'v').
fn git_version() -> Option<String> {
    let out = std::process::Command::new("git")
        .args(["describe", "--tags", "--exact-match"])
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    let tag = String::from_utf8_lossy(&out.stdout).trim().to_string();
    if tag.is_empty() {
        None
    } else {
        Some(tag.trim_start_matches('v').to_string())
    }
}
