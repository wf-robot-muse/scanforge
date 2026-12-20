//! PlyForge converter engine.
//!
//! Converts PLY files — triangle/quad meshes and point clouds, ASCII or
//! binary — into AutoCAD-compatible DXF, streaming with bounded memory,
//! with declared units (label-only or scaling), optional reduction, and
//! checkpoint/resume for interrupted conversions.
//!
//! This crate is the single engine behind every PlyForge front-end:
//!
//! * `plyforge-cli` — the `plyforge` command-line binary,
//! * `src-tauri` — the desktop GUI (macOS/Windows/Linux),
//! * `plyforge-wasm` — the web version (files convert locally in the
//!   browser; nothing is uploaded).
//!
//! Architecture (multi-format from the start, DXF only in v1): importers
//! ([`ply`]) and exporters ([`dxf`]) plug into the streaming pipeline in
//! [`convert`]. A future format adds a module and a `--format` value; the
//! pipeline, units, reduction, progress, and error contracts stay put.
//!
//! The crate has zero external dependencies so it builds identically for
//! desktop and WebAssembly, and treats all input as untrusted: counts,
//! lengths, and indices are range-checked before they size anything.

pub mod convert;
pub mod dxf;
pub mod error;
pub mod help;
pub mod ply;
pub mod units;

pub use convert::{
    convert_bytes, convert_file, inspect_bytes, inspect_file, thousands, ConvertOptions,
    HeaderInfo, Mode, NullSink, Progress, ProgressSink, Reduce, Stage, Summary,
};
pub use error::{ErrorKind, PlyError, Result};
pub use help::HELP_TEXT;
pub use units::{Unit, Units};

/// PlyForge version, shared by every front-end.
pub const VERSION: &str = env!("CARGO_PKG_VERSION");
