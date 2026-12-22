//! ScanForge converter engine.
//!
//! Converts PLY files — triangle/quad meshes and point clouds, ASCII or
//! binary — into AutoCAD-compatible DXF, streaming with bounded memory,
//! with declared units (label-only or scaling), optional reduction, and
//! checkpoint/resume for interrupted conversions.
//!
//! This crate is the single engine behind every ScanForge front-end:
//!
//! * `scanforge-cli` — the `scanforge` command-line binary,
//! * `src-tauri` — the desktop GUI (macOS/Windows/Linux),
//! * `scanforge-wasm` — the web version (files convert locally in the
//!   browser; nothing is uploaded).
//!
//! Architecture (multi-format from the start): importers ([`ply`]) and
//! exporters ([`dxf`], [`image`]) plug into the streaming pipeline in
//! [`convert`]; [`views`] adds the six principal orthogonal views
//! (PCA-aligned PNG renders + DXF linework + section cut). A future
//! format adds a module and a `--format` value; the pipeline, units,
//! reduction, progress, and error contracts stay put.
//!
//! The crate has zero external dependencies so it builds identically for
//! desktop and WebAssembly, and treats all input as untrusted: counts,
//! lengths, and indices are range-checked before they size anything.

pub mod convert;
pub mod dxf;
pub mod dxf_skeleton;
pub mod error;
pub mod help;
pub mod image;
pub mod job;
pub mod ply;
pub mod units;
pub mod views;

pub use convert::{
    convert_bytes, convert_file, inspect_bytes, inspect_file, thousands, ConvertOptions,
    HeaderInfo, Mode, NullSink, Progress, ProgressSink, Reduce, Stage, Summary,
};
pub use error::{ErrorKind, PlyError, Result};
pub use help::{help_text, help_topic, help_topics_json, HelpTopic, HELP_TOPICS};
pub use job::{
    base_name, convert_job_bytes, convert_job_file, convert_job_folder, convert_report,
    views_job_bytes, views_job_file, views_job_folder, views_report, zip_entries, JobSummary,
    REPORT_NAME,
};
pub use units::{declared_units_from_comments, Unit, Units};
pub use views::{
    bundle_zip, format_dimension, generate_views_bytes, generate_views_file, parse_view_formats,
    ViewKind, ViewOutput, ViewsOptions, ViewsSummary,
};

/// ScanForge version, shared by every front-end.
pub const VERSION: &str = env!("CARGO_PKG_VERSION");
