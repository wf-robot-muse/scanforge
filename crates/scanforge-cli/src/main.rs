//! Standalone `scanforge` binary: always runs the CLI.
//!
//! The published ScanForge file is dual-mode (no arguments = GUI,
//! arguments = CLI, dispatched in `src-tauri`); this thin binary
//! exists so tests and CI smoke checks can exercise the exact same
//! CLI code without a GUI. It is not published in releases.

use std::process::ExitCode;

fn main() -> ExitCode {
    let argv: Vec<String> = std::env::args().skip(1).collect();
    ExitCode::from(scanforge_cli::run_cli(&argv) as u8)
}
