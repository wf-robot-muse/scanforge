//! ScanForge dual-mode entry point (v0.3.0): one file, both jobs.
//!
//! Opened with **no arguments** (double-click, Finder, file manager)
//! this starts the GUI. Run with **arguments** it executes the CLI
//! (`scanforge_cli::run_cli`) and never opens a window — convert and
//! `views` subcommand, all switches, documented exit codes. The
//! dispatch decision itself lives in `scanforge_cli::launch_mode` so
//! it is unit-tested without launching a GUI.
//!
//! On Windows release builds the binary is GUI-subsystem
//! (`windows_subsystem = "windows"`) so double-clicking never flashes
//! a console window. A GUI-subsystem process starts with no console,
//! so CLI mode first attaches to the parent terminal's console —
//! carefully preserving redirected stdout/stderr handles so piping
//! and `>` redirection keep working (see `attach_parent_console`).

#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use std::process::ExitCode;

fn main() -> ExitCode {
    let argv: Vec<String> = std::env::args().skip(1).collect();
    match scanforge_cli::launch_mode(&argv) {
        scanforge_cli::LaunchMode::Gui => {
            scanforge_gui_lib::run();
            ExitCode::from(0)
        }
        scanforge_cli::LaunchMode::Cli => {
            attach_parent_console();
            ExitCode::from(scanforge_cli::run_cli(&argv) as u8)
        }
    }
}

/// Non-Windows: the process already inherits the terminal's
/// stdin/stdout/stderr, so CLI mode needs nothing.
#[cfg(not(windows))]
fn attach_parent_console() {}

/// Windows: attach to the parent process's console so CLI output
/// lands in the terminal the user ran ScanForge from.
///
/// The subtlety is redirection: when the user runs
/// `ScanForge.exe scan.ply -u m > log.txt` or pipes output, cmd/
/// PowerShell pass valid file/pipe handles as stdout/stderr even to
/// a GUI-subsystem child. `AttachConsole` would replace those with
/// the console, sending output to the screen and leaving the file
/// empty. So: read the current handles first, remember which ones
/// are redirected (disk or pipe), attach, then restore the
/// redirected ones. Handles that were absent/invalid (plain terminal
/// run) keep the console handles AttachConsole provides.
///
/// If there is no parent console at all (launched with arguments
/// from a shortcut), allocate a fresh console so output has
/// somewhere to go.
#[cfg(windows)]
fn attach_parent_console() {
    use std::ffi::c_void;

    type Handle = *mut c_void;
    const STD_INPUT_HANDLE: u32 = 0xFFFF_FFF6; // -10
    const STD_OUTPUT_HANDLE: u32 = 0xFFFF_FFF5; // -11
    const STD_ERROR_HANDLE: u32 = 0xFFFF_FFF4; // -12
    const ATTACH_PARENT_PROCESS: u32 = 0xFFFF_FFFF; // -1
    const FILE_TYPE_DISK: u32 = 0x0001;
    const FILE_TYPE_PIPE: u32 = 0x0003;
    const INVALID_HANDLE: usize = usize::MAX;

    extern "system" {
        fn GetStdHandle(which: u32) -> Handle;
        fn SetStdHandle(which: u32, handle: Handle) -> i32;
        fn AttachConsole(process_id: u32) -> i32;
        fn AllocConsole() -> i32;
        fn GetFileType(handle: Handle) -> u32;
        fn SetConsoleOutputCP(code_page: u32) -> i32;
    }

    // A handle counts as redirected when it is valid and points at a
    // file or pipe rather than a console character device.
    unsafe fn redirected(handle: Handle) -> bool {
        !handle.is_null()
            && handle as usize != INVALID_HANDLE
            && matches!(GetFileType(handle), FILE_TYPE_DISK | FILE_TYPE_PIPE)
    }

    unsafe {
        let stdout = GetStdHandle(STD_OUTPUT_HANDLE);
        let stderr = GetStdHandle(STD_ERROR_HANDLE);
        let stdin = GetStdHandle(STD_INPUT_HANDLE);
        let stdout_redirected = redirected(stdout);
        let stderr_redirected = redirected(stderr);
        let stdin_redirected = redirected(stdin);

        if AttachConsole(ATTACH_PARENT_PROCESS) == 0 {
            // No parent console (shortcut / scheduled task): make one
            // so CLI output and errors are visible somewhere.
            AllocConsole();
        }
        // Restore any redirected handles AttachConsole replaced.
        if stdout_redirected {
            SetStdHandle(STD_OUTPUT_HANDLE, stdout);
        }
        if stderr_redirected {
            SetStdHandle(STD_ERROR_HANDLE, stderr);
        }
        if stdin_redirected {
            SetStdHandle(STD_INPUT_HANDLE, stdin);
        }
        // UTF-8 console output so paths/messages with non-ASCII
        // characters print correctly in the attached terminal.
        SetConsoleOutputCP(65001);
    }
}
