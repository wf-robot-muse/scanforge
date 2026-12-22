//! ScanForge converter engine.
//!
//! Stage A: converts PLY files — triangle/quad meshes and point
//! clouds, ASCII or binary — into AutoCAD-compatible DXF, streaming
//! with bounded memory, with declared units (label-only or scaling),
//! optional reduction, and checkpoint/resume.
//!
//! Stage B (conversion hub): inputs PLY, OBJ+MTL+textures, E57, and
//! LAS/LAZ (LAZ decompressed point-by-point, bounded memory); outputs
//! DXF, OBJ+MTL+textures, GLB, E57, and LAS, organized into
//! destination packages for AutoCAD (DXF + E57 + texture sidecar),
//! ReCap (E57 + LAS), and 3ds Max (GLB + OBJ). Every hub job
//! produces a `<name>_scanforge/` folder (ZIP on the web) with
//! sidecars and `scanforge-report.txt`. Item #4 metadata
//! ([`inspect`]) gives a compact one-line description plus a full
//! inventory for every input format.
//!
//! This crate is the single engine behind every ScanForge front-end:
//!
//! * `scanforge-cli` — the `scanforge` command-line binary,
//! * `src-tauri` — the desktop GUI (macOS/Windows/Linux),
//! * `scanforge-wasm` — the web version (files convert locally in the
//!   browser; nothing is uploaded).
//!
//! Architecture: the streaming PLY -> DXF pipeline ([`ply`],
//! [`convert`], [`dxf`]) is preserved exactly, including resume;
//! hub formats convert through the in-memory [`model::Scene`] via
//! hand-written readers/writers ([`obj`], [`glb`], [`e57`], [`las`])
//! orchestrated by [`hub`]. The single approved dependency is the
//! `laz` crate, used only for LASzip decompression. [`views`] adds the
//! six principal orthogonal views.
//!
//! The crate has zero external dependencies so it builds identically
//! for desktop and WebAssembly, and treats all input as untrusted:
//! counts, lengths, and indices are range-checked before they size
//! anything.

pub mod convert;
pub mod dxf;
pub mod dxf_skeleton;
pub mod e57;
pub mod error;
pub mod glb;
pub mod help;
pub mod hub;
pub mod image;
pub mod inspect;
pub mod job;
pub mod las;
pub mod model;
pub mod obj;
pub mod ply;
pub mod sample;
pub mod units;
pub mod views;

pub use convert::{
    convert_bytes, convert_file, inspect_bytes, inspect_file, thousands, ConvertOptions,
    HeaderInfo, Mode, NullSink, Progress, ProgressSink, Reduce, Stage, Summary,
};
pub use error::{ErrorKind, PlyError, Result};
pub use help::{help_text, help_topic, help_topics_json, HelpTopic, HELP_TOPICS};
pub use hub::{
    convert_hub_bytes, convert_hub_file, hub_report, package_formats, package_formats_for,
    parse_formats, Destination, HubBytesSummary, HubCounts, HubOptions, HubSummary, OutFormat,
    SampleSpacing,
};
pub use inspect::{
    inspect_any_bytes, inspect_any_file, load_scene_bytes, load_scene_file, InputFormat, Metadata,
};
pub use job::{
    base_name, convert_job_bytes, convert_job_file, convert_job_folder, convert_report,
    views_job_bytes, views_job_file, views_job_folder, views_report, zip_entries, JobSummary,
    REPORT_NAME,
};
pub use model::{Material, Scene, SceneFace, SceneVertex, Texture};
pub use units::{declared_units_from_comments, Unit, Units};
pub use views::{
    bundle_zip, format_dimension, generate_views_bytes, generate_views_file, parse_view_formats,
    Appearance, PointSize, ViewKind, ViewOutput, ViewsOptions, ViewsSummary,
};

/// ScanForge version, shared by every front-end.
pub const VERSION: &str = env!("CARGO_PKG_VERSION");
