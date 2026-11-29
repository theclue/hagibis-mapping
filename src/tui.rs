//! Minimal terminal UI support — ANSI escape constants shared with the CLI.
//!
//! The interactive full-screen renderer was removed; only the escape
//! sequences used by `src/cli.rs` remain here.

pub const HIDE: &str = "\x1b[?25l";
pub const SHOW: &str = "\x1b[?25h";
pub const GREEN: &str = "\x1b[1;32m";
pub const RESET: &str = "\x1b[0m";
