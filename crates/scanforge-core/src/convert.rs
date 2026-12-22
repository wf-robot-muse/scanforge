//! The conversion engine: PLY in, DXF out, streaming and resumable.
//!
//! Pipeline shapes:
//!
//! * **Point cloud** — one pass. Vertices stream in chunks; each kept
//!   vertex becomes a DXF `POINT`. `--reduce` keeps an evenly spread
//!   subset (deterministic stride selection, exact target count).
//! * **Mesh** — two passes. Vertices stream into a spill file (bounded
//!   RAM regardless of mesh size); faces then stream and are emitted as
//!   polyface entities of at most 30,000 vertices each (see [`crate::dxf`]
//!   for why), fetching vertex data from the spill by index.
//!   `--reduce` inserts a vertex-clustering simplification between the
//!   passes: vertices falling in the same grid cell merge to their
//!   centroid, degenerate faces drop out. Memory is proportional to the
//!   *target* cluster count, and the achieved face count is reported
//!   honestly (clustering is approximate by nature).
//!
//! **Resume.** Output is written to `<output>.partial` beside the final
//! destination, with a `<output>.scanforge-checkpoint.json` recording the
//! input identity (path, size, mtime, header hash), the options, the
//! next record index, the input byte offset, and the durable output byte
//! count. Checkpoints are written at chunk boundaries after flushing. A
//! re-run with the same input and options truncates the partial file to
//! the checkpointed byte count and continues automatically; `--restart`
//! discards the checkpoint and starts fresh. The final output name only
//! ever appears via rename of a complete file, so an interrupted or
//! failed run never leaves a corrupt file that looks finished. If the
//! input or options changed since the checkpoint, resume is refused with
//! an explanation rather than producing a mix of two conversions.
//!
//! The web version uses [`convert_bytes`]: same engine, in-memory spill,
//! no checkpoint (browser tabs have nowhere durable to keep one).

use std::collections::{HashMap, HashSet};
use std::fs::File;
use std::io::{BufWriter, Cursor, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};

use crate::dxf::{self, CountingWriter, EntityExtras, PolyfaceFace, MAX_POLYFACE_VERTICES};
use crate::error::{input_io_error, output_io_error, ErrorKind, PlyError, Result};
use crate::ply::{is_layer_property, Face, PlyReader, ScalarValue, Source, Vertex};
use crate::units::Units;

/// Wall-clock timer. `std::time::Instant` panics on
/// wasm32-unknown-unknown (no clock), so on WebAssembly elapsed time
/// reports 0 and the web summary simply shows 0.00s rather than
/// crashing the tab.
struct Timer {
    #[cfg(not(target_arch = "wasm32"))]
    start: std::time::Instant,
}

impl Timer {
    fn start() -> Self {
        Timer {
            #[cfg(not(target_arch = "wasm32"))]
            start: std::time::Instant::now(),
        }
    }

    fn elapsed_secs(&self) -> f64 {
        #[cfg(not(target_arch = "wasm32"))]
        {
            self.start.elapsed().as_secs_f64()
        }
        #[cfg(target_arch = "wasm32")]
        {
            0.0
        }
    }
}

/// Records read per chunk. Large enough to amortize syscalls, small
/// enough that chunk buffers are negligible RAM.
const CHUNK: usize = 8192;
/// Faces accumulated before a polyface entity is emitted (also bounded
/// by the 30,000-vertex polyface cap at emit time).
const FACE_CHUNK_TARGET: usize = 32_768;
/// Hard cap on simplification clusters kept in RAM. Each cluster is
/// ~64 bytes, so this bounds reduce memory near 200 MB worst case; in
/// practice the grid adapts long before the cap (see `build_clusters`).
const MAX_CLUSTERS: usize = 3_000_000;

/// Which geometry to convert. `Auto` (the default) detects from the PLY
/// header: a `face` element means mesh, vertices-only means point cloud.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    /// Detect mesh vs. point cloud from the file.
    Auto,
    /// Treat as mesh; error if the file has no faces.
    Mesh,
    /// Treat as point cloud; error if the file has faces (converting a
    /// mesh as points would silently discard its faces).
    Point,
}

impl Mode {
    /// Parse `--mode` values (`auto`, `mesh`, `point`).
    pub fn parse(text: &str) -> Result<Mode> {
        match text.trim().to_ascii_lowercase().as_str() {
            "auto" => Ok(Mode::Auto),
            "mesh" => Ok(Mode::Mesh),
            "point" | "points" => Ok(Mode::Point),
            other => Err(PlyError::invalid_option(format!(
                "Unknown mode \"{other}\". Use --mode auto (detect from the file, the \
                 default), --mode mesh, or --mode point."
            ))),
        }
    }

    /// Canonical name for summaries and checkpoint fingerprints.
    pub fn name(self) -> &'static str {
        match self {
            Mode::Auto => "auto",
            Mode::Mesh => "mesh",
            Mode::Point => "point",
        }
    }
}

/// A `--reduce` request: keep a percentage of the detail, or aim for a
/// target face/point count. Both forms are accepted everywhere.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Reduce {
    /// Keep this percentage (0 < p <= 100) of faces/points.
    Percent(f64),
    /// Aim for approximately this many faces/points.
    Count(u64),
}

impl Reduce {
    /// Parse `-r` values: `25%` keeps a quarter; `500000` targets half a
    /// million. Thousands separators (`,` or `_`) are tolerated.
    pub fn parse(text: &str) -> Result<Reduce> {
        let trimmed = text.trim();
        if let Some(number) = trimmed.strip_suffix('%') {
            let cleaned: String = number.chars().filter(|c| *c != ',' && *c != '_').collect();
            let percent: f64 = cleaned.trim().parse().map_err(|_| {
                PlyError::invalid_option(format!(
                    "Cannot read --reduce value \"{text}\". Use a percentage kept \
                     (e.g. -r 25% keeps a quarter of the faces/points) or a target \
                     count (e.g. -r 500000)."
                ))
            })?;
            if !(percent > 0.0 && percent <= 100.0) {
                return Err(PlyError::invalid_option(format!(
                    "--reduce {text} is outside the valid range: a percentage kept \
                     must be greater than 0% and at most 100% (100% keeps everything, \
                     i.e. no reduction). To keep a quarter of the detail, use -r 25%."
                )));
            }
            Ok(Reduce::Percent(percent))
        } else {
            let cleaned: String = trimmed.chars().filter(|c| *c != ',' && *c != '_').collect();
            let count: u64 = cleaned.trim().parse().map_err(|_| {
                PlyError::invalid_option(format!(
                    "Cannot read --reduce value \"{text}\". Use a percentage kept \
                     (e.g. -r 25% keeps a quarter of the faces/points) or a target \
                     count (e.g. -r 500000)."
                ))
            })?;
            if count == 0 {
                return Err(PlyError::invalid_option(
                    "--reduce 0 would delete the entire model. Give a target of at \
                     least 1, or a percentage like -r 25%."
                        .to_string(),
                ));
            }
            Ok(Reduce::Count(count))
        }
    }

    /// The target count this request implies for an input of `total`
    /// faces/points.
    pub fn target_for(self, total: u64) -> u64 {
        match self {
            Reduce::Percent(p) => ((total as f64 * p / 100.0).floor() as u64).max(1),
            Reduce::Count(c) => c,
        }
    }

    /// Canonical description for summaries/fingerprints.
    pub fn describe(self) -> String {
        match self {
            Reduce::Percent(p) => format!("{p}% kept"),
            Reduce::Count(c) => format!("target {c}"),
        }
    }
}

/// Options for one conversion. Units are required — there is no default,
/// by design (see [`crate::units`]).
#[derive(Debug, Clone)]
pub struct ConvertOptions {
    /// Mesh/point selection (default `Auto`).
    pub mode: Mode,
    /// Declared units (required).
    pub units: Units,
    /// Optional reduction.
    pub reduce: Option<Reduce>,
    /// Discard any checkpoint and convert from scratch.
    pub restart: bool,
}

/// Pipeline stage reported with progress.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Stage {
    /// Reading vertices (mesh pass 1, or the only point-cloud pass).
    ReadingVertices,
    /// Writing DXF POINT entities.
    WritingPoints,
    /// Vertex-clustering simplification (`--reduce` on a mesh).
    Simplifying,
    /// Reading faces and writing polyface entities (mesh pass 2).
    WritingMesh,
    /// Writing the DXF footer and renaming the output into place.
    Finalizing,
    /// Views: computing principal axes (PCA) and loading the model.
    Aligning,
    /// Views: rendering/writing one orthographic view at a time
    /// (`done`/`total` count views, including the section when asked).
    RenderingViews,
}

impl Stage {
    /// Short label for progress displays.
    pub fn label(self) -> &'static str {
        match self {
            Stage::ReadingVertices => "reading vertices",
            Stage::WritingPoints => "writing points",
            Stage::Simplifying => "simplifying mesh",
            Stage::WritingMesh => "writing mesh",
            Stage::Finalizing => "finalizing",
            Stage::Aligning => "aligning to principal axes",
            Stage::RenderingViews => "rendering views",
        }
    }
}

/// One progress update. `done`/`total` count records of the current stage
/// (vertices or faces); front-ends derive percent, throughput, and ETA.
#[derive(Debug, Clone)]
pub struct Progress {
    /// Current pipeline stage.
    pub stage: Stage,
    /// Records processed in this stage so far.
    pub done: u64,
    /// Total records in this stage.
    pub total: u64,
    /// DXF bytes written so far.
    pub output_bytes: u64,
    /// True when this run resumed from a checkpoint.
    pub resumed: bool,
}

impl Progress {
    /// Completion fraction of the current stage, 0.0–1.0.
    pub fn fraction(&self) -> f64 {
        if self.total == 0 {
            1.0
        } else {
            (self.done as f64 / self.total as f64).clamp(0.0, 1.0)
        }
    }
}

/// Receives progress updates and can request cancellation. Implemented by
/// the CLI (progress bar), the GUI (events to the webview), and the web
/// version (JS callback).
pub trait ProgressSink {
    /// Called at chunk boundaries (throttling is the sink's business).
    fn progress(&mut self, progress: &Progress);
    /// Polled at chunk boundaries; return true to cancel cleanly (the
    /// checkpoint is kept, so re-running resumes).
    fn cancelled(&self) -> bool {
        false
    }
}

/// A sink that ignores progress (tests, quiet mode).
pub struct NullSink;

impl ProgressSink for NullSink {
    fn progress(&mut self, _progress: &Progress) {}
}

/// What a finished conversion did, for the summary every front-end shows.
#[derive(Debug, Clone)]
pub struct Summary {
    /// Geometry actually converted (`Mesh` or `Point`, never `Auto`).
    pub mode_used: Mode,
    /// Vertices in the input.
    pub vertices_in: u64,
    /// Faces in the input (0 for point clouds).
    pub faces_in: u64,
    /// DXF entities written (POINTs, or polyface POLYLINEs).
    pub entities_out: u64,
    /// Points written (point mode).
    pub points_out: u64,
    /// Faces written (mesh mode, after any reduction/triangulation).
    pub faces_out: u64,
    /// Vertices written across all polyface entities (mesh mode; can
    /// exceed the input count slightly when a mesh is split into
    /// multiple polyfaces and boundary vertices repeat).
    pub vertices_out: u64,
    /// True when vertex/face true color was carried into the DXF.
    pub colors_preserved: bool,
    /// Final DXF size in bytes.
    pub output_bytes: u64,
    /// True when this run resumed from a checkpoint.
    pub resumed: bool,
    /// Honest-limits and outcome notes (data DXF cannot carry, achieved
    /// reduction, degenerate faces dropped, ...).
    pub notes: Vec<String>,
    /// Wall-clock seconds for the conversion.
    pub elapsed_secs: f64,
    /// Edge LINE entities written (PLY `edge` element).
    pub edges_out: u64,
    /// DXF layers created for classification/material/edges.
    pub layers: Vec<String>,
    /// What was converted beyond geometry (face colors, alpha,
    /// scalar fields to XDATA, texture MATERIAL, ...), for the
    /// job report.
    pub converted: Vec<String>,
    /// Texture image named by the PLY header, if any.
    pub texture_file: Option<String>,
    /// Header comment/obj_info lines (drawing metadata).
    pub header_comments: Vec<String>,
}

/// Header facts for file lists / inspect displays, without converting.
#[derive(Debug, Clone)]
pub struct HeaderInfo {
    /// Encoding name (`ASCII`, `binary little-endian`, ...).
    pub format: String,
    /// Declared vertex count.
    pub vertex_count: u64,
    /// Declared face count.
    pub face_count: u64,
    /// True for mesh, false for point cloud.
    pub is_mesh: bool,
    /// True when vertices carry colors.
    pub has_vertex_color: bool,
    /// Header comments, if any.
    pub comments: Vec<String>,
    /// Units explicitly declared in a header comment (`units: meters`,
    /// `unit: ft`, `units = m`), or `None` when the file declares none
    /// or its declarations conflict/are ambiguous (see
    /// [`crate::units::declared_units_from_comments`]).
    ///
    /// This is the API front-ends use to surface declared units: show
    /// `declared_units` in the file metadata and prepopulate "Units in
    /// file" with it (output stays "Same" / unchanged), while still
    /// letting an explicit user choice override it. Never derived from
    /// coordinate magnitude.
    pub declared_units: Option<crate::units::Unit>,
    /// Input data DXF cannot carry (see [`crate::ply::Header`]).
    pub data_dxf_cannot_carry: Vec<String>,
}

impl HeaderInfo {
    fn from_header(header: &crate::ply::Header) -> Self {
        HeaderInfo {
            format: header.format.name().to_string(),
            vertex_count: header.vertex_count(),
            face_count: header.face_count(),
            is_mesh: header.is_mesh(),
            has_vertex_color: header.has_vertex_color(),
            comments: header.comments.clone(),
            declared_units: header.declared_units(),
            data_dxf_cannot_carry: header.data_dxf_cannot_carry(),
        }
    }

    /// One-line description, e.g. `mesh, 1,204,553 vertices, 2,409,102
    /// faces, binary little-endian, vertex colors`.
    pub fn describe(&self) -> String {
        let kind = if self.is_mesh { "mesh" } else { "point cloud" };
        let mut text = format!("{kind}, {} vertices", thousands(self.vertex_count));
        if self.is_mesh {
            text += &format!(", {} faces", thousands(self.face_count));
        }
        text += &format!(", {}", self.format);
        if self.has_vertex_color {
            text += ", vertex colors";
        }
        text
    }
}

/// Format an integer with thousands separators for human displays.
pub fn thousands(n: u64) -> String {
    let digits = n.to_string();
    let mut out = String::new();
    for (i, ch) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i).is_multiple_of(3) {
            out.push(',');
        }
        out.push(ch);
    }
    out
}

/// Inspect a PLY file's header without converting it.
pub fn inspect_file(path: &Path) -> Result<HeaderInfo> {
    let file =
        File::open(path).map_err(|e| input_io_error(&format!("\"{}\"", path.display()), &e))?;
    let reader = PlyReader::open(Source::new(file, format!("\"{}\"", path.display())))?;
    Ok(HeaderInfo::from_header(&reader.header))
}

/// Inspect PLY bytes (web version) without converting.
pub fn inspect_bytes(bytes: &[u8], label: &str) -> Result<HeaderInfo> {
    let reader = PlyReader::open(Source::new(Cursor::new(bytes), format!("\"{label}\"")))?;
    Ok(HeaderInfo::from_header(&reader.header))
}

// ---------------------------------------------------------------------------
// Spill storage: vertices (and the simplification remap) live on disk for
// file conversions so RAM stays bounded; in memory for the web version,
// where the input already lives in RAM by definition.
// ---------------------------------------------------------------------------

/// Max per-vertex scalar fields carried through the mesh spill
/// (points stream directly and have no cap). Fields beyond this are
/// named in the report.
const MAX_SPILL_EXTRAS: usize = 8;
/// Spill record size: xyz(24) color(4) alpha(4) uv(16) extras(64)
/// layer-value(8) + padding.
const SPILL_RECORD: usize = 128;

/// One spilled vertex: position, packed color, alpha, UV, up to
/// [`MAX_SPILL_EXTRAS`] scalar-field values, and the
/// classification/material value used for layer assignment.
#[derive(Debug, Clone, Copy)]
struct SpillVertex {
    x: f64,
    y: f64,
    z: f64,
    color: u32,
    alpha: Option<u8>,
    uv: Option<[f64; 2]>,
    extras: [f64; MAX_SPILL_EXTRAS],
    layer_value: Option<f64>,
}

impl Default for SpillVertex {
    fn default() -> Self {
        SpillVertex {
            x: 0.0,
            y: 0.0,
            z: 0.0,
            color: 0,
            alpha: None,
            uv: None,
            extras: [f64::NAN; MAX_SPILL_EXTRAS],
            layer_value: None,
        }
    }
}

impl SpillVertex {
    fn from_vertex(v: &Vertex) -> Self {
        let mut extras = [f64::NAN; MAX_SPILL_EXTRAS];
        for (i, (_, value)) in v.extras.iter().take(MAX_SPILL_EXTRAS).enumerate() {
            extras[i] = value.as_f64();
        }
        SpillVertex {
            x: v.x,
            y: v.y,
            z: v.z,
            color: match v.color {
                Some([r, g, b]) => 0xFF00_0000 | ((r as u32) << 16) | ((g as u32) << 8) | b as u32,
                None => 0,
            },
            alpha: v.alpha,
            uv: v.uv,
            extras,
            layer_value: v.layer_value().map(|(_, value)| value.as_f64()),
        }
    }

    fn color(&self) -> Option<[u8; 3]> {
        if self.color == 0 {
            None
        } else {
            Some([
                (self.color >> 16) as u8,
                (self.color >> 8) as u8,
                self.color as u8,
            ])
        }
    }

    fn encode(&self, out: &mut [u8; SPILL_RECORD]) {
        out.fill(0);
        out[0..8].copy_from_slice(&self.x.to_le_bytes());
        out[8..16].copy_from_slice(&self.y.to_le_bytes());
        out[16..24].copy_from_slice(&self.z.to_le_bytes());
        out[24..28].copy_from_slice(&self.color.to_le_bytes());
        out[28..32].copy_from_slice(&self.alpha.map(|a| a as i32).unwrap_or(-1).to_le_bytes());
        let (u, v) = self
            .uv
            .map(|uv| (uv[0], uv[1]))
            .unwrap_or((f64::NAN, f64::NAN));
        out[32..40].copy_from_slice(&u.to_le_bytes());
        out[40..48].copy_from_slice(&v.to_le_bytes());
        for (i, value) in self.extras.iter().enumerate() {
            out[48 + i * 8..56 + i * 8].copy_from_slice(&value.to_le_bytes());
        }
        out[112..120].copy_from_slice(&self.layer_value.unwrap_or(f64::NAN).to_le_bytes());
    }

    fn decode(bytes: &[u8]) -> Self {
        let f =
            |range: std::ops::Range<usize>| f64::from_le_bytes(bytes[range].try_into().unwrap());
        let alpha_raw = i32::from_le_bytes(bytes[28..32].try_into().unwrap());
        let (u, v) = (f(32..40), f(40..48));
        let mut extras = [f64::NAN; MAX_SPILL_EXTRAS];
        for (i, slot) in extras.iter_mut().enumerate() {
            *slot = f(48 + i * 8..56 + i * 8);
        }
        let layer = f(112..120);
        SpillVertex {
            x: f(0..8),
            y: f(8..16),
            z: f(16..24),
            color: u32::from_le_bytes(bytes[24..28].try_into().unwrap()),
            alpha: if alpha_raw < 0 {
                None
            } else {
                Some(alpha_raw as u8)
            },
            uv: if u.is_nan() && v.is_nan() {
                None
            } else {
                Some([u, v])
            },
            extras,
            layer_value: if layer.is_nan() { None } else { Some(layer) },
        }
    }
}

/// Vertex spill: append during pass 1, random-access during face output,
/// sequential scan during simplification.
enum Spill {
    File {
        file: File,
        path: PathBuf,
        count: u64,
        write_buf: Vec<u8>,
    },
    Memory(Vec<SpillVertex>),
}

impl Spill {
    fn file(path: PathBuf) -> Result<Spill> {
        // Read+write: vertices are appended, then read back by index.
        let file = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(true)
            .open(&path)
            .map_err(|e| output_io_error(&format!("temporary file \"{}\"", path.display()), &e))?;
        Ok(Spill::File {
            file,
            path,
            count: 0,
            write_buf: Vec::with_capacity(CHUNK * SPILL_RECORD),
        })
    }

    fn push(&mut self, vertex: SpillVertex) -> Result<()> {
        match self {
            Spill::Memory(vec) => {
                vec.push(vertex);
                Ok(())
            }
            Spill::File {
                file,
                path,
                count,
                write_buf,
            } => {
                let mut record = [0u8; SPILL_RECORD];
                vertex.encode(&mut record);
                write_buf.extend_from_slice(&record);
                *count += 1;
                if write_buf.len() >= CHUNK * SPILL_RECORD {
                    file.write_all(write_buf).map_err(|e| {
                        output_io_error(&format!("temporary file \"{}\"", path.display()), &e)
                    })?;
                    write_buf.clear();
                }
                Ok(())
            }
        }
    }

    fn finish_writing(&mut self) -> Result<()> {
        if let Spill::File {
            file,
            path,
            write_buf,
            ..
        } = self
        {
            if !write_buf.is_empty() {
                file.write_all(write_buf).map_err(|e| {
                    output_io_error(&format!("temporary file \"{}\"", path.display()), &e)
                })?;
                write_buf.clear();
            }
            file.flush().map_err(|e| {
                output_io_error(&format!("temporary file \"{}\"", path.display()), &e)
            })?;
        }
        Ok(())
    }

    fn get(&mut self, index: u32) -> Result<SpillVertex> {
        match self {
            Spill::Memory(vec) => Ok(vec[index as usize]),
            Spill::File { file, path, .. } => {
                let mut record = [0u8; SPILL_RECORD];
                file.seek(SeekFrom::Start(index as u64 * SPILL_RECORD as u64))
                    .and_then(|_| file.read_exact(&mut record))
                    .map_err(|e| {
                        output_io_error(&format!("temporary file \"{}\"", path.display()), &e)
                    })?;
                Ok(SpillVertex::decode(&record))
            }
        }
    }

    /// Sequential scan in chunks (simplification assignment pass).
    fn scan(&mut self, mut visit: impl FnMut(u64, &SpillVertex) -> Result<()>) -> Result<()> {
        match self {
            Spill::Memory(vec) => {
                for (i, v) in vec.iter().enumerate() {
                    visit(i as u64, v)?;
                }
                Ok(())
            }
            Spill::File {
                file, path, count, ..
            } => {
                file.seek(SeekFrom::Start(0)).map_err(|e| {
                    output_io_error(&format!("temporary file \"{}\"", path.display()), &e)
                })?;
                let total = *count;
                let mut index = 0u64;
                let mut buf = vec![0u8; CHUNK * SPILL_RECORD];
                while index < total {
                    let want = ((total - index).min(CHUNK as u64) as usize) * SPILL_RECORD;
                    file.read_exact(&mut buf[..want]).map_err(|e| {
                        output_io_error(&format!("temporary file \"{}\"", path.display()), &e)
                    })?;
                    for i in 0..want / SPILL_RECORD {
                        let vertex =
                            SpillVertex::decode(&buf[i * SPILL_RECORD..(i + 1) * SPILL_RECORD]);
                        visit(index, &vertex)?;
                        index += 1;
                    }
                }
                Ok(())
            }
        }
    }

    /// Delete the spill file (memory variant needs nothing).
    fn cleanup(self) {
        if let Spill::File { path, .. } = self {
            let _ = std::fs::remove_file(path);
        }
    }
}

/// Vertex→cluster remap storage, same disk/memory split as the spill.
enum Remap {
    File { file: File, path: PathBuf },
    Memory(Vec<u32>),
}

impl Remap {
    fn file(path: PathBuf) -> Result<Remap> {
        // Read+write: vertices are appended, then read back by index.
        let file = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(true)
            .open(&path)
            .map_err(|e| output_io_error(&format!("temporary file \"{}\"", path.display()), &e))?;
        Ok(Remap::File { file, path })
    }

    /// Truncate back to empty (simplification retries with a coarser grid).
    fn reset(&mut self) -> Result<()> {
        match self {
            Remap::Memory(vec) => {
                vec.clear();
                Ok(())
            }
            Remap::File { file, path } => file
                .seek(SeekFrom::Start(0))
                .and_then(|_| file.set_len(0))
                .map_err(|e| {
                    output_io_error(&format!("temporary file \"{}\"", path.display()), &e)
                }),
        }
    }

    fn write_all(&mut self, values: &[u32]) -> Result<()> {
        match self {
            Remap::Memory(vec) => {
                vec.extend_from_slice(values);
                Ok(())
            }
            Remap::File { file, path } => {
                let mut bytes = Vec::with_capacity(values.len() * 4);
                for v in values {
                    bytes.extend_from_slice(&v.to_le_bytes());
                }
                file.write_all(&bytes).map_err(|e| {
                    output_io_error(&format!("temporary file \"{}\"", path.display()), &e)
                })
            }
        }
    }

    fn get(&mut self, index: u32) -> Result<u32> {
        match self {
            Remap::Memory(vec) => Ok(vec[index as usize]),
            Remap::File { file, path } => {
                let mut buf = [0u8; 4];
                file.seek(SeekFrom::Start(index as u64 * 4))
                    .and_then(|_| file.read_exact(&mut buf))
                    .map_err(|e| {
                        output_io_error(&format!("temporary file \"{}\"", path.display()), &e)
                    })?;
                Ok(u32::from_le_bytes(buf))
            }
        }
    }

    fn cleanup(self) {
        if let Remap::File { path, .. } = self {
            let _ = std::fs::remove_file(path);
        }
    }
}

// ---------------------------------------------------------------------------
// Checkpoint: the resume contract, stored as small JSON beside the output.
// Written by hand (no serde in the zero-dependency core); the parser only
// reads back what the writer emits, and any surprise is a mismatch error,
// never a guess.
// ---------------------------------------------------------------------------

/// Durable conversion state at a chunk boundary.
#[derive(Debug, Clone)]
struct Checkpoint {
    input_path: String,
    input_size: u64,
    input_mtime_secs: i64,
    header_hash: u64,
    options_fingerprint: String,
    /// "points" or "mesh-faces": which pass to resume in.
    stage: String,
    /// Next record index to process in that pass.
    next_index: u64,
    /// Input byte offset of that record.
    input_offset: u64,
    /// Durable bytes in the partial output file.
    output_bytes: u64,
    entities_out: u64,
    faces_out: u64,
    points_out: u64,
    vertices_out: u64,
    /// DXF handles allocated to entities so far (resume allocator).
    handles_out: u64,
    /// Geometry bounds written so far (for DXF extents/viewport
    /// framing after resume); `None` before any entity is written.
    bounds: Option<([f64; 3], [f64; 3])>,
}

impl Checkpoint {
    fn to_json(&self) -> String {
        format!(
            "{{\n  \"scanforge_checkpoint\": 4,\n  \"input_path\": {},\n  \"input_size\": {},\n  \"input_mtime_secs\": {},\n  \"header_hash\": {},\n  \"options\": {},\n  \"stage\": {},\n  \"next_index\": {},\n  \"input_offset\": {},\n  \"output_bytes\": {},\n  \"entities_out\": {},\n  \"faces_out\": {},\n  \"points_out\": {},\n  \"vertices_out\": {},\n  \"handles_out\": {},\n  \"bounds_valid\": {},\n  \"bounds_min_x\": {},\n  \"bounds_min_y\": {},\n  \"bounds_min_z\": {},\n  \"bounds_max_x\": {},\n  \"bounds_max_y\": {},\n  \"bounds_max_z\": {}\n}}\n",
            json_string(&self.input_path),
            self.input_size,
            self.input_mtime_secs,
            self.header_hash,
            json_string(&self.options_fingerprint),
            json_string(&self.stage),
            self.next_index,
            self.input_offset,
            self.output_bytes,
            self.entities_out,
            self.faces_out,
            self.points_out,
            self.vertices_out,
            self.handles_out,
            if self.bounds.is_some() { 1 } else { 0 },
            crate::dxf::format_coord(self.bounds.map(|b| b.0[0]).unwrap_or(0.0)),
            crate::dxf::format_coord(self.bounds.map(|b| b.0[1]).unwrap_or(0.0)),
            crate::dxf::format_coord(self.bounds.map(|b| b.0[2]).unwrap_or(0.0)),
            crate::dxf::format_coord(self.bounds.map(|b| b.1[0]).unwrap_or(0.0)),
            crate::dxf::format_coord(self.bounds.map(|b| b.1[1]).unwrap_or(0.0)),
            crate::dxf::format_coord(self.bounds.map(|b| b.1[2]).unwrap_or(0.0)),
        )
    }

    fn from_json(text: &str) -> Option<Checkpoint> {
        Some(Checkpoint {
            input_path: json_get_string(text, "input_path")?,
            input_size: json_get_u64(text, "input_size")?,
            input_mtime_secs: json_get_i64(text, "input_mtime_secs")?,
            header_hash: json_get_u64(text, "header_hash")?,
            options_fingerprint: json_get_string(text, "options")?,
            stage: json_get_string(text, "stage")?,
            next_index: json_get_u64(text, "next_index")?,
            input_offset: json_get_u64(text, "input_offset")?,
            output_bytes: json_get_u64(text, "output_bytes")?,
            entities_out: json_get_u64(text, "entities_out")?,
            faces_out: json_get_u64(text, "faces_out")?,
            points_out: json_get_u64(text, "points_out")?,
            vertices_out: json_get_u64(text, "vertices_out")?,
            handles_out: json_get_u64(text, "handles_out").unwrap_or(0),
            bounds: match json_get_u64(text, "bounds_valid")? {
                0 => None,
                _ => Some((
                    [
                        json_get_f64(text, "bounds_min_x")?,
                        json_get_f64(text, "bounds_min_y")?,
                        json_get_f64(text, "bounds_min_z")?,
                    ],
                    [
                        json_get_f64(text, "bounds_max_x")?,
                        json_get_f64(text, "bounds_max_y")?,
                        json_get_f64(text, "bounds_max_z")?,
                    ],
                )),
            },
        })
    }
}

/// Minimal JSON string escaping for checkpoint paths/fingerprints.
fn json_string(value: &str) -> String {
    let mut out = String::with_capacity(value.len() + 2);
    out.push('"');
    for ch in value.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => out.push_str(&format!("\\u{:04x}", c as u32)),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

fn json_get_string(text: &str, key: &str) -> Option<String> {
    let needle = format!("\"{key}\": \"");
    let start = text.find(&needle)? + needle.len();
    let mut out = String::new();
    let mut chars = text[start..].chars();
    loop {
        match chars.next()? {
            '"' => return Some(out),
            '\\' => match chars.next()? {
                '"' => out.push('"'),
                '\\' => out.push('\\'),
                'n' => out.push('\n'),
                'r' => out.push('\r'),
                't' => out.push('\t'),
                'u' => {
                    let hex: String = chars.by_ref().take(4).collect();
                    out.push(char::from_u32(u32::from_str_radix(&hex, 16).ok()?)?);
                }
                _ => return None,
            },
            c => out.push(c),
        }
    }
}

fn json_get_u64(text: &str, key: &str) -> Option<u64> {
    let needle = format!("\"{key}\": ");
    let start = text.find(&needle)? + needle.len();
    let digits: String = text[start..]
        .chars()
        .take_while(|c| c.is_ascii_digit())
        .collect();
    digits.parse().ok()
}

fn json_get_i64(text: &str, key: &str) -> Option<i64> {
    let needle = format!("\"{key}\": ");
    let start = text.find(&needle)? + needle.len();
    let digits: String = text[start..]
        .chars()
        .take_while(|c| c.is_ascii_digit() || *c == '-')
        .collect();
    digits.parse().ok()
}

fn json_get_f64(text: &str, key: &str) -> Option<f64> {
    let needle = format!("\"{key}\": ");
    let start = text.find(&needle)? + needle.len();
    let digits: String = text[start..]
        .chars()
        .take_while(|c| c.is_ascii_digit() || matches!(c, '-' | '.' | 'e' | 'E' | '+'))
        .collect();
    digits.parse().ok()
}

/// Canonical options string stored in checkpoints; resume requires an
/// exact match so two different conversions never mix.
fn options_fingerprint(options: &ConvertOptions) -> String {
    format!(
        // dxf=5: entity-level writer fixes (v0.4.3) — polyface VERTEX
        // records owned by their POLYLINE, face-record subclass
        // corrected, layer 0 always declared. A partial file from an
        // older writer must never be resumed onto (its entities carry
        // the defects AutoCAD 2027 rejected), so the fingerprint
        // change forces a clean restart instead.
        "mode={};units={}:{};reduce={};dxf=5",
        options.mode.name(),
        options.units.source.symbol(),
        options.units.target.symbol(),
        options
            .reduce
            .map(|r| r.describe())
            .unwrap_or_else(|| "none".to_string())
    )
}

/// Sidecar paths derived from the output path.
fn partial_path(output: &Path) -> PathBuf {
    sibling_with_suffix(output, ".partial")
}
fn checkpoint_path(output: &Path) -> PathBuf {
    sibling_with_suffix(output, ".scanforge-checkpoint.json")
}
fn spill_path(output: &Path) -> PathBuf {
    sibling_with_suffix(output, ".scanforge-spill")
}
fn remap_path(output: &Path) -> PathBuf {
    sibling_with_suffix(output, ".scanforge-remap")
}

fn sibling_with_suffix(output: &Path, suffix: &str) -> PathBuf {
    let mut name = output
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| "output.dxf".to_string());
    name.push_str(suffix);
    output.with_file_name(name)
}

// ---------------------------------------------------------------------------
// Engine
// ---------------------------------------------------------------------------

/// State handed to the checkpoint callback at chunk boundaries.
struct CheckpointState {
    stage: &'static str,
    next_index: u64,
    input_offset: u64,
    output_bytes: u64,
    entities_out: u64,
    faces_out: u64,
    points_out: u64,
    vertices_out: u64,
    handles_out: u64,
    bounds: Option<([f64; 3], [f64; 3])>,
}

/// Resume state recovered from a checkpoint (file conversions only).
struct ResumeState {
    stage: String,
    next_index: u64,
    input_offset: u64,
    entities_out: u64,
    faces_out: u64,
    points_out: u64,
    vertices_out: u64,
    handles_out: u64,
    bounds: Option<([f64; 3], [f64; 3])>,
}

/// Validate mode/reduce against the header; returns the concrete mode and
/// the reduce target count (faces for mesh, points for point cloud).
fn plan(
    header: &crate::ply::Header,
    options: &ConvertOptions,
    label: &str,
) -> Result<(Mode, Option<u64>)> {
    let is_mesh = header.is_mesh();
    let mode_used = match options.mode {
        Mode::Auto => {
            if is_mesh {
                Mode::Mesh
            } else {
                Mode::Point
            }
        }
        Mode::Mesh => {
            if !is_mesh {
                return Err(PlyError::new(
                    ErrorKind::ModeMismatch,
                    format!(
                        "{label} is a point cloud ({} vertices, no faces), but \
                         --mode mesh was requested. There are no faces to write as a \
                         mesh. Use --mode point, or --mode auto (the default) to let \
                         ScanForge detect it.",
                        thousands(header.vertex_count())
                    ),
                ));
            }
            Mode::Mesh
        }
        Mode::Point => {
            if is_mesh {
                return Err(PlyError::new(
                    ErrorKind::ModeMismatch,
                    format!(
                        "{label} is a mesh ({} vertices, {} faces), but --mode point \
                         was requested. Converting it as points would silently discard \
                         all {} faces, so ScanForge refuses. Use --mode mesh, or \
                         --mode auto (the default).",
                        thousands(header.vertex_count()),
                        thousands(header.face_count()),
                        thousands(header.face_count())
                    ),
                ));
            }
            Mode::Point
        }
    };

    if header.vertex_count() == 0 {
        return Err(PlyError::invalid_ply(format!(
            "{label} declares zero vertices. There is no geometry to convert — the \
             export that produced this file was empty."
        )));
    }

    let total = match mode_used {
        Mode::Mesh => header.face_count(),
        _ => header.vertex_count(),
    };
    let target = match options.reduce {
        None => None,
        Some(Reduce::Percent(p)) if p >= 100.0 => None, // explicit no-op
        Some(reduce) => {
            let target = reduce.target_for(total);
            if target >= total {
                let what = if mode_used == Mode::Mesh {
                    "faces"
                } else {
                    "points"
                };
                return Err(PlyError::new(
                    ErrorKind::ReduceTargetTooLarge,
                    format!(
                        "--reduce {} asks for {} {what}, but {label} only has {} {what} \
                         — there is nothing to reduce. Give a smaller target, use a \
                         percentage (e.g. -r 25%), or drop --reduce to convert \
                         everything.",
                        reduce.describe(),
                        thousands(target),
                        thousands(total)
                    ),
                ));
            }
            Some(target)
        }
    };
    Ok((mode_used, target))
}

/// Reject non-finite coordinates with the vertex index named. DXF has no
/// representation for NaN/infinity; writing them would corrupt the
/// drawing silently.
fn check_finite(vertex: &Vertex, index: u64, label: &str) -> Result<()> {
    for (axis, value) in [("x", vertex.x), ("y", vertex.y), ("z", vertex.z)] {
        if !value.is_finite() {
            return Err(PlyError::invalid_ply(format!(
                "{label} vertex {index} has a non-finite {axis} coordinate ({value}). \
                 DXF cannot represent NaN or infinity, and writing it would corrupt \
                 the drawing. The source data has a hole or a failed measurement at \
                 this vertex — clean it in the source program and re-export."
            )));
        }
    }
    Ok(())
}

fn cancelled_error() -> PlyError {
    PlyError::new(
        ErrorKind::Cancelled,
        "Conversion cancelled. Progress is checkpointed beside the output, so running \
         the same conversion again resumes where this stopped (add --restart to start \
         over instead). No finished output file was produced."
            .to_string(),
    )
}

/// Cap on classification/material layers created in one drawing.
const MAX_LAYERS: usize = 512;

/// Layer name for a classification/material value, e.g.
/// `CLASSIFICATION_2`, `MATERIAL_7`.
fn layer_name(prop: &str, value: ScalarValue) -> String {
    let prefix = match prop {
        "classification" | "class" => "CLASSIFICATION",
        _ => "MATERIAL",
    };
    let v = value.as_f64();
    let text = if v == v.trunc() && v.abs() < 1e15 {
        format!("{}", v as i64)
    } else {
        format!("{v}")
    };
    dxf::sanitize_layer(&format!("{prefix}_{text}"))
}

/// Format a scalar field value for XDATA.
fn xdata_value(value: ScalarValue) -> String {
    match value {
        ScalarValue::Int(i) => i.to_string(),
        ScalarValue::Float(f) => crate::dxf::format_coord(f),
    }
}

/// XDATA pairs from extras + UV.
fn extras_xdata(extras: &[(String, ScalarValue)], uv: Option<[f64; 2]>) -> Vec<(String, String)> {
    let mut out: Vec<(String, String)> = extras
        .iter()
        .map(|(n, v)| (n.clone(), xdata_value(*v)))
        .collect();
    if let Some([u, v]) = uv {
        out.push(("u".into(), crate::dxf::format_coord(u)));
        out.push(("v".into(), crate::dxf::format_coord(v)));
    }
    out
}

/// Discover classification/material layers by pre-scanning the
/// relevant element (only when such a property exists; deterministic,
/// so resume rebuilds the identical layer table). Returns layer
/// names in first-seen order, capped at [`MAX_LAYERS`].
fn discover_layers<R: Read + Seek>(
    reader: &mut PlyReader<R>,
    mode_used: Mode,
) -> Result<Vec<String>> {
    let header = reader.header.clone();
    let has_layer_prop = |element_index: usize| {
        header.elements[element_index]
            .properties
            .iter()
            .any(|p| is_layer_property(p.name()))
    };
    let mut layers: Vec<String> = Vec::new();
    let push = |name: String, layers: &mut Vec<String>| {
        if !layers.contains(&name) && layers.len() < MAX_LAYERS {
            layers.push(name);
        }
    };
    match mode_used {
        Mode::Point => {
            if has_layer_prop(header.vertex_element) {
                reader.seek_element(header.vertex_element, 0)?;
                let mut chunk: Vec<Vertex> = Vec::new();
                loop {
                    let read = reader.read_vertex_chunk(&mut chunk, CHUNK)?;
                    if read == 0 {
                        break;
                    }
                    for vertex in &chunk {
                        if let Some((prop, value)) = vertex.layer_value() {
                            push(layer_name(&prop, value), &mut layers);
                        }
                    }
                }
            }
        }
        Mode::Mesh => {
            if let Some(face_element) = header.face_element {
                if has_layer_prop(face_element) {
                    reader.seek_element(face_element, 0)?;
                    let mut chunk: Vec<Face> = Vec::new();
                    loop {
                        let read = reader.read_face_chunk(&mut chunk, CHUNK)?;
                        if read == 0 {
                            break;
                        }
                        for face in &chunk {
                            if let Some((prop, value)) = face.layer_value() {
                                push(layer_name(&prop, value), &mut layers);
                            }
                        }
                    }
                }
            }
            // Vertex classification on a mesh: faces inherit the layer
            // of their first corner; discover from vertices too.
            if layers.is_empty() && has_layer_prop(header.vertex_element) {
                reader.seek_element(header.vertex_element, 0)?;
                let mut chunk: Vec<Vertex> = Vec::new();
                loop {
                    let read = reader.read_vertex_chunk(&mut chunk, CHUNK)?;
                    if read == 0 {
                        break;
                    }
                    for vertex in &chunk {
                        if let Some((prop, value)) = vertex.layer_value() {
                            push(layer_name(&prop, value), &mut layers);
                        }
                    }
                }
            }
        }
        Mode::Auto => {}
    }
    if header.edge_element().is_some() {
        push("EDGES".to_string(), &mut layers);
    }
    Ok(layers)
}

/// True when faces/vertices carry per-face or per-vertex data a
/// polyface cannot express (face color/alpha/extras/texcoords, or
/// vertex alpha/UV/extras) — those meshes write 3DFACE entities.
fn mesh_needs_3dface(header: &crate::ply::Header) -> bool {
    if header.has_face_color() {
        return true;
    }
    let vertex = &header.elements[header.vertex_element];
    let vertex_extra = vertex.properties.iter().any(|p| {
        matches!(
            p.name(),
            "alpha" | "diffuse_alpha" | "u" | "v" | "s" | "t" | "texture_u" | "texture_v"
        ) || (matches!(p, crate::ply::Property::Scalar { .. })
            && !crate::ply::is_reserved_property(p.name()))
    });
    if vertex_extra {
        return true;
    }
    if let Some(face_element) = header.face_element {
        let face = &header.elements[face_element];
        return face.properties.iter().any(|p| {
            matches!(
                p.name(),
                "alpha" | "diffuse_alpha" | "texcoord" | "texture_coords"
            ) || (matches!(p, crate::ply::Property::Scalar { .. })
                && !crate::ply::is_reserved_property(p.name()))
        });
    }
    false
}

/// Human list of everything converted beyond geometry, for the
/// summary and job report.
fn converted_notes(header: &crate::ply::Header, layers: &[String]) -> Vec<String> {
    let mut out = Vec::new();
    if header.has_vertex_color() {
        out.push("vertex true color".to_string());
    }
    if header.has_face_color() {
        out.push("face true color (3DFACE)".to_string());
    }
    let has_alpha = header.elements.iter().any(|el| {
        el.properties
            .iter()
            .any(|p| matches!(p.name(), "alpha" | "diffuse_alpha"))
    });
    if has_alpha {
        out.push("alpha/transparency (DXF entity transparency)".to_string());
    }
    let fields = header.scalar_field_names();
    if !fields.is_empty() {
        out.push(format!("scalar fields to XDATA: {}", fields.join(", ")));
    }
    if !layers.is_empty() {
        out.push(format!(
            "classification/material/edge layers: {}",
            layers.join(", ")
        ));
    }
    if let Some(texture) = header.texture_file() {
        out.push(format!(
            "texture {texture} (MATERIAL diffuse map + image copied into the job folder; \
             AutoCAD texture display on DXF mesh is fragile)"
        ));
    }
    if header.edge_element().is_some() {
        out.push("edge element to LINE entities on EDGES layer".to_string());
    }
    if !header.comments.is_empty() {
        out.push(format!(
            "header metadata ({} comment/obj_info lines, in report)",
            header.comments.len()
        ));
    }
    out
}

/// The shared engine. `save_checkpoint` is `None` for in-memory (web)
/// conversions. `spill`/`remap` storage is chosen by the caller.
#[allow(clippy::too_many_arguments)]
fn run_engine<R: Read + Seek, W: Write + Seek>(
    reader: &mut PlyReader<R>,
    writer: &mut CountingWriter<W>,
    options: &ConvertOptions,
    sink: &mut dyn ProgressSink,
    resume: Option<ResumeState>,
    mut save_checkpoint: CheckpointSaver,
    spill: Spill,
    remap: Remap,
) -> Result<Summary> {
    let started = Timer::start();
    let label = reader.label().to_string();
    let header = reader.header.clone();
    let (mode_used, reduce_target) = plan(&header, options, &label)?;
    let resumed = resume.is_some();
    let scale = options.units.scale_factor();

    let mut summary = Summary {
        mode_used,
        vertices_in: header.vertex_count(),
        faces_in: header.face_count(),
        entities_out: 0,
        points_out: 0,
        faces_out: 0,
        vertices_out: 0,
        colors_preserved: header.has_vertex_color(),
        output_bytes: 0,
        resumed,
        notes: Vec::new(),
        elapsed_secs: 0.0,
        edges_out: 0,
        layers: Vec::new(),
        converted: Vec::new(),
        texture_file: header.texture_file(),
        header_comments: header.comments.clone(),
    };
    for dropped in header.data_dxf_cannot_carry() {
        summary
            .notes
            .push(format!("Not carried into DXF: {dropped}."));
    }
    if resumed {
        summary
            .notes
            .push("Resumed from checkpoint; earlier progress was reused.".to_string());
    }

    // Fresh run: write the complete DXF skeleton now (header, classes,
    // tables, blocks; extents/viewport placeholders patched at the
    // end). Resumed run: the partial file already contains it (the
    // caller truncated to the checkpoint), so reconstruct the writer
    // state instead — handle allocator resumed after the entities
    // already written (points: one handle each; mesh: polyline +
    // vertices + face records + SEQEND per entity), bounds restored
    // from the checkpoint.
    // Classification/material/edge layers must be declared in the
    // LAYER table before any entity uses them, so discover them by
    // pre-scan (deterministic; resume rebuilds the identical table).
    let layers = discover_layers(reader, mode_used)?;
    summary.layers = layers.clone();
    summary.converted = converted_notes(&header, &layers);
    summary.colors_preserved = header.has_vertex_color() || header.has_face_color();
    let layer_table: Vec<(&str, i32)> = layers.iter().map(|name| (name.as_str(), 7)).collect();
    let mut dxf_state = if resumed {
        let state = resume.as_ref().expect("resumed implies resume state");
        dxf::resumed_state(
            options.units.target,
            &layer_table,
            dxf::FIRST_ENTITY_HANDLE + state.handles_out,
            state.bounds,
        )
    } else {
        dxf::write_header_with_layers(writer, options.units.target, None, &layer_table)
            .map_err(|e| output_io_error("the output file", &e))?
    };
    if let Some(texture) = &summary.texture_file {
        let base = texture
            .rsplit(['/', '\\'])
            .next()
            .unwrap_or(texture.as_str());
        dxf_state.set_texture(base);
    }

    // Fresh run: checkpoint immediately after the header, so even a
    // cancellation during the first pass leaves resumable state (the
    // partial file truncates back to the header and work restarts from
    // record 0 of the output pass).
    if !resumed {
        if let Some(save) = save_checkpoint.as_deref_mut() {
            save(&CheckpointState {
                stage: if mode_used == Mode::Mesh {
                    "mesh-faces"
                } else {
                    "points"
                },
                next_index: 0,
                input_offset: header.data_offset,
                output_bytes: writer.bytes_written,
                entities_out: 0,
                faces_out: 0,
                points_out: 0,
                vertices_out: 0,
                handles_out: 0,
                bounds: None,
            })?;
        }
    }

    let mut checkpoint = |state: &CheckpointState, save: &mut CheckpointSaver| -> Result<()> {
        if let Some(save) = save.as_deref_mut() {
            save(state)?;
        }
        Ok(())
    };

    match mode_used {
        Mode::Point => {
            run_points(
                reader,
                writer,
                &mut dxf_state,
                options,
                sink,
                resume,
                &mut save_checkpoint,
                &mut checkpoint,
                reduce_target,
                scale,
                &mut summary,
                spill,
                remap,
            )?;
        }
        Mode::Mesh => {
            run_mesh(
                reader,
                writer,
                &mut dxf_state,
                options,
                sink,
                resume,
                &mut save_checkpoint,
                &mut checkpoint,
                reduce_target,
                scale,
                &mut summary,
                spill,
                remap,
            )?;
        }
        Mode::Auto => unreachable!("plan() resolves Auto"),
    }

    sink.progress(&Progress {
        stage: Stage::Finalizing,
        done: 1,
        total: 1,
        output_bytes: writer.bytes_written,
        resumed,
    });
    dxf::write_footer(writer, &dxf_state).map_err(|e| output_io_error("the output file", &e))?;
    writer
        .flush()
        .map_err(|e| output_io_error("the output file", &e))?;

    summary.output_bytes = writer.bytes_written;
    summary.elapsed_secs = started.elapsed_secs();
    Ok(summary)
}

type CheckpointSaver<'a> = Option<&'a mut dyn FnMut(&CheckpointState) -> Result<()>>;
type CheckpointFn = dyn FnMut(&CheckpointState, &mut CheckpointSaver) -> Result<()>;

/// Write the PLY `edge` element as LINE entities on the EDGES layer.
/// Vertex positions come from the spill (both pipelines spill when an
/// edge element exists).
fn write_edges<R: Read + Seek, W: Write>(
    reader: &mut PlyReader<R>,
    writer: &mut CountingWriter<W>,
    dxf_state: &mut dxf::DxfState,
    spill: &mut Spill,
    scale: f64,
    summary: &mut Summary,
) -> Result<()> {
    let Some(edge_element) = reader.header.edge_element() else {
        return Ok(());
    };
    reader.seek_element(edge_element, 0)?;
    let mut chunk: Vec<crate::ply::Edge> = Vec::new();
    let mut edges_out = 0u64;
    loop {
        let read = reader.read_edge_chunk(&mut chunk, CHUNK)?;
        if read == 0 {
            break;
        }
        for edge in &chunk {
            let a = spill.get(edge.a)?;
            let b = spill.get(edge.b)?;
            let extras = EntityExtras {
                layer: Some("EDGES".to_string()),
                alpha: edge.alpha,
                xdata: extras_xdata(&edge.extras, None),
            };
            dxf::write_line_ex(
                writer,
                dxf_state,
                [a.x * scale, a.y * scale, a.z * scale],
                [b.x * scale, b.y * scale, b.z * scale],
                edge.color,
                &extras,
            )
            .map_err(|e| output_io_error("the output file", &e))?;
            edges_out += 1;
        }
    }
    summary.edges_out = edges_out;
    summary.entities_out += edges_out;
    Ok(())
}

/// Point-cloud pipeline: single streaming pass, stride reduction.
#[allow(clippy::too_many_arguments)]
fn run_points<R: Read + Seek, W: Write + Seek>(
    reader: &mut PlyReader<R>,
    writer: &mut CountingWriter<W>,
    dxf_state: &mut dxf::DxfState,
    _options: &ConvertOptions,
    sink: &mut dyn ProgressSink,
    resume: Option<ResumeState>,
    save_checkpoint: &mut CheckpointSaver,
    checkpoint: &mut CheckpointFn,
    reduce_target: Option<u64>,
    scale: f64,
    summary: &mut Summary,
    mut spill: Spill,
    remap: Remap,
) -> Result<()> {
    let label = reader.label().to_string();
    let total = reader.header.vertex_count();
    let has_edges = reader.header.edge_element().is_some();
    // Edges need vertex positions after the point pass; spill them.
    // On resume the spill is rebuilt by a pre-pass (scratch, like mesh).
    if has_edges {
        let vertex_element = reader.header.vertex_element;
        reader.seek_element(vertex_element, 0)?;
        let mut spill_chunk: Vec<Vertex> = Vec::with_capacity(CHUNK);
        loop {
            let read = reader.read_vertex_chunk(&mut spill_chunk, CHUNK)?;
            if read == 0 {
                break;
            }
            for vertex in &spill_chunk {
                spill.push(SpillVertex::from_vertex(vertex))?;
            }
        }
        spill.finish_writing()?;
    }
    let vertex_element = reader.header.vertex_element;
    let (start_index, mut points_out, mut entities_out) = match &resume {
        Some(state) => {
            if state.next_index == 0 {
                reader.seek_element(vertex_element, 0)?;
            } else {
                reader.seek_raw(vertex_element, state.next_index, state.input_offset)?;
            }
            (state.next_index, state.points_out, state.entities_out)
        }
        None => {
            reader.seek_element(vertex_element, 0)?;
            (0, 0, 0)
        }
    };
    let keep = reduce_target.unwrap_or(total);

    let mut chunk: Vec<Vertex> = Vec::with_capacity(CHUNK);
    let mut index = start_index;
    loop {
        if sink.cancelled() {
            return Err(cancelled_error());
        }
        let read = reader.read_vertex_chunk(&mut chunk, CHUNK)?;
        if read == 0 {
            break;
        }
        for vertex in &chunk {
            check_finite(vertex, index, &label)?;
            // Even-spread stride selection: keep vertex i when the
            // cumulative quota crosses an integer. Exact keep count,
            // deterministic, and resume-safe (depends only on index).
            let keep_this = ((index as u128 + 1) * keep as u128) / total as u128
                > (index as u128 * keep as u128) / total as u128;
            if keep_this {
                let extras = EntityExtras {
                    layer: vertex
                        .layer_value()
                        .map(|(prop, value)| layer_name(&prop, value))
                        .filter(|name| summary.layers.contains(name)),
                    alpha: vertex.alpha,
                    xdata: extras_xdata(&vertex.extras, vertex.uv),
                };
                dxf::write_point_ex(
                    writer,
                    dxf_state,
                    [vertex.x * scale, vertex.y * scale, vertex.z * scale],
                    vertex.color,
                    &extras,
                )
                .map_err(|e| output_io_error("the output file", &e))?;
                points_out += 1;
                entities_out += 1;
            }
            index += 1;
        }
        writer
            .flush()
            .map_err(|e| output_io_error("the output file", &e))?;
        checkpoint(
            &CheckpointState {
                stage: "points",
                next_index: index,
                input_offset: reader.tell(),
                output_bytes: writer.bytes_written,
                entities_out,
                faces_out: 0,
                points_out,
                vertices_out: points_out,
                handles_out: dxf_state.next_handle() - dxf::FIRST_ENTITY_HANDLE,
                bounds: dxf_state.bounds(),
            },
            save_checkpoint,
        )?;
        sink.progress(&Progress {
            stage: Stage::WritingPoints,
            done: index,
            total,
            output_bytes: writer.bytes_written,
            resumed: summary.resumed,
        });
    }

    summary.points_out = points_out;
    summary.entities_out = entities_out;
    summary.vertices_out = points_out;
    if has_edges {
        write_edges(reader, writer, dxf_state, &mut spill, scale, summary)?;
    }
    spill.cleanup();
    remap.cleanup();
    if reduce_target.is_some() {
        summary.notes.push(format!(
            "Reduced point cloud from {} to {} points (evenly spread thinning).",
            thousands(total),
            thousands(points_out)
        ));
    }
    Ok(())
}

/// One accumulated output face before polyface emission: vertex ids are
/// global vertex indices (no reduce) or cluster ids (reduce).
struct PendingFace {
    ids: [u32; 4],
    count: usize, // 3 or 4
    color: Option<[u8; 3]>,
    alpha: Option<u8>,
    extras: Vec<(String, ScalarValue)>,
    texcoords: Vec<f64>,
}

/// Mesh pipeline: spill vertices, optionally cluster-simplify, stream
/// faces out as polyface entities.
#[allow(clippy::too_many_arguments)]
fn run_mesh<R: Read + Seek, W: Write + Seek>(
    reader: &mut PlyReader<R>,
    writer: &mut CountingWriter<W>,
    dxf_state: &mut dxf::DxfState,
    _options: &ConvertOptions,
    sink: &mut dyn ProgressSink,
    resume: Option<ResumeState>,
    save_checkpoint: &mut CheckpointSaver,
    checkpoint: &mut CheckpointFn,
    reduce_target: Option<u64>,
    scale: f64,
    summary: &mut Summary,
    mut spill: Spill,
    mut remap: Remap,
) -> Result<()> {
    let label = reader.label().to_string();
    let vertex_total = reader.header.vertex_count();
    let face_total = reader.header.face_count();
    let vertex_element = reader.header.vertex_element;
    let face_element = reader
        .header
        .face_element
        .expect("mesh mode implies a face element");

    // Pass 1: spill vertices, tracking bounds for simplification. This
    // pass always runs (even on resume) because the spill is rebuildable
    // scratch, not checkpointed state — that keeps checkpoints tiny.
    reader.seek_element(vertex_element, 0)?;
    let mut chunk: Vec<Vertex> = Vec::with_capacity(CHUNK);
    let mut index = 0u64;
    let mut min = [f64::INFINITY; 3];
    let mut max = [f64::NEG_INFINITY; 3];
    loop {
        if sink.cancelled() {
            spill.cleanup();
            remap.cleanup();
            return Err(cancelled_error());
        }
        let read = reader.read_vertex_chunk(&mut chunk, CHUNK)?;
        if read == 0 {
            break;
        }
        for vertex in &chunk {
            check_finite(vertex, index, &label)?;
            for (axis, value) in [vertex.x, vertex.y, vertex.z].iter().enumerate() {
                min[axis] = min[axis].min(*value);
                max[axis] = max[axis].max(*value);
            }
            spill.push(SpillVertex::from_vertex(vertex))?;
            index += 1;
        }
        sink.progress(&Progress {
            stage: Stage::ReadingVertices,
            done: index,
            total: vertex_total,
            output_bytes: writer.bytes_written,
            resumed: summary.resumed,
        });
    }
    spill.finish_writing()?;

    // Optional simplification: cluster vertices on a grid.
    let mut clusters: Vec<Cluster> = Vec::new();
    if let Some(target_faces) = reduce_target {
        clusters = build_clusters(
            &mut spill,
            &mut remap,
            min,
            max,
            target_faces,
            vertex_total,
            sink,
            summary.resumed,
            writer.bytes_written,
        )?;
    }
    let reducing = reduce_target.is_some();
    let needs_3dface = mesh_needs_3dface(&reader.header);
    let vertex_extra_names: Vec<String> = reader.header.elements[reader.header.vertex_element]
        .properties
        .iter()
        .filter(|p| {
            matches!(p, crate::ply::Property::Scalar { .. })
                && !crate::ply::is_reserved_property(p.name())
        })
        .map(|p| p.name().to_string())
        .collect();

    // Pass 2: faces.
    let (start_face, mut entities_out, mut faces_out, mut vertices_out) = match &resume {
        Some(state) if state.stage == "mesh-faces" => {
            if state.next_index == 0 {
                reader.seek_element(face_element, 0)?;
            } else {
                reader.seek_raw(face_element, state.next_index, state.input_offset)?;
            }
            (
                state.next_index,
                state.entities_out,
                state.faces_out,
                state.vertices_out,
            )
        }
        _ => {
            reader.seek_element(face_element, 0)?;
            (0, 0, 0, 0)
        }
    };

    let mut face_chunk: Vec<Face> = Vec::new();
    let mut pending: Vec<PendingFace> = Vec::new();
    let mut degenerate_dropped = 0u64;
    let mut face_index = start_face;

    // Emit helper as a closure would fight the borrow checker over
    // spill/clusters; a small struct-free inline block via macro-like
    // function is used instead (emit_pending below).
    loop {
        if sink.cancelled() {
            spill.cleanup();
            remap.cleanup();
            return Err(cancelled_error());
        }
        let read = reader.read_face_chunk(&mut face_chunk, CHUNK)?;
        if read == 0 {
            break;
        }
        for face in &face_chunk {
            if reducing {
                // Triangulate (fan), remap to clusters, drop degenerates,
                // dedupe within the pending chunk.
                let mut ids: Vec<u32> = Vec::with_capacity(face.indices.len());
                for &vertex_id in &face.indices {
                    ids.push(remap.get(vertex_id)?);
                }
                for tri in 1..ids.len() - 1 {
                    let tri_ids = [ids[0], ids[tri], ids[tri + 1]];
                    if tri_ids[0] == tri_ids[1]
                        || tri_ids[1] == tri_ids[2]
                        || tri_ids[0] == tri_ids[2]
                    {
                        degenerate_dropped += 1;
                        continue;
                    }
                    pending.push(PendingFace {
                        ids: [tri_ids[0], tri_ids[1], tri_ids[2], 0],
                        count: 3,
                        color: face.color,
                        alpha: face.alpha,
                        extras: face.extras.clone(),
                        texcoords: face.texcoords.clone(),
                    });
                }
            } else if face.indices.len() <= 4 {
                let mut ids = [0u32; 4];
                ids[..face.indices.len()].copy_from_slice(&face.indices);
                pending.push(PendingFace {
                    ids,
                    count: face.indices.len(),
                    color: face.color,
                    alpha: face.alpha,
                    extras: face.extras.clone(),
                    texcoords: face.texcoords.clone(),
                });
            } else {
                // Fan-triangulate n-gons (polyface faces hold at most 4).
                for tri in 1..face.indices.len() - 1 {
                    pending.push(PendingFace {
                        ids: [face.indices[0], face.indices[tri], face.indices[tri + 1], 0],
                        count: 3,
                        color: face.color,
                        alpha: face.alpha,
                        extras: face.extras.clone(),
                        texcoords: face.texcoords.clone(),
                    });
                }
            }
            face_index += 1;
        }

        if pending.len() >= FACE_CHUNK_TARGET {
            let (e, f, v) = emit_pending(
                writer,
                dxf_state,
                &mut pending,
                &mut spill,
                &clusters,
                reducing,
                scale,
                needs_3dface,
                &vertex_extra_names,
                &summary.layers.clone(),
            )?;
            entities_out += e;
            faces_out += f;
            vertices_out += v;
            writer
                .flush()
                .map_err(|e| output_io_error("the output file", &e))?;
            checkpoint(
                &CheckpointState {
                    stage: "mesh-faces",
                    next_index: face_index,
                    input_offset: reader.tell(),
                    output_bytes: writer.bytes_written,
                    entities_out,
                    faces_out,
                    points_out: 0,
                    vertices_out,
                    handles_out: dxf_state.next_handle() - dxf::FIRST_ENTITY_HANDLE,
                    bounds: dxf_state.bounds(),
                },
                save_checkpoint,
            )?;
        }
        sink.progress(&Progress {
            stage: Stage::WritingMesh,
            done: face_index,
            total: face_total,
            output_bytes: writer.bytes_written,
            resumed: summary.resumed,
        });
    }

    if !pending.is_empty() {
        let (e, f, v) = emit_pending(
            writer,
            dxf_state,
            &mut pending,
            &mut spill,
            &clusters,
            reducing,
            scale,
            needs_3dface,
            &vertex_extra_names,
            &summary.layers.clone(),
        )?;
        entities_out += e;
        faces_out += f;
        vertices_out += v;
    }

    summary.entities_out = entities_out;
    summary.faces_out = faces_out;
    summary.vertices_out = vertices_out;
    if reducing {
        summary.notes.push(format!(
            "Simplified mesh from {} faces to {} faces ({} vertices merged into {} \
             clusters by grid clustering; the achieved count is approximate by nature \
             of the method).",
            thousands(face_total),
            thousands(faces_out),
            thousands(vertex_total),
            thousands(clusters.len() as u64)
        ));
        if degenerate_dropped > 0 {
            summary.notes.push(format!(
                "Dropped {} faces that collapsed to a line or point during \
                 simplification.",
                thousands(degenerate_dropped)
            ));
        }
    }
    if entities_out > 1 && !needs_3dface {
        summary.notes.push(format!(
            "Mesh written as {} polyface entities (DXF polyface vertex indices are \
             16-bit in some readers, so ScanForge caps each entity at {} vertices; \
             AutoCAD shows them as one continuous mesh).",
            thousands(entities_out),
            thousands(MAX_POLYFACE_VERTICES as u64)
        ));
    }

    if reader.header.edge_element().is_some() {
        write_edges(reader, writer, dxf_state, &mut spill, scale, summary)?;
    }
    spill.cleanup();
    remap.cleanup();
    Ok(())
}

/// Emit pending faces as individual 3DFACE entities carrying
/// per-face color/alpha/layer/XDATA plus per-corner vertex
/// alpha/UV/scalar fields in XDATA (v0_*, v1_*, ...).
#[allow(clippy::too_many_arguments)]
fn emit_3dfaces<W: Write>(
    writer: &mut CountingWriter<W>,
    dxf_state: &mut dxf::DxfState,
    pending: &mut Vec<PendingFace>,
    spill: &mut Spill,
    clusters: &[Cluster],
    reducing: bool,
    scale: f64,
    vertex_extra_names: &[String],
    layers: &[String],
) -> Result<(u64, u64, u64)> {
    let mut entities = 0u64;
    let mut vertices_written = 0u64;
    for face in pending.iter() {
        let mut corners: Vec<[f64; 3]> = Vec::with_capacity(face.count);
        let mut xdata = extras_xdata(&face.extras, None);
        if !face.texcoords.is_empty() {
            xdata.push((
                "texcoord".to_string(),
                face.texcoords
                    .iter()
                    .map(|v| crate::dxf::format_coord(*v))
                    .collect::<Vec<_>>()
                    .join(" "),
            ));
        }
        let mut layer: Option<String> = face
            .extras
            .iter()
            .find(|(n, _)| is_layer_property(n))
            .map(|(n, v)| layer_name(n, *v))
            .filter(|name| layers.contains(name));
        let mut alpha = face.alpha;
        for (corner, id) in face.ids[..face.count].iter().enumerate() {
            if reducing {
                let cluster = &clusters[*id as usize];
                corners.push([
                    cluster.centroid[0] * scale,
                    cluster.centroid[1] * scale,
                    cluster.centroid[2] * scale,
                ]);
            } else {
                let vertex = spill.get(*id)?;
                corners.push([vertex.x * scale, vertex.y * scale, vertex.z * scale]);
                if alpha.is_none() {
                    alpha = vertex.alpha;
                }
                if layer.is_none() {
                    if let Some(value) = vertex.layer_value {
                        // Layer property name is among vertex extras.
                        if let Some(prop) = vertex_extra_names.iter().find(|n| is_layer_property(n))
                        {
                            let name = layer_name(prop, ScalarValue::Float(value));
                            if layers.contains(&name) {
                                layer = Some(name);
                            }
                        }
                    }
                }
                if let Some([u, v]) = vertex.uv {
                    xdata.push((format!("v{corner}_u"), crate::dxf::format_coord(u)));
                    xdata.push((format!("v{corner}_v"), crate::dxf::format_coord(v)));
                }
                for (i, name) in vertex_extra_names.iter().take(MAX_SPILL_EXTRAS).enumerate() {
                    let value = vertex.extras[i];
                    if value.is_finite() {
                        xdata.push((format!("v{corner}_{name}"), crate::dxf::format_coord(value)));
                    }
                }
            }
        }
        // Face color wins; otherwise first corner color is not
        // applied (vertex colors on a 3DFACE would misrepresent the
        // gradient) — vertex colors are noted in the report.
        let extras = EntityExtras {
            layer,
            alpha,
            xdata,
        };
        dxf::write_3dface(writer, dxf_state, &corners, face.color, &extras)
            .map_err(|e| output_io_error("the output file", &e))?;
        entities += 1;
        vertices_written += face.count as u64;
    }
    let faces_written = pending.len() as u64;
    pending.clear();
    Ok((entities, faces_written, vertices_written))
}

/// Emit all pending faces as one or more polyface entities, splitting so
/// no entity exceeds the polyface vertex cap. Returns
/// (entities, faces, vertices) written.
#[allow(clippy::too_many_arguments)]
fn emit_pending<W: Write>(
    writer: &mut CountingWriter<W>,
    dxf_state: &mut dxf::DxfState,
    pending: &mut Vec<PendingFace>,
    spill: &mut Spill,
    clusters: &[Cluster],
    reducing: bool,
    scale: f64,
    needs_3dface: bool,
    vertex_extra_names: &[String],
    layers: &[String],
) -> Result<(u64, u64, u64)> {
    if needs_3dface {
        return emit_3dfaces(
            writer,
            dxf_state,
            pending,
            spill,
            clusters,
            reducing,
            scale,
            vertex_extra_names,
            layers,
        );
    }
    // Drop exact duplicate faces within this batch (common after
    // clustering merges neighboring triangles into the same triple).
    {
        let mut seen: HashSet<[u32; 4]> = HashSet::new();
        pending.retain(|face| {
            let mut key = face.ids;
            key[..face.count].sort_unstable();
            seen.insert(key)
        });
    }

    let mut entities = 0u64;
    let mut faces_written = 0u64;
    let mut vertices_written = 0u64;
    let mut start = 0usize;

    while start < pending.len() {
        // Greedily take faces while the unique-vertex count fits the cap.
        let mut unique: HashSet<u32> = HashSet::new();
        let mut end = start;
        while end < pending.len() {
            let face = &pending[end];
            let new_vertices = face.ids[..face.count]
                .iter()
                .filter(|id| !unique.contains(id))
                .count();
            if end > start && unique.len() + new_vertices > MAX_POLYFACE_VERTICES {
                break;
            }
            for id in &face.ids[..face.count] {
                unique.insert(*id);
            }
            end += 1;
        }

        // Sorted unique ids: deterministic output, and spill reads become
        // near-sequential.
        let mut sorted: Vec<u32> = unique.into_iter().collect();
        sorted.sort_unstable();
        let local_index: HashMap<u32, u32> = sorted
            .iter()
            .enumerate()
            .map(|(i, id)| (*id, (i + 1) as u32))
            .collect();

        let mut vertices: Vec<([f64; 3], Option<[u8; 3]>)> = Vec::with_capacity(sorted.len());
        for id in &sorted {
            if reducing {
                let cluster = &clusters[*id as usize];
                vertices.push((
                    [
                        cluster.centroid[0] * scale,
                        cluster.centroid[1] * scale,
                        cluster.centroid[2] * scale,
                    ],
                    cluster.color,
                ));
            } else {
                let vertex = spill.get(*id)?;
                vertices.push((
                    [vertex.x * scale, vertex.y * scale, vertex.z * scale],
                    vertex.color(),
                ));
            }
        }

        let mut faces: Vec<PolyfaceFace> = Vec::with_capacity(end - start);
        for face in &pending[start..end] {
            let mut indices = [0u32; 4];
            for (slot, id) in face.ids[..face.count].iter().enumerate() {
                indices[slot] = local_index[id];
            }
            faces.push(PolyfaceFace {
                indices,
                color: face.color,
            });
        }

        dxf::write_polyface(writer, dxf_state, &vertices, &faces)
            .map_err(|e| output_io_error("the output file", &e))?;
        entities += 1;
        faces_written += faces.len() as u64;
        vertices_written += vertices.len() as u64;
        start = end;
    }

    pending.clear();
    Ok((entities, faces_written, vertices_written))
}

/// A simplification cluster: centroid + averaged color of its vertices.
struct Cluster {
    centroid: [f64; 3],
    color: Option<[u8; 3]>,
}

/// Accumulator while assigning vertices to grid cells.
#[derive(Default, Clone, Copy)]
struct ClusterAcc {
    sx: f64,
    sy: f64,
    sz: f64,
    sr: u64,
    sg: u64,
    sb: u64,
    n: u64,
    color_n: u64,
}

/// Vertex-clustering simplification setup: choose a grid cell size from
/// the target face count, assign every vertex to a cell, write the
/// vertex→cluster remap, and return cluster centroids.
///
/// The cell size starts from the surface heuristic `cell = diag /
/// sqrt(target_clusters)` (clusters live on a surface, so count grows
/// with area, not volume). If the actual cluster count would exceed the
/// memory cap, the cell grows and assignment retries from the spill —
/// deterministic, so resume rebuilds identical clusters.
#[allow(clippy::too_many_arguments)]
fn build_clusters(
    spill: &mut Spill,
    remap: &mut Remap,
    min: [f64; 3],
    max: [f64; 3],
    target_faces: u64,
    vertex_total: u64,
    sink: &mut dyn ProgressSink,
    resumed: bool,
    output_bytes: u64,
) -> Result<Vec<Cluster>> {
    let diagonal =
        ((max[0] - min[0]).powi(2) + (max[1] - min[1]).powi(2) + (max[2] - min[2]).powi(2)).sqrt();
    if diagonal <= 0.0 || !diagonal.is_finite() {
        return Err(PlyError::invalid_ply(
            "Cannot simplify this mesh: all vertices occupy the same point, so there \
             is no surface to simplify. Convert without --reduce, or check the source \
             data."
                .to_string(),
        ));
    }
    // Closed meshes have roughly F = 2V, so target clusters ≈ target
    // faces / 2.
    let target_clusters = (target_faces / 2).max(4) as f64;
    let mut cell = diagonal / target_clusters.sqrt();

    for _attempt in 0..24 {
        let mut map: HashMap<(i64, i64, i64), u32> = HashMap::new();
        let mut accs: Vec<ClusterAcc> = Vec::new();
        let mut remap_values: Vec<u32> = Vec::with_capacity(CHUNK);
        // Remap is rewritten from scratch on each attempt; for the file
        // variant that means truncating by recreating. The caller owns
        // the path, so here we only support the append pattern by
        // resetting memory and seeking file to start via write_all of a
        // fresh attempt after truncation handled in Remap::reset.
        remap.reset()?;
        let mut over_cap = false;
        let mut scanned = 0u64;
        let mut scan_error: Option<PlyError> = None;

        let scan_result = spill.scan(|_index, vertex| {
            if over_cap {
                return Ok(());
            }
            let key = (
                ((vertex.x - min[0]) / cell).floor() as i64,
                ((vertex.y - min[1]) / cell).floor() as i64,
                ((vertex.z - min[2]) / cell).floor() as i64,
            );
            let id = match map.get(&key) {
                Some(id) => *id,
                None => {
                    if accs.len() >= MAX_CLUSTERS {
                        over_cap = true;
                        return Ok(());
                    }
                    let id = accs.len() as u32;
                    map.insert(key, id);
                    accs.push(ClusterAcc::default());
                    id
                }
            };
            let acc = &mut accs[id as usize];
            acc.sx += vertex.x;
            acc.sy += vertex.y;
            acc.sz += vertex.z;
            acc.n += 1;
            if let Some([r, g, b]) = vertex.color() {
                acc.sr += r as u64;
                acc.sg += g as u64;
                acc.sb += b as u64;
                acc.color_n += 1;
            }
            remap_values.push(id);
            if remap_values.len() >= CHUNK {
                if let Err(e) = remap.write_all(&remap_values) {
                    scan_error = Some(e);
                    return Err(PlyError::internal("remap write failed"));
                }
                remap_values.clear();
            }
            scanned += 1;
            if scanned.is_multiple_of(CHUNK as u64 * 16) {
                sink.progress(&Progress {
                    stage: Stage::Simplifying,
                    done: scanned,
                    total: vertex_total,
                    output_bytes,
                    resumed,
                });
            }
            Ok(())
        });
        if let Some(e) = scan_error {
            return Err(e);
        }
        scan_result?;

        if over_cap {
            // Too many clusters for the memory cap: coarsen and retry.
            cell *= 1.5;
            continue;
        }
        if !remap_values.is_empty() {
            remap.write_all(&remap_values)?;
        }
        sink.progress(&Progress {
            stage: Stage::Simplifying,
            done: vertex_total,
            total: vertex_total,
            output_bytes,
            resumed,
        });

        let clusters = accs
            .iter()
            .map(|acc| Cluster {
                centroid: [
                    acc.sx / acc.n as f64,
                    acc.sy / acc.n as f64,
                    acc.sz / acc.n as f64,
                ],
                color: match (
                    acc.sr.checked_div(acc.color_n),
                    acc.sg.checked_div(acc.color_n),
                    acc.sb.checked_div(acc.color_n),
                ) {
                    (Some(r), Some(g), Some(b)) => Some([r as u8, g as u8, b as u8]),
                    _ => None,
                },
            })
            .collect();
        return Ok(clusters);
    }

    Err(PlyError::new(
        ErrorKind::Internal,
        "Mesh simplification could not fit the target within ScanForge's memory cap \
         even after repeated coarsening. Try a smaller --reduce target."
            .to_string(),
    ))
}

// ---------------------------------------------------------------------------
// Public entry points
// ---------------------------------------------------------------------------

/// Convert a PLY file to a DXF file, with checkpoint/resume.
///
/// See the module docs for the resume contract. On success the partial
/// file is renamed onto `output` (replacing any previous file there) and
/// checkpoint/spill sidecars are removed. On failure the checkpoint and
/// partial file remain for resume, unless the failure happened before
/// conversion started.
pub fn convert_file(
    input: &Path,
    output: &Path,
    options: &ConvertOptions,
    sink: &mut dyn ProgressSink,
) -> Result<Summary> {
    let input_label = format!("\"{}\"", input.display());
    let metadata = std::fs::metadata(input).map_err(|e| input_io_error(&input_label, &e))?;
    if metadata.is_dir() {
        return Err(PlyError::new(
            ErrorKind::InputUnreadable,
            format!(
                "{input_label} is a folder, not a PLY file. Give ScanForge the .ply \
                 files inside it (for example: scanforge \"{}\"/*.ply -u m).",
                input.display()
            ),
        ));
    }
    let input_size = metadata.len();
    let input_mtime_secs = metadata
        .modified()
        .ok()
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0);

    let file = File::open(input).map_err(|e| input_io_error(&input_label, &e))?;
    let mut reader = PlyReader::open(Source::new(file, input_label.clone()))?;
    // Validate mode/reduce before touching any output state.
    plan(&reader.header, options, &input_label)?;

    let partial = partial_path(output);
    let checkpoint_file = checkpoint_path(output);
    let fingerprint = options_fingerprint(options);

    // Decide fresh vs. resume.
    let mut resume: Option<ResumeState> = None;
    let mut already_written: u64 = 0;
    if options.restart {
        let _ = std::fs::remove_file(&partial);
        let _ = std::fs::remove_file(&checkpoint_file);
    } else if checkpoint_file.exists() && partial.exists() {
        let text = std::fs::read_to_string(&checkpoint_file).map_err(|e| {
            output_io_error(
                &format!("checkpoint file \"{}\"", checkpoint_file.display()),
                &e,
            )
        })?;
        let saved = Checkpoint::from_json(&text).ok_or_else(|| {
            PlyError::new(
                ErrorKind::CheckpointMismatch,
                format!(
                    "The checkpoint file \"{}\" is unreadable or corrupt, so ScanForge \
                     cannot safely resume. Delete it and the partial file \"{}\", or \
                     re-run with --restart to convert from scratch.",
                    checkpoint_file.display(),
                    partial.display()
                ),
            )
        })?;
        // Identity checks: resuming onto a different input or with
        // different options would splice two conversions into one file.
        let mut mismatches: Vec<String> = Vec::new();
        if saved.input_size != input_size || saved.header_hash != reader.header.header_hash {
            mismatches.push(format!(
                "the input file changed since the interrupted run (was {} bytes, now \
                 {} bytes)",
                thousands(saved.input_size),
                thousands(input_size)
            ));
        }
        if saved.input_mtime_secs != input_mtime_secs {
            mismatches.push(
                "the input file's modification time changed since the interrupted run".to_string(),
            );
        }
        if saved.options_fingerprint != fingerprint {
            mismatches.push(format!(
                "the options differ from the interrupted run (was: {}; now: {})",
                saved.options_fingerprint, fingerprint
            ));
        }
        if !mismatches.is_empty() {
            return Err(PlyError::new(
                ErrorKind::CheckpointMismatch,
                format!(
                    "Cannot resume the interrupted conversion of {input_label}: {}. \
                     Resuming would splice two different conversions into one DXF. \
                     Re-run with --restart to convert from scratch, or restore the \
                     original input/options to resume.",
                    mismatches.join("; ")
                ),
            ));
        }
        // Truncate the partial output to the last durable byte: anything
        // beyond it was written after the final checkpoint and may be
        // torn.
        let partial_file = std::fs::OpenOptions::new()
            .write(true)
            .open(&partial)
            .map_err(|e| output_io_error(&format!("\"{}\"", partial.display()), &e))?;
        let partial_len = partial_file.metadata().map(|m| m.len()).unwrap_or(0);
        if partial_len < saved.output_bytes {
            return Err(PlyError::new(
                ErrorKind::CheckpointMismatch,
                format!(
                    "The partial output \"{}\" is {} bytes but the checkpoint expects \
                     {} durable bytes — part of the interrupted output is missing, so \
                     resuming would produce a corrupt DXF. Re-run with --restart to \
                     convert from scratch.",
                    partial.display(),
                    thousands(partial_len),
                    thousands(saved.output_bytes)
                ),
            ));
        }
        partial_file
            .set_len(saved.output_bytes)
            .map_err(|e| output_io_error(&format!("\"{}\"", partial.display()), &e))?;
        resume = Some(ResumeState {
            stage: saved.stage.clone(),
            next_index: saved.next_index,
            input_offset: saved.input_offset,
            entities_out: saved.entities_out,
            faces_out: saved.faces_out,
            points_out: saved.points_out,
            vertices_out: saved.vertices_out,
            handles_out: saved.handles_out,
            bounds: saved.bounds,
        });
        already_written = saved.output_bytes;
    } else if checkpoint_file.exists() != partial.exists() {
        // Half a resume state is no resume state; start fresh but say so
        // in the summary notes via a fresh conversion (the orphan is
        // removed so it cannot confuse a later run).
        let _ = std::fs::remove_file(&partial);
        let _ = std::fs::remove_file(&checkpoint_file);
    }

    let output_file = if resume.is_some() {
        // Write (not append) mode, positioned at the checkpointed byte:
        // the DXF footer patches header placeholders by seeking, which
        // append mode would silently redirect to end-of-file.
        let mut file = std::fs::OpenOptions::new()
            .write(true)
            .open(&partial)
            .map_err(|e| output_io_error(&format!("\"{}\"", partial.display()), &e))?;
        file.seek(SeekFrom::Start(already_written))
            .map_err(|e| output_io_error(&format!("\"{}\"", partial.display()), &e))?;
        file
    } else {
        File::create(&partial)
            .map_err(|e| output_io_error(&format!("\"{}\"", partial.display()), &e))?
    };
    let mut writer = CountingWriter::new(
        BufWriter::with_capacity(256 * 1024, output_file),
        already_written,
    );

    // Checkpoint writer closure: temp file + rename so a crash mid-write
    // cannot leave a torn checkpoint.
    let checkpoint_for_save = checkpoint_file.clone();
    let input_path_string = input.display().to_string();
    let header_hash = reader.header.header_hash;
    let mut save = |state: &CheckpointState| -> Result<()> {
        let checkpoint = Checkpoint {
            input_path: input_path_string.clone(),
            input_size,
            input_mtime_secs,
            header_hash,
            options_fingerprint: fingerprint.clone(),
            stage: state.stage.to_string(),
            next_index: state.next_index,
            input_offset: state.input_offset,
            output_bytes: state.output_bytes,
            entities_out: state.entities_out,
            faces_out: state.faces_out,
            points_out: state.points_out,
            vertices_out: state.vertices_out,
            handles_out: state.handles_out,
            bounds: state.bounds,
        };
        let temp = sibling_with_suffix(&checkpoint_for_save, ".tmp");
        std::fs::write(&temp, checkpoint.to_json())
            .map_err(|e| output_io_error(&format!("checkpoint file \"{}\"", temp.display()), &e))?;
        std::fs::rename(&temp, &checkpoint_for_save).map_err(|e| {
            output_io_error(
                &format!("checkpoint file \"{}\"", checkpoint_for_save.display()),
                &e,
            )
        })?;
        Ok(())
    };

    let spill = Spill::file(spill_path(output))?;
    let remap = Remap::file(remap_path(output))?;
    let result = run_engine(
        &mut reader,
        &mut writer,
        options,
        sink,
        resume,
        Some(&mut save),
        spill,
        remap,
    );

    match result {
        Ok(summary) => {
            drop(writer);
            // Rename into place. On Windows rename cannot replace an
            // existing file, so remove the destination first; a failure
            // there usually means AutoCAD has it open.
            if output.exists() {
                std::fs::remove_file(output).map_err(|e| {
                    output_io_error(
                        &format!(
                            "\"{}\" (replacing the previous output; if it is open in \
                             AutoCAD, close it there first — the finished conversion \
                             is safe in \"{}\" and re-running will resume at the \
                             rename step)",
                            output.display(),
                            partial.display()
                        ),
                        &e,
                    )
                })?;
            }
            std::fs::rename(&partial, output)
                .map_err(|e| output_io_error(&format!("\"{}\"", output.display()), &e))?;
            let _ = std::fs::remove_file(&checkpoint_file);
            Ok(summary)
        }
        Err(error) => {
            // Checkpoint + partial stay for resume; spill/remap were
            // already cleaned by the engine paths that own them. If the
            // error happened before any checkpoint (e.g. header write),
            // remove the empty partial so it cannot be mistaken for
            // progress.
            drop(writer);
            if !checkpoint_file.exists() {
                let _ = std::fs::remove_file(&partial);
            }
            Err(error)
        }
    }
}

/// Convert PLY bytes to DXF bytes in memory (web version). Same engine,
/// same validation and messages; no checkpoint/resume because a browser
/// tab has nowhere durable to keep one.
pub fn convert_bytes(
    bytes: &[u8],
    label: &str,
    options: &ConvertOptions,
    sink: &mut dyn ProgressSink,
) -> Result<(Vec<u8>, Summary)> {
    let mut reader = PlyReader::open(Source::new(Cursor::new(bytes), format!("\"{label}\"")))?;
    plan(&reader.header, options, &format!("\"{label}\""))?;
    let mut writer = CountingWriter::new(Cursor::new(Vec::new()), 0);
    let summary = run_engine(
        &mut reader,
        &mut writer,
        options,
        sink,
        None,
        None,
        Spill::Memory(Vec::new()),
        Remap::Memory(Vec::new()),
    )?;
    Ok((writer.into_inner().into_inner(), summary))
}
