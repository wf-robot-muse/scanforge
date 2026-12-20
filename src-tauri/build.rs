//! Tauri build hook: generates platform resources (icons, manifests)
//! from `tauri.conf.json` at compile time.

fn main() {
    tauri_build::build()
}
