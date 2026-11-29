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
        .unwrap_or_else(|| std::env::var("CARGO_PKG_VERSION").unwrap_or_else(|_| "0.1.1".into()));
    println!("cargo:rustc-env=APP_VERSION={}", version);

    // ── Windows binary resources ─────────────────────────────────────────
    // asInvoker UAC manifest + VERSIONINFO for the exe.  The gate is a
    // runtime CARGO_CFG_TARGET_OS check, NOT cfg!(windows): build.rs always
    // runs on the host, so only the env var reflects the real target
    // (winresource's own guidance).  Harmless no-op on macOS.
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows") {
        embed_win_resources(&version);
    }

    // Same runtime-target gate as the Windows resources above: build.rs
    // runs on the HOST, so cfg!(target_os) would wrongly compile the
    // Objective-C helper when cross-compiling for Windows from macOS.
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("macos") {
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

/// UAC manifest: `asInvoker` — the agent runs un-elevated and the
/// SE_SHUTDOWN-gated destructive bindings degrade to an explicit error
/// instead of triggering a UAC prompt.
#[cfg(windows)]
const AS_INVOKER_MANIFEST: &str = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<assembly xmlns="urn:schemas-microsoft-com:asm.v1" manifestVersion="1.0">
  <trustInfo xmlns="urn:schemas-microsoft-com:asm.v3">
    <security>
      <requestedPrivileges>
        <requestedExecutionLevel level="asInvoker" uiAccess="false"/>
      </requestedPrivileges>
    </security>
  </trustInfo>
</assembly>"#;

/// Build the VERSIONINFO + manifest resource and link it into the binaries.
/// Failures are surfaced as a cargo warning only: resources are cosmetic or
/// behaviour-reinforcing, they must not hard-break a `cargo build`.
#[cfg(windows)]
fn embed_win_resources(version: &str) {
    // WindowsResource::new() already defaults to language-neutral (0x0000)
    // and pulls FileVersion from CARGO_PKG_VERSION (winresource ≥ 0.1.13).
    let mut res = winresource::WindowsResource::new();
    res.set("ProductName", "Hagibis Hub Mapper");
    res.set("FileDescription", "Hagibis UC-1102AG input-mapping agent");
    res.set("ProductVersion", version);
    res.set_manifest(AS_INVOKER_MANIFEST);
    if let Err(e) = res.compile() {
        println!("cargo:warning=winresource: manifest/VERSIONINFO embedding failed: {e}");
    }
}

/// No-op on non-Windows hosts (the runtime CARGO_CFG_TARGET_OS guard already
/// prevents execution; this stub only keeps the call site compiling).
#[cfg(not(windows))]
fn embed_win_resources(_version: &str) {}
