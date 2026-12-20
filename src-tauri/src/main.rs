//! PlyForge desktop entry point. All logic lives in the library crate
//! (`plyforge_gui_lib`) so it stays testable; this binary only launches
//! the Tauri application. On Windows release builds the console window
//! is suppressed — PlyForge GUI is a windowed app (the CLI is the
//! separate `plyforge` binary).

#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

fn main() {
    plyforge_gui_lib::run()
}
