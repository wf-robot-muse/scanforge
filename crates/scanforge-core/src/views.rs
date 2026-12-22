//! Six principal orthogonal views (front/back/left/right/top/bottom)
//! plus an optional section cut, from a PLY mesh or point cloud.
//!
//! The model is auto-aligned to its principal axes (PCA of the vertex
//! distribution), then each view is an orthographic projection at a
//! right angle to the aligned model — the standard architectural
//! drawing set. Every view can be written as a PNG render and/or DXF
//! vector linework, with a scale bar and overall dimensions annotated.
//!
//! Orientation rules (deterministic; documented in the README):
//!
//! * **Up** is the principal axis most aligned with the file's +Z, so a
//!   model that was upright in the PLY stays upright; its sign is chosen
//!   to agree with +Z.
//! * **Width** is the remaining principal axis with the larger extent
//!   (the long facade faces front); its sign agrees with the file's +X
//!   when that is unambiguous.
//! * **Depth** completes a right-handed frame. Front is therefore the
//!   long side, but PCA cannot know which long side is the "real"
//!   front of a building — front/back may be swapped versus intent,
//!   and the summary says so.
//!
//! Memory honesty: unlike conversion (which streams), views need the
//! geometry resident to project it six times. Positions are stored as
//! `f32` (12 bytes/vertex), colors packed (4 bytes), faces as three
//! `u32` indices (12 bytes/triangle). `--reduce` bounds this: point
//! clouds are stride-thinned while loading, meshes are vertex-clustered
//! to the target before faces are stored. Vertex statistics for PCA
//! are computed in a streaming first pass either way.

use std::collections::{HashMap, HashSet};
use std::fs::File;
use std::io::{BufWriter, Cursor, Read, Seek, Write};
use std::path::{Path, PathBuf};

use crate::convert::{thousands, Mode, Progress, ProgressSink, Reduce, Stage};
use crate::dxf::{self, CountingWriter, TextAlign};
use crate::error::{input_io_error, output_io_error, ErrorKind, PlyError, Result};
use crate::image::{Canvas, Rgb};
use crate::ply::{PlyReader, Source};
use crate::units::Units;

/// Records read per chunk while loading.
const CHUNK: usize = 8192;
/// Hard caps so a hostile/corrupt header cannot force an unbounded
/// allocation before `--reduce` gets a say. At the cap, positions +
/// colors are ~1.6 GB — already beyond sensible; the error tells the
/// user to reduce (the reduce path itself is bounded by its target).
const MAX_VIEW_VERTICES: u64 = 100_000_000;
const MAX_VIEW_FACES: u64 = 200_000_000;

/// Annotation ink (dark slate, matching the logo palette).
const INK: Rgb = [31, 41, 55];
/// Forge orange accent (section lines, scale bar).
const ACCENT: Rgb = [249, 115, 22];
/// Render background: print-friendly white.
const BACKGROUND: Rgb = [255, 255, 255];

/// One orthographic view direction.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ViewKind {
    /// Long facade, looking along +depth.
    Front,
    /// Opposite facade.
    Back,
    /// Left end, looking along +width.
    Left,
    /// Right end.
    Right,
    /// Plan from above (roof plan; see section for floor plan).
    Top,
    /// From below.
    Bottom,
    /// Horizontal section cut at a chosen height (floor plan).
    Section,
}

impl ViewKind {
    /// The six principal views, in drawing-set order.
    pub const SIX: [ViewKind; 6] = [
        ViewKind::Front,
        ViewKind::Back,
        ViewKind::Left,
        ViewKind::Right,
        ViewKind::Top,
        ViewKind::Bottom,
    ];

    /// File-name / CLI name (`front`, `top`, ...).
    pub fn name(self) -> &'static str {
        match self {
            ViewKind::Front => "front",
            ViewKind::Back => "back",
            ViewKind::Left => "left",
            ViewKind::Right => "right",
            ViewKind::Top => "top",
            ViewKind::Bottom => "bottom",
            ViewKind::Section => "section",
        }
    }

    /// Title drawn on the view (`FRONT`, ...).
    pub fn title(self) -> &'static str {
        match self {
            ViewKind::Front => "FRONT",
            ViewKind::Back => "BACK",
            ViewKind::Left => "LEFT",
            ViewKind::Right => "RIGHT",
            ViewKind::Top => "TOP",
            ViewKind::Bottom => "BOTTOM",
            ViewKind::Section => "SECTION",
        }
    }

    /// Parse a `--views` list (`front,top,left`). Duplicates collapse;
    /// output order is always the canonical drawing-set order so file
    /// sets are deterministic regardless of how the list was typed.
    pub fn parse_list(text: &str) -> Result<Vec<ViewKind>> {
        let mut wanted: Vec<ViewKind> = Vec::new();
        for part in text.split(',') {
            let name = part.trim().to_ascii_lowercase();
            if name.is_empty() {
                continue;
            }
            let kind = match name.as_str() {
                "front" => ViewKind::Front,
                "back" => ViewKind::Back,
                "left" => ViewKind::Left,
                "right" => ViewKind::Right,
                "top" => ViewKind::Top,
                "bottom" => ViewKind::Bottom,
                "all" | "six" => {
                    for k in ViewKind::SIX {
                        if !wanted.contains(&k) {
                            wanted.push(k);
                        }
                    }
                    continue;
                }
                other => {
                    return Err(PlyError::invalid_option(format!(
                        "Unknown view \"{other}\" in --views. Valid views: front, back, \
                         left, right, top, bottom (comma-separated, e.g. --views \
                         front,top), or omit --views for all six. The section cut is \
                         separate: --section <height>."
                    )))
                }
            };
            if !wanted.contains(&kind) {
                wanted.push(kind);
            }
        }
        if wanted.is_empty() {
            return Err(PlyError::invalid_option(
                "--views was given but names no views. Use e.g. --views front,top, or \
                 omit --views to generate all six."
                    .to_string(),
            ));
        }
        wanted.sort_by_key(|k| ViewKind::SIX.iter().position(|s| s == k).unwrap_or(6));
        Ok(wanted)
    }

    /// Screen axes for this view in aligned model coordinates
    /// (X = width, Y = depth, Z = up): returns `(u_axis, u_sign,
    /// v_axis, v_sign, near_axis, near_sign)` where screen-right is
    /// `u_sign * coord[u_axis]`, screen-up is `v_sign * coord[v_axis]`,
    /// and depth toward the viewer is `near_sign * coord[near_axis]`.
    fn axes(self) -> (usize, f32, usize, f32, usize, f32) {
        match self {
            // Viewer at -Y looking +Y: right +X, up +Z, near -Y.
            ViewKind::Front => (0, 1.0, 2, 1.0, 1, -1.0),
            // Viewer at +Y looking -Y: right -X, up +Z, near +Y.
            ViewKind::Back => (0, -1.0, 2, 1.0, 1, 1.0),
            // Viewer at -X looking +X: right -Y, up +Z, near -X.
            ViewKind::Left => (1, -1.0, 2, 1.0, 0, -1.0),
            // Viewer at +X looking -X: right +Y, up +Z, near +X.
            ViewKind::Right => (1, 1.0, 2, 1.0, 0, 1.0),
            // Viewer above looking down, back (+Y) at top of sheet:
            // right +X, up +Y, near +Z.
            ViewKind::Top | ViewKind::Section => (0, 1.0, 1, 1.0, 2, 1.0),
            // Viewer below looking up, back (+Y) at top: right -X.
            ViewKind::Bottom => (0, -1.0, 1, 1.0, 2, -1.0),
        }
    }
}

/// Options for one views run. Units are required, exactly as for
/// conversion — dimensions are meaningless without them.
#[derive(Debug, Clone)]
pub struct ViewsOptions {
    /// Declared units (required). Label-only keeps coordinates and
    /// labels dimensions in that unit; `source:target` scales first.
    pub units: Units,
    /// Which of the six views to generate (default: all six).
    pub views: Vec<ViewKind>,
    /// Write PNG renders.
    pub png: bool,
    /// Write DXF linework.
    pub dxf: bool,
    /// Section cut height in *target* units above the aligned model's
    /// bottom, when a section view is wanted.
    pub section: Option<f64>,
    /// PNG long-edge size in pixels (default 2048).
    pub size: u32,
    /// Annotate scale bar + overall dimensions (default true).
    pub dimensions: bool,
    /// Optional reduction applied before rendering.
    pub reduce: Option<Reduce>,
    /// Also render small preview PNGs into the summary (GUI thumbnails).
    pub previews: bool,
}

impl ViewsOptions {
    /// Defaults for `units`: all six views, PNG + DXF, dimensions on,
    /// 2048px, no section, no reduction.
    pub fn new(units: Units) -> Self {
        ViewsOptions {
            units,
            views: ViewKind::SIX.to_vec(),
            png: true,
            dxf: true,
            section: None,
            size: 2048,
            dimensions: true,
            reduce: None,
            previews: false,
        }
    }

    fn validate(&self) -> Result<()> {
        if !self.png && !self.dxf {
            return Err(PlyError::invalid_option(
                "No output format selected: views need at least one of PNG or DXF \
                 (-f png, -f dxf, or -f png,dxf for both)."
                    .to_string(),
            ));
        }
        if self.views.is_empty() && self.section.is_none() {
            return Err(PlyError::invalid_option(
                "No views selected. Choose at least one of front, back, left, right, \
                 top, bottom (--views front,top), or add a section cut (--section \
                 <height>)."
                    .to_string(),
            ));
        }
        if !(64..=16384).contains(&self.size) {
            return Err(PlyError::invalid_option(format!(
                "--size {} is outside the supported range 64..=16384 pixels (the PNG \
                 long edge). The default is 2048.",
                self.size
            )));
        }
        if let Some(h) = self.section {
            if !h.is_finite() || h < 0.0 {
                return Err(PlyError::invalid_option(format!(
                    "--section {h} is not a valid cut height. Give the height above \
                     the model's bottom in target units, e.g. --section 4 (with -u \
                     m:ft, 4 feet up)."
                )));
            }
        }
        Ok(())
    }

    /// Views actually generated: the selected six-subset plus the
    /// section when requested.
    fn all_views(&self) -> Vec<ViewKind> {
        let mut views = self.views.clone();
        if self.section.is_some() {
            views.push(ViewKind::Section);
        }
        views
    }
}

/// Parse a `-f/--format` value for views: `png`, `dxf`, or `png,dxf`.
pub fn parse_view_formats(text: &str) -> Result<(bool, bool)> {
    let (mut png, mut dxf) = (false, false);
    for part in text.split(',') {
        match part.trim().to_ascii_lowercase().as_str() {
            "png" => png = true,
            "dxf" => dxf = true,
            "" => {}
            other => {
                return Err(PlyError::invalid_option(format!(
                    "Unknown views format \"{other}\". Views are written as PNG renders \
                     and/or DXF linework: -f png, -f dxf, or -f png,dxf (the \
                     default)."
                )))
            }
        }
    }
    if !png && !dxf {
        return Err(PlyError::invalid_option(
            "--format names no format. Use -f png, -f dxf, or -f png,dxf.".to_string(),
        ));
    }
    Ok((png, dxf))
}

/// One generated view in memory (web version / tests).
#[derive(Debug, Clone)]
pub struct ViewOutput {
    /// View kind.
    pub kind: ViewKind,
    /// Base file name without extension, e.g. `house_front`.
    pub stem: String,
    /// PNG bytes when PNG output was requested.
    pub png: Option<Vec<u8>>,
    /// DXF bytes when DXF output was requested.
    pub dxf: Option<Vec<u8>>,
}

/// What a views run did, for the summary every front-end shows.
#[derive(Debug, Clone)]
pub struct ViewsSummary {
    /// Geometry detected (`Mesh` or `Point`, never `Auto`).
    pub mode_used: Mode,
    /// Vertices in the input.
    pub vertices_in: u64,
    /// Faces in the input (0 for point clouds).
    pub faces_in: u64,
    /// Vertices actually rendered (after any reduction).
    pub vertices_used: u64,
    /// Triangles actually rendered (after triangulation/reduction).
    pub faces_used: u64,
    /// Overall aligned dimensions in target units:
    /// `[width, depth, height]`.
    pub dimensions: [f64; 3],
    /// Files written (file API) as display paths, in view order.
    pub files: Vec<PathBuf>,
    /// Total output bytes written/generated.
    pub output_bytes: u64,
    /// Small preview PNGs `(view name, bytes)` when requested.
    pub previews: Vec<(String, Vec<u8>)>,
    /// Honest-limits notes (front ambiguity, achieved reduction,
    /// empty section, ...).
    pub notes: Vec<String>,
    /// Wall-clock seconds.
    pub elapsed_secs: f64,
}

impl ViewsSummary {
    /// `42.60 ft wide x 31.20 ft deep x 18.40 ft high` style line.
    pub fn dimensions_line(&self, units: Units) -> String {
        let u = units.target.symbol();
        format!(
            "{} {u} wide x {} {u} deep x {} {u} high",
            format_dimension(self.dimensions[0]),
            format_dimension(self.dimensions[1]),
            format_dimension(self.dimensions[2])
        )
    }
}

/// Format a dimension value: two decimals, trailing zeros trimmed
/// (`42.60` -> `42.6`, `4.00` -> `4`). Deterministic across runs.
pub fn format_dimension(value: f64) -> String {
    if !value.is_finite() {
        return "0".to_string();
    }
    let text = format!("{value:.2}");
    let text = text.trim_end_matches('0').trim_end_matches('.');
    if text.is_empty() || text == "-0" {
        "0".to_string()
    } else {
        text.to_string()
    }
}

/// Nice scale-bar length: the largest 1/2/5×10ⁿ value not exceeding
/// `max_length` (so the bar is a round number of target units).
fn nice_scale_length(max_length: f64) -> f64 {
    if max_length <= 0.0 || !max_length.is_finite() {
        return 1.0;
    }
    let magnitude = 10f64.powf(max_length.log10().floor());
    for step in [5.0, 2.0, 1.0] {
        let candidate = step * magnitude;
        if candidate <= max_length {
            return candidate;
        }
    }
    magnitude / 2.0
}

// ---------------------------------------------------------------------------
// Model loading: streaming statistics pass (centroid + covariance for
// PCA), then a load pass storing aligned, scaled f32 geometry.
// ---------------------------------------------------------------------------

/// Aligned model ready to project. Coordinates are in target units with
/// the minimum corner at the origin: X width, Y depth, Z up from 0.
struct Model {
    is_mesh: bool,
    positions: Vec<[f32; 3]>,
    /// Packed color per vertex: 0 = none, else 0xFF_RR_GG_BB.
    colors: Vec<u32>,
    /// Triangles (fan-triangulated), indices into `positions`.
    faces: Vec<[u32; 3]>,
    /// Packed face color per triangle, same packing as `colors`.
    face_colors: Vec<u32>,
    /// Aligned extents `[width, depth, height]` in target units.
    extents: [f64; 3],
    vertices_in: u64,
    faces_in: u64,
    notes: Vec<String>,
}

fn pack_color(color: Option<[u8; 3]>) -> u32 {
    match color {
        Some([r, g, b]) => 0xFF00_0000 | ((r as u32) << 16) | ((g as u32) << 8) | b as u32,
        None => 0,
    }
}

fn unpack_color(packed: u32) -> Option<Rgb> {
    if packed == 0 {
        None
    } else {
        Some([(packed >> 16) as u8, (packed >> 8) as u8, packed as u8])
    }
}

/// Eigen-decomposition of a symmetric 3×3 matrix by cyclic Jacobi
/// rotations. Returns `(eigenvalues, eigenvectors)` with eigenvector
/// `i` as `vectors[i]` (unit length). Deterministic: fixed sweep order
/// and count, no randomness.
fn jacobi_eigen(m: [[f64; 3]; 3]) -> ([f64; 3], [[f64; 3]; 3]) {
    let mut a = m;
    // v accumulates rotations; columns are eigenvectors.
    let mut v = [[1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]];
    for _ in 0..64 {
        // Largest off-diagonal element.
        let (mut p, mut q, mut largest) = (0usize, 1usize, 0.0f64);
        for (i, j) in [(0, 1), (0, 2), (1, 2)] {
            if a[i][j].abs() > largest {
                largest = a[i][j].abs();
                p = i;
                q = j;
            }
        }
        if largest < 1e-15 {
            break;
        }
        // Rotation angle that zeroes a[p][q] (Numerical Recipes form,
        // stable for large diagonal differences).
        let theta = 0.5 * (a[q][q] - a[p][p]) / a[p][q];
        let t = theta.signum() / (theta.abs() + (theta * theta + 1.0).sqrt());
        let c = 1.0 / (t * t + 1.0).sqrt();
        let s = t * c;
        for row in a.iter_mut() {
            let akp = row[p];
            let akq = row[q];
            row[p] = c * akp - s * akq;
            row[q] = s * akp + c * akq;
        }
        for k in 0..3 {
            let apk = a[p][k];
            let aqk = a[q][k];
            a[p][k] = c * apk - s * aqk;
            a[q][k] = s * apk + c * aqk;
        }
        for row in v.iter_mut() {
            let vkp = row[p];
            let vkq = row[q];
            row[p] = c * vkp - s * vkq;
            row[q] = s * vkp + c * vkq;
        }
    }
    let eigenvalues = [a[0][0], a[1][1], a[2][2]];
    let mut vectors = [[0.0; 3]; 3];
    for i in 0..3 {
        let column = [v[0][i], v[1][i], v[2][i]];
        let len = (column[0] * column[0] + column[1] * column[1] + column[2] * column[2]).sqrt();
        vectors[i] = if len > 0.0 {
            [column[0] / len, column[1] / len, column[2] / len]
        } else {
            column
        };
    }
    (eigenvalues, vectors)
}

fn dot(a: [f64; 3], b: [f64; 3]) -> f64 {
    a[0] * b[0] + a[1] * b[1] + a[2] * b[2]
}

fn cross(a: [f64; 3], b: [f64; 3]) -> [f64; 3] {
    [
        a[1] * b[2] - a[2] * b[1],
        a[2] * b[0] - a[0] * b[2],
        a[0] * b[1] - a[1] * b[0],
    ]
}

/// Choose the aligned frame `(width_axis, depth_axis, up_axis)` from
/// PCA eigenvectors, per the documented deterministic rules. Extent
/// comparison for width-vs-depth uses projected variance (eigenvalue),
/// refined by exact extents after loading (see `load_model`).
fn choose_frame(eigenvalues: [f64; 3], vectors: [[f64; 3]; 3]) -> [[f64; 3]; 3] {
    // Up: eigenvector most aligned with original +Z.
    let mut up_idx = 0;
    for i in 1..3 {
        if vectors[i][2].abs() > vectors[up_idx][2].abs() {
            up_idx = i;
        }
    }
    let mut up = vectors[up_idx];
    if up[2] < 0.0 {
        up = [-up[0], -up[1], -up[2]];
    }
    // Width: larger-variance of the remaining two.
    let rest: Vec<usize> = (0..3).filter(|&i| i != up_idx).collect();
    let width_idx = if eigenvalues[rest[0]] >= eigenvalues[rest[1]] {
        rest[0]
    } else {
        rest[1]
    };
    let mut width = vectors[width_idx];
    // Sign agrees with original +X when unambiguous; otherwise fall
    // back to +Y agreement, then to a fixed convention. This is what
    // makes front/back deterministic for a given file.
    let sign_ref = if width[0].abs() > 1e-9 {
        width[0]
    } else if width[1].abs() > 1e-9 {
        width[1]
    } else {
        1.0
    };
    if sign_ref < 0.0 {
        width = [-width[0], -width[1], -width[2]];
    }
    // Depth completes the right-handed frame: X × Y = Z ⇒ Y = Z × X.
    let depth = cross(up, width);
    [width, depth, up]
}

/// Streaming first pass: count, centroid, covariance (for PCA).
fn vertex_statistics<R: Read + Seek>(
    reader: &mut PlyReader<R>,
) -> Result<(u64, [f64; 3], [[f64; 3]; 3])> {
    reader.seek_element(reader.header.vertex_element, 0)?;
    let mut chunk = Vec::with_capacity(CHUNK);
    let (mut n, mut sum, mut sums) = (0u64, [0.0f64; 3], [[0.0f64; 3]; 3]);
    loop {
        let read = reader.read_vertex_chunk(&mut chunk, CHUNK)?;
        if read == 0 {
            break;
        }
        for v in &chunk[..read] {
            let p = [v.x, v.y, v.z];
            n += 1;
            for i in 0..3 {
                sum[i] += p[i];
                for j in 0..3 {
                    sums[i][j] += p[i] * p[j];
                }
            }
        }
    }
    if n == 0 {
        return Err(PlyError::invalid_ply(format!(
            "{} declares no vertices, so there is nothing to draw views of. Check \
             that the export actually wrote geometry.",
            reader.label()
        )));
    }
    let centroid = [sum[0] / n as f64, sum[1] / n as f64, sum[2] / n as f64];
    let mut covariance = [[0.0; 3]; 3];
    for i in 0..3 {
        for j in 0..3 {
            covariance[i][j] = sums[i][j] / n as f64 - centroid[i] * centroid[j];
        }
    }
    Ok((n, centroid, covariance))
}

/// Refine the PCA alignment by minimizing the aligned bounding-box
/// volume over small rotations (coordinate descent, deterministic).
///
/// Why: PCA of *vertices* is skewed when vertices are sparse or
/// unevenly distributed — a house mesh with 133 vertices (markers,
/// partitions, chimney) tilts several degrees off its true faces, and
/// the dimension labels then overstate the size. The true principal
/// orientation of a building-like model is also (near-)minimal
/// bounding box, so a local search from the PCA frame snaps to the
/// faces. For already-exact alignments (rotated box, dense scan) the
/// search finds no improvement and changes nothing.
///
/// Runs on a stride sample of at most 8192 points; the winning
/// rotation is applied to every position. Objective is the sum of
/// log extents (log volume), robust for flat models.
fn refine_alignment(positions: &mut [[f32; 3]]) {
    if positions.len() < 4 {
        return;
    }
    let stride = (positions.len() / 8192).max(1);
    let sample: Vec<[f64; 3]> = positions
        .iter()
        .step_by(stride)
        .map(|p| [p[0] as f64, p[1] as f64, p[2] as f64])
        .collect();

    type Mat = [[f64; 3]; 3];
    let identity: Mat = [[1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]];
    let mul = |a: &Mat, b: &Mat| -> Mat {
        let mut out = [[0.0; 3]; 3];
        for i in 0..3 {
            for j in 0..3 {
                out[i][j] = a[i][0] * b[0][j] + a[i][1] * b[1][j] + a[i][2] * b[2][j];
            }
        }
        out
    };
    let axis_rotation = |axis: usize, angle: f64| -> Mat {
        let (sin, cos) = angle.sin_cos();
        match axis {
            0 => [[1.0, 0.0, 0.0], [0.0, cos, -sin], [0.0, sin, cos]],
            1 => [[cos, 0.0, sin], [0.0, 1.0, 0.0], [-sin, 0.0, cos]],
            _ => [[cos, -sin, 0.0], [sin, cos, 0.0], [0.0, 0.0, 1.0]],
        }
    };
    let objective = |rotation: &Mat| -> f64 {
        let (mut min, mut max) = ([f64::INFINITY; 3], [f64::NEG_INFINITY; 3]);
        for p in &sample {
            for i in 0..3 {
                let v = rotation[i][0] * p[0] + rotation[i][1] * p[1] + rotation[i][2] * p[2];
                min[i] = min[i].min(v);
                max[i] = max[i].max(v);
            }
        }
        (0..3)
            .map(|i| ((max[i] - min[i]).max(0.0) + 1e-9).ln())
            .sum()
    };

    let mut rotation = identity;
    let mut best = objective(&rotation);
    let mut step = 0.15f64;
    while step > 0.0005 {
        let mut improved = false;
        for axis in 0..3 {
            for sign in [1.0, -1.0] {
                let candidate = mul(&axis_rotation(axis, sign * step), &rotation);
                let value = objective(&candidate);
                if value < best - 1e-12 {
                    rotation = candidate;
                    best = value;
                    improved = true;
                }
            }
        }
        if !improved {
            step *= 0.5;
        }
    }
    if rotation == identity {
        return;
    }
    for p in positions.iter_mut() {
        let v = [p[0] as f64, p[1] as f64, p[2] as f64];
        for i in 0..3 {
            p[i] = (rotation[i][0] * v[0] + rotation[i][1] * v[1] + rotation[i][2] * v[2]) as f32;
        }
    }
}

/// Load and align the model. Applies reduction during the load so
/// memory stays proportional to what will actually be rendered.
fn load_model<R: Read + Seek>(
    reader: &mut PlyReader<R>,
    options: &ViewsOptions,
    sink: &mut dyn ProgressSink,
) -> Result<Model> {
    let header = reader.header.clone();
    let is_mesh = header.is_mesh();
    let vertices_in = header.vertex_count();
    let faces_in = header.face_count();
    let mut notes = Vec::new();

    // Reduction target validation mirrors conversion: asking to keep
    // more than the input has is an error, not a silent no-op.
    let reduce_total = if is_mesh { faces_in } else { vertices_in };
    let reduce_target = match options.reduce {
        Some(reduce) => {
            let target = reduce.target_for(reduce_total);
            if target >= reduce_total && reduce_total > 0 {
                return Err(PlyError::new(
                    ErrorKind::ReduceTargetTooLarge,
                    format!(
                        "--reduce {} asks to keep {} {}, but {} only has {} — there is \
                         nothing to reduce. Give a smaller percentage or count, or drop \
                         --reduce to render everything.",
                        reduce.describe(),
                        thousands(target),
                        if is_mesh { "faces" } else { "points" },
                        reader.label(),
                        thousands(reduce_total)
                    ),
                ));
            }
            Some(target)
        }
        None => None,
    };
    if reduce_target.is_none() && (vertices_in > MAX_VIEW_VERTICES || faces_in > MAX_VIEW_FACES) {
        return Err(PlyError::invalid_option(format!(
            "{} has {} vertices and {} faces; views hold geometry in memory to \
                 project it six times, and this model is beyond the safe limit \
                 ({} vertices / {} faces). Add --reduce (e.g. -r 2000000) to render \
                 a reduced model, which is bounded by the target instead.",
            reader.label(),
            thousands(vertices_in),
            thousands(faces_in),
            thousands(MAX_VIEW_VERTICES),
            thousands(MAX_VIEW_FACES)
        )));
    }

    sink.progress(&Progress {
        stage: Stage::Aligning,
        done: 0,
        total: vertices_in,
        output_bytes: 0,
        resumed: false,
    });
    let (_n, centroid, covariance) = vertex_statistics(reader)?;
    let (eigenvalues, vectors) = jacobi_eigen(covariance);
    let frame = choose_frame(eigenvalues, vectors);
    let scale = options.units.scale_factor();
    let align = |x: f64, y: f64, z: f64| -> [f32; 3] {
        let d = [x - centroid[0], y - centroid[1], z - centroid[2]];
        [
            (dot(d, frame[0]) * scale) as f32,
            (dot(d, frame[1]) * scale) as f32,
            (dot(d, frame[2]) * scale) as f32,
        ]
    };

    // Load pass. Point clouds thin by exact stride selection; meshes
    // either store every vertex or cluster to the reduce target.
    reader.seek_element(header.vertex_element, 0)?;
    let mut chunk = Vec::with_capacity(CHUNK);
    let mut positions: Vec<[f32; 3]> = Vec::new();
    let mut colors: Vec<u32> = Vec::new();
    // Mesh-reduce clustering state.
    let mut cluster_of: Vec<u32> = Vec::new();
    let mut cluster_sums: Vec<([f64; 3], [f64; 3], u64)> = Vec::new();
    let cluster_cell: Option<f64> = if is_mesh {
        reduce_target.map(|target| {
            // Cell size from the model's surface-area estimate: target
            // faces need roughly target/2 clusters spread over the
            // surface. Extents here are pre-alignment bounds from the
            // covariance (std-dev × ~4 ≈ extent); approximate is fine
            // because the achieved count is reported honestly.
            let ext: Vec<f64> = eigenvalues
                .iter()
                .map(|e| (e.max(0.0)).sqrt() * 4.0 * scale)
                .collect();
            let area = 2.0 * (ext[0] * ext[1] + ext[1] * ext[2] + ext[0] * ext[2]);
            let clusters = (target as f64 / 2.0).max(1.0);
            (area / clusters).sqrt().max(1e-12)
        })
    } else {
        None
    };
    let mut cluster_index: HashMap<(i64, i64, i64), u32> = HashMap::new();

    let point_stride = if !is_mesh {
        reduce_target.map(|target| (vertices_in as f64 / target as f64).max(1.0))
    } else {
        None
    };
    let mut vertex_index = 0u64;
    let mut next_keep = 0.0f64;
    loop {
        let read = reader.read_vertex_chunk(&mut chunk, CHUNK)?;
        if read == 0 {
            break;
        }
        for v in &chunk[..read] {
            let p = align(v.x, v.y, v.z);
            if let Some(cell) = cluster_cell {
                let key = (
                    (p[0] as f64 / cell).floor() as i64,
                    (p[1] as f64 / cell).floor() as i64,
                    (p[2] as f64 / cell).floor() as i64,
                );
                let id = *cluster_index.entry(key).or_insert_with(|| {
                    cluster_sums.push(([0.0; 3], [0.0; 3], 0));
                    (cluster_sums.len() - 1) as u32
                });
                let entry = &mut cluster_sums[id as usize];
                for i in 0..3 {
                    entry.0[i] += p[i] as f64;
                }
                if let Some(c) = v.color {
                    for i in 0..3 {
                        entry.1[i] += c[i] as f64;
                    }
                }
                entry.2 += 1;
                cluster_of.push(id);
            } else if let Some(stride) = point_stride {
                if vertex_index as f64 >= next_keep {
                    positions.push(p);
                    colors.push(pack_color(v.color));
                    next_keep += stride;
                }
            } else {
                positions.push(p);
                colors.push(pack_color(v.color));
            }
            vertex_index += 1;
        }
        sink.progress(&Progress {
            stage: Stage::Aligning,
            done: vertex_index,
            total: vertices_in,
            output_bytes: 0,
            resumed: false,
        });
        if sink.cancelled() {
            return Err(PlyError::new(
                ErrorKind::Cancelled,
                "Views generation cancelled while loading the model. No view files \
                 were finalized; run again to generate them."
                    .to_string(),
            ));
        }
    }

    if cluster_cell.is_some() {
        // Materialize cluster centroids as the render vertices.
        positions = cluster_sums
            .iter()
            .map(|(sum, _, count)| {
                [
                    (sum[0] / *count as f64) as f32,
                    (sum[1] / *count as f64) as f32,
                    (sum[2] / *count as f64) as f32,
                ]
            })
            .collect();
        colors = cluster_sums
            .iter()
            .map(|(_, color_sum, count)| {
                if color_sum.iter().all(|c| *c == 0.0) {
                    0
                } else {
                    pack_color(Some([
                        (color_sum[0] / *count as f64).round().clamp(0.0, 255.0) as u8,
                        (color_sum[1] / *count as f64).round().clamp(0.0, 255.0) as u8,
                        (color_sum[2] / *count as f64).round().clamp(0.0, 255.0) as u8,
                    ]))
                }
            })
            .collect();
    }

    // Faces: fan-triangulate; validate indices against the input
    // vertex count (untrusted input rule).
    let mut faces: Vec<[u32; 3]> = Vec::new();
    let mut face_colors: Vec<u32> = Vec::new();
    if is_mesh {
        let face_element = header.face_element.expect("mesh has face element");
        reader.seek_element(face_element, 0)?;
        let mut face_chunk = Vec::with_capacity(CHUNK);
        let mut seen: HashSet<[u32; 3]> = HashSet::new();
        let dedupe = cluster_cell.is_some();
        loop {
            let read = reader.read_face_chunk(&mut face_chunk, CHUNK)?;
            if read == 0 {
                break;
            }
            for face in &face_chunk[..read] {
                for &index in &face.indices {
                    if index as u64 >= vertices_in {
                        return Err(PlyError::invalid_ply(format!(
                            "{} has a face referencing vertex {}, but the file declares \
                             only {} vertices. The file is corrupt; re-export it and try \
                             again.",
                            reader.label(),
                            index,
                            thousands(vertices_in)
                        )));
                    }
                }
                if face.indices.len() < 3 {
                    continue;
                }
                for i in 1..face.indices.len() - 1 {
                    let mut tri = [face.indices[0], face.indices[i], face.indices[i + 1]];
                    if dedupe {
                        tri = [
                            cluster_of[tri[0] as usize],
                            cluster_of[tri[1] as usize],
                            cluster_of[tri[2] as usize],
                        ];
                        if tri[0] == tri[1] || tri[1] == tri[2] || tri[0] == tri[2] {
                            continue;
                        }
                        let mut key = tri;
                        key.sort_unstable();
                        if !seen.insert(key) {
                            continue;
                        }
                    }
                    faces.push(tri);
                    face_colors.push(pack_color(face.color));
                }
            }
        }
        if dedupe {
            notes.push(format!(
                "Mesh reduced by vertex clustering before rendering: {} faces in, {} \
                 triangles rendered (clustering is approximate; the count achieved is \
                 what is reported).",
                thousands(faces_in),
                thousands(faces.len() as u64)
            ));
        }
    } else if let Some(target) = reduce_target {
        notes.push(format!(
            "Point cloud thinned before rendering: {} points in, {} rendered \
             (target {}).",
            thousands(vertices_in),
            thousands(positions.len() as u64),
            thousands(target)
        ));
    }

    if positions.is_empty() {
        return Err(PlyError::invalid_ply(format!(
            "{} produced no geometry to draw. Check that the export actually wrote \
             vertices.",
            reader.label()
        )));
    }

    // Snap the PCA frame to the model's faces (see refine_alignment):
    // sparse-vertex meshes otherwise tilt and overstate dimensions.
    refine_alignment(&mut positions);

    // Exact extents; if depth ended up wider than width (variance is
    // only an estimate), swap X/Y so front is the long facade. The
    // A 90° rotation about Z (not a mirror swap) keeps the frame
    // right-handed.
    let (mut min, mut max) = ([f32::INFINITY; 3], [f32::NEG_INFINITY; 3]);
    for p in &positions {
        for i in 0..3 {
            min[i] = min[i].min(p[i]);
            max[i] = max[i].max(p[i]);
        }
    }
    if (max[1] - min[1]) > (max[0] - min[0]) {
        for p in &mut positions {
            let (x, y) = (p[0], p[1]);
            p[0] = y;
            p[1] = -x;
        }
        let (min_x, max_x, min_y, max_y) = (min[0], max[0], min[1], max[1]);
        min[0] = min_y;
        max[0] = max_y;
        min[1] = -max_x;
        max[1] = -min_x;
    }
    // Shift minimum corner to the origin: section height and DXF
    // coordinates are then measured from the model's bottom-left.
    for p in &mut positions {
        for i in 0..3 {
            p[i] -= min[i];
        }
    }
    let extents = [
        (max[0] - min[0]) as f64,
        (max[1] - min[1]) as f64,
        (max[2] - min[2]) as f64,
    ];
    if extents.iter().all(|e| *e <= 0.0) {
        return Err(PlyError::invalid_ply(format!(
            "{} has all vertices at one point, so it has no size to draw views of. \
             Check the export — a real model spans some extent.",
            reader.label()
        )));
    }
    notes.push(
        "Auto-aligned to principal axes (bounding-box refined): up follows the \
         file's +Z and front is the long facade. PCA cannot know which long side \
         is the building's real front, so front/back (and left/right) may be \
         swapped versus intent."
            .to_string(),
    );

    Ok(Model {
        is_mesh,
        positions,
        colors,
        faces,
        face_colors,
        extents,
        vertices_in,
        faces_in,
        notes,
    })
}

// ---------------------------------------------------------------------------
// Projection helpers shared by PNG and DXF output.
// ---------------------------------------------------------------------------

/// Project an aligned point to view coordinates `(u, v, near)` in
/// target units, with u/v measured from the model's minimum corner
/// (so geometry sits in the positive quadrant of the drawing).
fn project(model: &Model, kind: ViewKind, p: [f32; 3]) -> (f64, f64, f64) {
    let (ua, us, va, vs, na, ns) = kind.axes();
    let extent = |axis: usize| model.extents[axis];
    let u = if us > 0.0 {
        p[ua] as f64
    } else {
        extent(ua) - p[ua] as f64
    };
    let v = if vs > 0.0 {
        p[va] as f64
    } else {
        extent(va) - p[va] as f64
    };
    (u, v, ns as f64 * p[na] as f64)
}

/// View plane extents `(width, height)` in target units.
fn view_extents(model: &Model, kind: ViewKind) -> (f64, f64) {
    let (ua, _, va, _, _, _) = kind.axes();
    (model.extents[ua], model.extents[va])
}

/// Triangle normal in aligned coordinates (not normalized).
fn face_normal(model: &Model, face: [u32; 3]) -> [f64; 3] {
    let a = model.positions[face[0] as usize];
    let b = model.positions[face[1] as usize];
    let c = model.positions[face[2] as usize];
    let ab = [
        (b[0] - a[0]) as f64,
        (b[1] - a[1]) as f64,
        (b[2] - a[2]) as f64,
    ];
    let ac = [
        (c[0] - a[0]) as f64,
        (c[1] - a[1]) as f64,
        (c[2] - a[2]) as f64,
    ];
    cross(ab, ac)
}

/// Section geometry at `height` above the model bottom: line segments
/// for meshes (triangle/plane intersections), projected points for
/// point clouds (a thin slab around the cut). Coordinates are plan
/// `(x, y)` in target units. Returns `(segments, points)`.
/// Section output: line segments (mesh) and slab points (point cloud),
/// in plan coordinates.
type SectionGeometry = (Vec<[(f64, f64); 2]>, Vec<(f64, f64)>);

fn section_geometry(model: &Model, height: f64) -> SectionGeometry {
    let mut segments = Vec::new();
    let mut points = Vec::new();
    if model.is_mesh {
        for face in &model.faces {
            let pts = [
                model.positions[face[0] as usize],
                model.positions[face[1] as usize],
                model.positions[face[2] as usize],
            ];
            // Intersect the triangle's edges with the plane z = height.
            let mut hits: Vec<(f64, f64)> = Vec::with_capacity(2);
            for i in 0..3 {
                let a = pts[i];
                let b = pts[(i + 1) % 3];
                let (za, zb) = (a[2] as f64 - height, b[2] as f64 - height);
                if (za < 0.0 && zb > 0.0) || (za > 0.0 && zb < 0.0) {
                    let t = za / (za - zb);
                    hits.push((
                        a[0] as f64 + t * (b[0] - a[0]) as f64,
                        a[1] as f64 + t * (b[1] - a[1]) as f64,
                    ));
                } else if za == 0.0 {
                    hits.push((a[0] as f64, a[1] as f64));
                }
            }
            hits.dedup_by(|a, b| (a.0 - b.0).abs() < 1e-12 && (a.1 - b.1).abs() < 1e-12);
            if hits.len() >= 2 {
                segments.push([hits[0], hits[1]]);
            }
        }
    } else {
        // Slab thickness: 1% of height extent, at least a hair, so a
        // floor plan gathers wall points near the cut without turning
        // into a roof plan.
        let slab = (model.extents[2] * 0.01).max(1e-9);
        for p in &model.positions {
            if (p[2] as f64 - height).abs() <= slab {
                points.push((p[0] as f64, p[1] as f64));
            }
        }
    }
    (segments, points)
}

// ---------------------------------------------------------------------------
// PNG rendering.
// ---------------------------------------------------------------------------

/// Axis-aligned rectangle for annotation layout. PNG layout uses
/// pixels with y growing downward; DXF layout uses drawing units with
/// y growing upward. Either way `y + h` is the far edge, and the
/// overlap test is the same.
#[derive(Debug, Clone, Copy, PartialEq)]
struct Rect {
    x: f64,
    y: f64,
    w: f64,
    h: f64,
}

impl Rect {
    fn right(&self) -> f64 {
        self.x + self.w
    }

    /// Far edge in y: bottom in PNG pixels, top in DXF units.
    fn far_y(&self) -> f64 {
        self.y + self.h
    }

    /// True when the interiors intersect (touching edges is fine).
    #[cfg(test)]
    fn overlaps_interior(&self, other: &Rect) -> bool {
        self.x < other.right()
            && other.x < self.right()
            && self.y < other.far_y()
            && other.y < self.far_y()
    }
}

/// The annotation text for one view, computed once so layout can
/// reserve margin bands sized to the actual labels before the object
/// is scaled to fit what remains. Annotations therefore never overlay
/// the object, at any aspect ratio or image size.
struct AnnotationLabels {
    title: String,
    width: String,
    height: String,
    scale_len: f64,
    scale: String,
}

fn annotation_labels(
    model: &Model,
    kind: ViewKind,
    options: &ViewsOptions,
    uppercase_unit: bool,
) -> AnnotationLabels {
    let (view_w, view_h) = view_extents(model, kind);
    let unit = options.units.target.symbol();
    let unit = if uppercase_unit {
        unit.to_uppercase()
    } else {
        unit.to_string()
    };
    let title = if kind == ViewKind::Section {
        format!(
            "SECTION AT {} {}",
            format_dimension(options.section.unwrap_or(0.0)),
            unit
        )
    } else {
        kind.title().to_string()
    };
    let scale_len = nice_scale_length(view_w / 3.0);
    AnnotationLabels {
        title,
        width: format!("{} {}", format_dimension(view_w), unit),
        height: format!("{} {}", format_dimension(view_h), unit),
        scale_len,
        scale: format!("{} {}", format_dimension(scale_len), unit),
    }
}

/// Layout of one PNG view. Margin bands are reserved first — title on
/// top, height dimension on the left, width dimension below the
/// object, scale bar in its own band under the width dimension — and
/// the object is scaled to fit the remaining area. The band
/// rectangles are kept so tests can assert no annotation geometry
/// enters the object rectangle.
#[allow(dead_code)] // band rectangles are asserted in tests
struct Layout {
    width: u32,
    height: u32,
    origin_x: f64,
    origin_y: f64, // pixel y of v = 0 (object bottom), y grows downward
    scale: f64,    // pixels per target unit
    font_scale: i32,
    tick: f64,
    object: Rect,
    title: Rect,
    width_dim: Option<Rect>,
    height_dim: Option<Rect>,
    scale_band: Option<Rect>,
    title_pos: (f64, f64),
    dim_y: f64,
    width_label_pos: (f64, f64),
    dim_x: f64,
    height_label_pos: (f64, f64),
    scale_label_pos: (f64, f64),
    /// Scale bar itself: `(x, y, w, h)` in pixels.
    scale_bar_px: (f64, f64, f64, f64),
}

fn layout(
    view_w: f64,
    view_h: f64,
    size: u32,
    dimensions: bool,
    labels: &AnnotationLabels,
) -> Layout {
    let size = size as f64;
    let font_scale = ((size / 512.0).round() as i32).clamp(1, 6);
    let fs = font_scale as f64;
    let text_h = 7.0 * fs;
    let pad = (size * 0.045).max(6.0);
    let edge = pad * 0.7;
    let gap = (3.0 * fs).max(pad * 0.35);
    let tick = (6.0 * fs).max(4.0);

    // Title band on top, always.
    let title_w = Canvas::text_width(&labels.title, font_scale) as f64;
    let title_y = pad * 0.55;
    let title_band = title_y + text_h + gap * 0.8;

    // Height-dimension band on the left, sized to the label so the
    // label sits wholly beside the object instead of spilling onto it.
    let (left_band, dim_x, height_label_x) = if dimensions {
        let label_w = Canvas::text_width(&labels.height, font_scale) as f64;
        let dim_x = edge + label_w + gap + tick / 2.0;
        (dim_x + tick / 2.0 + gap, dim_x, edge)
    } else {
        (pad, edge, edge)
    };
    let right_pad = edge;

    // Bottom bands: width dimension, then scale bar below it. Each
    // gets its own row so they cannot overlap each other either.
    let (bottom_band, dim_y_off, width_label_y_off, scale_label_y_off, bar_y_off, bar_h) =
        if dimensions {
            let dim_y_off = gap + tick / 2.0;
            let width_label_y_off = dim_y_off + tick / 2.0 + 2.0 * fs;
            let scale_label_y_off = width_label_y_off + text_h + gap * 0.8;
            let bar_y_off = scale_label_y_off + text_h + 2.0 * fs;
            let bar_h = (3.0 * fs).max(3.0);
            (
                bar_y_off + bar_h + edge,
                dim_y_off,
                width_label_y_off,
                scale_label_y_off,
                bar_y_off,
                bar_h,
            )
        } else {
            (pad, 0.0, 0.0, 0.0, 0.0, 0.0)
        };

    // The object fits what the bands leave. At very small sizes the
    // bands alone can exceed the requested size; the canvas then grows
    // rather than letting annotations overlay the object.
    let avail_w = (size - left_band - right_pad).max(16.0);
    let avail_h = (size - title_band - bottom_band).max(16.0);
    // Degenerate (flat) views still render: treat zero extent as a
    // sliver so the scale stays finite.
    let ew = view_w.max(1e-9);
    let eh = view_h.max(1e-9);
    let scale = (avail_w / ew).min(avail_h / eh);
    let plot_w = ew * scale;
    let plot_h = eh * scale;
    let object = Rect {
        x: left_band,
        y: title_band,
        w: plot_w,
        h: plot_h,
    };
    let origin_y = title_band + plot_h;

    let width_label_w = Canvas::text_width(&labels.width, font_scale) as f64;
    let width_label_x = if dimensions {
        (left_band + plot_w / 2.0 - width_label_w / 2.0).max(edge)
    } else {
        edge
    };
    let scale_label_w = Canvas::text_width(&labels.scale, font_scale) as f64;
    let bar_px = labels.scale_len * scale;

    let mut canvas_w = left_band + plot_w + right_pad;
    canvas_w = canvas_w.max(edge + title_w + right_pad);
    if dimensions {
        canvas_w = canvas_w.max(width_label_x + width_label_w + right_pad);
        canvas_w = canvas_w.max(left_band + scale_label_w.max(bar_px) + right_pad);
    }
    let width = canvas_w.ceil().max(32.0) as u32;
    let height = (title_band + plot_h + bottom_band).ceil().max(32.0) as u32;

    let height_label_y = origin_y - plot_h / 2.0 - text_h / 2.0;
    let (width_dim, height_dim, scale_band) = if dimensions {
        let width_x = left_band.min(width_label_x);
        let width_dim = Rect {
            x: width_x,
            y: origin_y + 2.0,
            w: (left_band + plot_w).max(width_label_x + width_label_w) - width_x,
            h: origin_y + width_label_y_off + text_h - (origin_y + 2.0),
        };
        let height_y = title_band.min(height_label_y);
        let height_dim = Rect {
            x: height_label_x,
            y: height_y,
            w: dim_x + tick / 2.0 - height_label_x,
            h: origin_y.max(height_label_y + text_h) - height_y,
        };
        let scale_band = Rect {
            x: left_band,
            y: origin_y + scale_label_y_off,
            w: scale_label_w.max(bar_px),
            h: bar_y_off + bar_h - scale_label_y_off,
        };
        (Some(width_dim), Some(height_dim), Some(scale_band))
    } else {
        (None, None, None)
    };

    Layout {
        width,
        height,
        origin_x: left_band,
        origin_y,
        scale,
        font_scale,
        tick,
        object,
        title: Rect {
            x: edge,
            y: title_y,
            w: title_w,
            h: text_h,
        },
        width_dim,
        height_dim,
        scale_band,
        title_pos: (edge, title_y),
        dim_y: origin_y + dim_y_off,
        width_label_pos: (width_label_x, origin_y + width_label_y_off),
        dim_x,
        height_label_pos: (height_label_x, height_label_y),
        scale_label_pos: (left_band, origin_y + scale_label_y_off),
        scale_bar_px: (left_band, origin_y + bar_y_off, bar_px, bar_h),
    }
}

impl Layout {
    fn px(&self, u: f64, v: f64) -> (f32, f32) {
        (
            (self.origin_x + u * self.scale) as f32,
            (self.origin_y - v * self.scale) as f32,
        )
    }
}

/// Shade a face with no vertex/face color: slate-to-orange ramp by how
/// squarely the face meets the viewer, so form reads without texture.
fn flat_shade(normal: [f64; 3], view_dir: [f64; 3]) -> Rgb {
    let len = (normal[0] * normal[0] + normal[1] * normal[1] + normal[2] * normal[2]).sqrt();
    if len == 0.0 {
        return [148, 163, 184];
    }
    let facing = (dot(normal, view_dir) / len).abs().clamp(0.0, 1.0);
    // Light from upper-left of the sheet adds modelling.
    let light = [view_dir[0] - 0.4, view_dir[1] + 0.3, view_dir[2] + 0.6];
    let llen = (light[0] * light[0] + light[1] * light[1] + light[2] * light[2]).sqrt();
    let lit = (dot(normal, light) / (len * llen)).abs().clamp(0.0, 1.0);
    let t = 0.25 + 0.75 * (0.55 * facing + 0.45 * lit);
    let base = [100.0, 116.0, 139.0]; // slate
    let hot = [249.0, 115.0, 22.0]; // forge orange
    let mix = (t - 0.72).max(0.0) / 0.28 * 0.35;
    [
        ((base[0] * t) * (1.0 - mix) + hot[0] * mix).clamp(0.0, 255.0) as u8,
        ((base[1] * t) * (1.0 - mix) + hot[1] * mix).clamp(0.0, 255.0) as u8,
        ((base[2] * t) * (1.0 - mix) + hot[2] * mix).clamp(0.0, 255.0) as u8,
    ]
}

/// Unit vector from the model toward the viewer, aligned coordinates.
fn viewer_dir(kind: ViewKind) -> [f64; 3] {
    let (_, _, _, _, na, ns) = kind.axes();
    let mut dir = [0.0; 3];
    dir[na] = ns as f64;
    dir
}

fn render_png(model: &Model, kind: ViewKind, options: &ViewsOptions, size: u32) -> Vec<u8> {
    let (view_w, view_h) = view_extents(model, kind);
    let labels = annotation_labels(model, kind, options, true);
    let lay = layout(view_w, view_h, size, options.dimensions, &labels);
    let mut canvas = Canvas::new(lay.width, lay.height, BACKGROUND);
    let dir = viewer_dir(kind);

    if kind == ViewKind::Section {
        let height = options.section.unwrap_or(0.0);
        let (segments, points) = section_geometry(model, height);
        let brush = if size >= 1024 { 1 } else { 0 };
        for seg in &segments {
            let (x0, y0) = lay.px(seg[0].0, seg[0].1);
            let (x1, y1) = lay.px(seg[1].0, seg[1].1);
            canvas.line(x0 as i32, y0 as i32, x1 as i32, y1 as i32, brush, INK);
        }
        for &(x, y) in &points {
            let (px, py) = lay.px(x, y);
            canvas.splat(px as i32, py as i32, brush, 0.0, INK);
        }
        // Faint plan outline so an empty section still shows the
        // footprint it was cut from.
        let (x0, y0) = lay.px(0.0, 0.0);
        let (x1, y1) = lay.px(view_w, view_h);
        let faint = [203, 213, 225];
        canvas.line(x0 as i32, y0 as i32, x1 as i32, y0 as i32, 0, faint);
        canvas.line(x1 as i32, y0 as i32, x1 as i32, y1 as i32, 0, faint);
        canvas.line(x1 as i32, y1 as i32, x0 as i32, y1 as i32, 0, faint);
        canvas.line(x0 as i32, y1 as i32, x0 as i32, y0 as i32, 0, faint);
    } else if model.is_mesh {
        for (i, face) in model.faces.iter().enumerate() {
            let normal = face_normal(model, *face);
            let face_color = unpack_color(model.face_colors[i]);
            let shade = flat_shade(normal, dir);
            let mut pts = [(0.0f32, 0.0f32, 0.0f32, shade); 3];
            for (k, &index) in face.iter().enumerate() {
                let p = model.positions[index as usize];
                let (u, v, near) = project(model, kind, p);
                let (px, py) = lay.px(u, v);
                let color = face_color
                    .or_else(|| unpack_color(model.colors[index as usize]))
                    .unwrap_or(shade);
                pts[k] = (px, py, near as f32, color);
            }
            canvas.triangle(pts);
        }
    } else {
        // Splat radius from density: sparse clouds get visible dots,
        // dense clouds single pixels.
        let radius = if model.positions.len() < 20_000 && size >= 1024 {
            1
        } else {
            0
        };
        // Depth range for shading uncolored points.
        let (_, _, _, _, na, _) = kind.axes();
        let depth_extent = model.extents[na].max(1e-9);
        for (i, p) in model.positions.iter().enumerate() {
            let (u, v, near) = project(model, kind, *p);
            let (px, py) = lay.px(u, v);
            let color = unpack_color(model.colors[i]).unwrap_or_else(|| {
                let t = 0.35 + 0.65 * ((near / depth_extent) + 0.5).clamp(0.0, 1.0);
                [
                    (71.0 * t + 60.0) as u8,
                    (85.0 * t + 60.0) as u8,
                    (105.0 * t + 70.0) as u8,
                ]
            });
            canvas.splat(px as i32, py as i32, radius, near as f32, color);
        }
    }

    annotate_png(&mut canvas, &lay, &labels, options.dimensions);
    canvas.to_png()
}

/// Title, dimension lines, and scale bar, drawn only inside the
/// margin bands [`layout`] reserved — never over the object.
fn annotate_png(canvas: &mut Canvas, lay: &Layout, labels: &AnnotationLabels, dimensions: bool) {
    let fs = lay.font_scale;
    canvas.text(
        lay.title_pos.0 as i32,
        lay.title_pos.1 as i32,
        fs,
        INK,
        &labels.title,
    );
    if !dimensions {
        return;
    }
    let x0 = lay.object.x as i32;
    let x1 = lay.object.right() as i32;
    let y_bottom = lay.origin_y as i32;
    let y_top = lay.object.y as i32;
    let tick = lay.tick as i32;

    // Horizontal dimension in the band below the object.
    let dim_y = lay.dim_y as i32;
    canvas.line(x0, dim_y, x1, dim_y, 0, INK);
    canvas.line(x0, dim_y - tick / 2, x0, dim_y + tick / 2, 0, INK);
    canvas.line(x1, dim_y - tick / 2, x1, dim_y + tick / 2, 0, INK);
    // Extension lines from below the geometry corners to the
    // dimension line; they start under the object, not on it.
    canvas.line(x0, y_bottom + 2, x0, dim_y + tick / 2, 0, INK);
    canvas.line(x1, y_bottom + 2, x1, dim_y + tick / 2, 0, INK);
    canvas.text(
        lay.width_label_pos.0 as i32,
        lay.width_label_pos.1 as i32,
        fs,
        INK,
        &labels.width,
    );

    // Vertical dimension in the band left of the object; the label
    // sits wholly in that band, vertically centred on the object.
    let dim_x = lay.dim_x as i32;
    canvas.line(dim_x, y_top, dim_x, y_bottom, 0, INK);
    canvas.line(dim_x - tick / 2, y_top, dim_x + tick / 2, y_top, 0, INK);
    canvas.line(
        dim_x - tick / 2,
        y_bottom,
        dim_x + tick / 2,
        y_bottom,
        0,
        INK,
    );
    canvas.line(dim_x - tick / 2, y_top, x0 - 2, y_top, 0, INK);
    canvas.line(dim_x - tick / 2, y_bottom, x0 - 2, y_bottom, 0, INK);
    canvas.text(
        lay.height_label_pos.0 as i32,
        lay.height_label_pos.1 as i32,
        fs,
        INK,
        &labels.height,
    );

    // Scale bar in its own bottom band, under the width dimension:
    // round length, alternating ink/accent halves, label above it.
    canvas.text(
        lay.scale_label_pos.0 as i32,
        lay.scale_label_pos.1 as i32,
        fs,
        INK,
        &labels.scale,
    );
    let (bar_x, bar_y, bar_w, bar_h) = lay.scale_bar_px;
    let (bar_x, bar_y, bar_w, bar_h) = (bar_x as i32, bar_y as i32, bar_w as i32, bar_h as i32);
    if bar_w >= 2 {
        canvas.fill_rect(bar_x, bar_y, bar_w / 2, bar_h, INK);
        canvas.fill_rect(bar_x + bar_w / 2, bar_y, bar_w - bar_w / 2, bar_h, ACCENT);
    } else if bar_w == 1 {
        canvas.fill_rect(bar_x, bar_y, 1, bar_h, INK);
    }
}

// ---------------------------------------------------------------------------
// DXF linework.
// ---------------------------------------------------------------------------

const LAYER_GEOMETRY: &str = "GEOMETRY";
const LAYER_DIMENSIONS: &str = "DIMENSIONS";
const LAYER_TEXT: &str = "TEXT";

/// Visible edges of the mesh from this view direction, as projected
/// `(u, v)` segment pairs.
///
/// Honest approximation (documented in the README): an edge is drawn
/// when it is a boundary edge, a silhouette edge (adjacent faces face
/// opposite ways relative to the viewer), or a crease sharper than
/// ~30° on a viewer-facing surface. This is visible-edge linework, not
/// full hidden-line removal — an edge behind the model but on a
/// front-facing surface (e.g. the far side of a concave notch) can
/// still appear. True HLR needs a depth-buffered edge pass; the PNG
/// render is the exact-visibility reference.
fn visible_edges(model: &Model, kind: ViewKind) -> Vec<[(f64, f64); 2]> {
    struct EdgeInfo {
        faces: u32,
        /// First adjacent face normal.
        normal_a: [f64; 3],
        /// Second adjacent face normal (zero when boundary).
        normal_b: [f64; 3],
    }
    let mut edges: HashMap<(u32, u32), EdgeInfo> = HashMap::new();
    for face in &model.faces {
        let normal = face_normal(model, *face);
        for i in 0..3 {
            let (a, b) = (face[i], face[(i + 1) % 3]);
            let key = if a < b { (a, b) } else { (b, a) };
            let entry = edges.entry(key).or_insert(EdgeInfo {
                faces: 0,
                normal_a: normal,
                normal_b: [0.0; 3],
            });
            entry.faces += 1;
            if entry.faces == 2 {
                entry.normal_b = normal;
            }
        }
    }
    let dir = viewer_dir(kind);
    let facing = |n: [f64; 3]| -> f64 {
        let len = (n[0] * n[0] + n[1] * n[1] + n[2] * n[2]).sqrt();
        if len == 0.0 {
            0.0
        } else {
            dot(n, dir) / len
        }
    };
    // Deterministic output order (HashMap iteration is not): sort by
    // endpoint indices. Same input ⇒ byte-identical DXF.
    let mut keys: Vec<(u32, u32)> = edges.keys().copied().collect();
    keys.sort_unstable();
    let mut segments = Vec::new();
    for key in keys {
        let info = &edges[&key];
        let fa = facing(info.normal_a);
        let visible = if info.faces == 1 {
            true // boundary edge
        } else {
            let fb = facing(info.normal_b);
            let silhouette = (fa > 0.0) != (fb > 0.0);
            // Crease: angle between normals > ~30 degrees.
            let la =
                (info.normal_a[0].powi(2) + info.normal_a[1].powi(2) + info.normal_a[2].powi(2))
                    .sqrt();
            let lb =
                (info.normal_b[0].powi(2) + info.normal_b[1].powi(2) + info.normal_b[2].powi(2))
                    .sqrt();
            let crease =
                la > 0.0 && lb > 0.0 && dot(info.normal_a, info.normal_b) / (la * lb) < 0.866;
            silhouette || (crease && (fa > 0.0 || fb > 0.0))
        };
        if visible {
            let pa = model.positions[key.0 as usize];
            let pb = model.positions[key.1 as usize];
            let (ua, va, _) = project(model, kind, pa);
            let (ub, vb, _) = project(model, kind, pb);
            // Skip edges that project to a point (end-on).
            if (ua - ub).abs() > 1e-12 || (va - vb).abs() > 1e-12 {
                segments.push([(ua, va), (ub, vb)]);
            }
        }
    }
    segments
}

/// Estimated rendered width of DXF text at `height`. The Standard
/// font's advance is roughly 0.7×height per character; 0.75 leaves
/// margin so placed labels clear the geometry even if a reader's
/// font runs slightly wider.
fn dxf_text_width(text: &str, height: f64) -> f64 {
    text.chars().count() as f64 * 0.75 * height
}

/// DXF annotation layout in drawing units (y up, object occupying
/// `[0, view_w] × [0, view_h]`). Like the PNG layout, margin bands
/// are reserved around the object — title above, height dimension
/// left, width dimension below, scale bar in its own band under the
/// width dimension — sized to the actual label text, so no annotation
/// geometry enters the object rectangle. Band rectangles are kept
/// for tests.
#[allow(dead_code)] // band rectangles are asserted in tests
struct DxfLayout {
    gap: f64,
    text_h: f64,
    tick: f64,
    object: Rect,
    title: Rect,
    width_dim: Option<Rect>,
    height_dim: Option<Rect>,
    scale_band: Option<Rect>,
    ext_min: [f64; 3],
    ext_max: [f64; 3],
    title_pos: (f64, f64),
    dim_y: f64,
    width_label_center: (f64, f64),
    dim_x: f64,
    height_label_center: (f64, f64),
    bar_y: f64,
    scale_label_center: (f64, f64),
}

fn dxf_layout(view_w: f64, view_h: f64, dimensions: bool, labels: &AnnotationLabels) -> DxfLayout {
    // Annotation offset: 6% of the larger extent, at least a hair, so
    // dimension lines sit clear of the geometry at any scale.
    let gap = (view_w.max(view_h) * 0.06).max(1e-9);
    let text_h = (view_w.max(view_h) * 0.028).max(1e-9);
    let tick = gap * 0.35;
    let object = Rect {
        x: 0.0,
        y: 0.0,
        w: view_w,
        h: view_h,
    };

    // Title above the geometry (baseline anchor, text rises from it).
    let title_h = text_h * 1.4;
    let title_pos = (0.0, view_h + gap * 0.7);
    let title = Rect {
        x: title_pos.0,
        y: title_pos.1,
        w: dxf_text_width(&labels.title, title_h),
        h: title_h,
    };

    let (
        width_dim,
        height_dim,
        scale_band,
        dim_y,
        width_label_center,
        dim_x,
        height_label_center,
        bar_y,
        scale_label_center,
    ) = if dimensions {
        // Width dimension below; label centred under its line.
        let dim_y = -gap;
        let width_label_center = (view_w / 2.0, dim_y - gap * 0.75);
        let width_label_w = dxf_text_width(&labels.width, text_h);
        let width_x = 0.0f64.min(width_label_center.0 - width_label_w / 2.0);
        let width_dim = Rect {
            x: width_x,
            y: width_label_center.1 - text_h / 2.0,
            w: view_w.max(width_label_center.0 + width_label_w / 2.0) - width_x,
            // Extension lines reach up to -gap*0.25, still below 0.
            h: -gap * 0.25 - (width_label_center.1 - text_h / 2.0),
        };

        // Scale bar in its own band under the width dimension.
        let bar_y = width_dim.y - gap * 0.55;
        let scale_label_center = (labels.scale_len / 2.0, bar_y - gap * 0.7);
        let scale_label_w = dxf_text_width(&labels.scale, text_h);
        let scale_x = 0.0f64.min(scale_label_center.0 - scale_label_w / 2.0);
        let scale_y = scale_label_center.1 - text_h / 2.0;
        let scale_band = Rect {
            x: scale_x,
            y: scale_y,
            w: labels
                .scale_len
                .max(scale_label_center.0 + scale_label_w / 2.0)
                - scale_x,
            h: bar_y + tick / 2.0 - scale_y,
        };

        // Height dimension left; label wholly left of its line,
        // however long the label is.
        let dim_x = -gap;
        let height_label_w = dxf_text_width(&labels.height, text_h);
        let height_label_center = (
            dim_x - tick / 2.0 - gap * 0.35 - height_label_w / 2.0,
            view_h / 2.0,
        );
        let height_x = height_label_center.0 - height_label_w / 2.0;
        let height_y = 0.0f64.min(height_label_center.1 - text_h / 2.0);
        let height_dim = Rect {
            x: height_x,
            y: height_y,
            // Extension lines reach right to -gap*0.25, still < 0.
            w: -gap * 0.25 - height_x,
            h: view_h.max(height_label_center.1 + text_h / 2.0) - height_y,
        };

        (
            Some(width_dim),
            Some(height_dim),
            Some(scale_band),
            dim_y,
            width_label_center,
            dim_x,
            height_label_center,
            bar_y,
            scale_label_center,
        )
    } else {
        (
            None,
            None,
            None,
            0.0,
            (0.0, 0.0),
            0.0,
            (0.0, 0.0),
            0.0,
            (0.0, 0.0),
        )
    };

    // Drawing extents cover geometry plus every annotation band.
    let mut min_x = 0.0f64.min(title.x);
    let mut min_y = 0.0f64;
    let mut max_x = view_w.max(title.right());
    let mut max_y = title.far_y();
    for band in [width_dim, height_dim, scale_band].into_iter().flatten() {
        min_x = min_x.min(band.x);
        min_y = min_y.min(band.y);
        max_x = max_x.max(band.right());
        max_y = max_y.max(band.far_y());
    }

    DxfLayout {
        gap,
        text_h,
        tick,
        object,
        title,
        width_dim,
        height_dim,
        scale_band,
        ext_min: [min_x - gap * 0.3, min_y - gap * 0.3, 0.0],
        ext_max: [max_x + gap * 0.3, max_y + gap * 0.3, 0.0],
        title_pos,
        dim_y,
        width_label_center,
        dim_x,
        height_label_center,
        bar_y,
        scale_label_center,
    }
}

fn render_dxf(model: &Model, kind: ViewKind, options: &ViewsOptions) -> Result<Vec<u8>> {
    let (view_w, view_h) = view_extents(model, kind);
    let unit = options.units.target;
    let labels = annotation_labels(model, kind, options, false);
    let plan = dxf_layout(view_w, view_h, options.dimensions, &labels);

    // Complete DXF skeleton (same writer as conversion), framed on the
    // layout extents — geometry plus annotation bands — so the view
    // opens filling the AutoCAD viewport.
    let mut out = CountingWriter::new(Cursor::new(Vec::new()), 0);
    let write = |out: &mut CountingWriter<Cursor<Vec<u8>>>| -> std::io::Result<()> {
        let mut state = dxf::write_header_with_layers(
            out,
            unit,
            Some((plan.ext_min, plan.ext_max)),
            &[(LAYER_GEOMETRY, 7), (LAYER_DIMENSIONS, 1), (LAYER_TEXT, 7)],
        )?;
        // Title in the band above the geometry.
        dxf::write_text(
            out,
            &mut state,
            [plan.title_pos.0, plan.title_pos.1, 0.0],
            plan.text_h * 1.4,
            &labels.title,
            TextAlign::Left,
            LAYER_TEXT,
        )?;

        if kind == ViewKind::Section {
            let (segments, points) = section_geometry(model, options.section.unwrap_or(0.0));
            for seg in &segments {
                dxf::write_line(
                    out,
                    &mut state,
                    [seg[0].0, seg[0].1, 0.0],
                    [seg[1].0, seg[1].1, 0.0],
                    Some(ACCENT),
                    LAYER_GEOMETRY,
                )?;
            }
            for &(x, y) in &points {
                dxf::write_point_on_layer(out, &mut state, [x, y, 0.0], None, LAYER_GEOMETRY)?;
            }
        } else if model.is_mesh {
            for seg in visible_edges(model, kind) {
                dxf::write_line(
                    out,
                    &mut state,
                    [seg[0].0, seg[0].1, 0.0],
                    [seg[1].0, seg[1].1, 0.0],
                    None,
                    LAYER_GEOMETRY,
                )?;
            }
        } else {
            for (i, p) in model.positions.iter().enumerate() {
                let (u, v, _) = project(model, kind, *p);
                dxf::write_point_on_layer(
                    out,
                    &mut state,
                    [u, v, 0.0],
                    unpack_color(model.colors[i]),
                    LAYER_GEOMETRY,
                )?;
            }
        }

        if options.dimensions {
            annotate_dxf(out, &mut state, view_w, view_h, &plan, &labels)?;
        }
        dxf::write_footer(out, &state)
    };
    write(&mut out).map_err(|e| output_io_error("view DXF in memory", &e))?;
    Ok(out.into_inner().into_inner())
}

/// Dimension lines, labels, and scale bar as DXF geometry at true
/// scale (so they measure correctly in AutoCAD too), placed only in
/// the margin bands [`dxf_layout`] reserved around the object.
fn annotate_dxf<W: Write>(
    out: &mut W,
    state: &mut dxf::DxfState,
    view_w: f64,
    view_h: f64,
    plan: &DxfLayout,
    labels: &AnnotationLabels,
) -> std::io::Result<()> {
    let gap = plan.gap;
    let tick = plan.tick;
    macro_rules! line {
        ($a:expr, $b:expr) => {
            dxf::write_line(
                out,
                state,
                [$a.0, $a.1, 0.0],
                [$b.0, $b.1, 0.0],
                None,
                LAYER_DIMENSIONS,
            )
        };
    }
    // Horizontal dimension in the band below the object.
    let dim_y = plan.dim_y;
    line!((0.0, dim_y), (view_w, dim_y))?;
    line!((0.0, dim_y - tick / 2.0), (0.0, dim_y + tick / 2.0))?;
    line!((view_w, dim_y - tick / 2.0), (view_w, dim_y + tick / 2.0))?;
    line!((0.0, -gap * 0.25), (0.0, dim_y - tick / 2.0))?;
    line!((view_w, -gap * 0.25), (view_w, dim_y - tick / 2.0))?;
    dxf::write_text(
        out,
        state,
        [plan.width_label_center.0, plan.width_label_center.1, 0.0],
        plan.text_h,
        &labels.width,
        TextAlign::Center,
        LAYER_TEXT,
    )?;
    // Vertical dimension in the band left of the object.
    let dim_x = plan.dim_x;
    line!((dim_x, 0.0), (dim_x, view_h))?;
    line!((dim_x - tick / 2.0, 0.0), (dim_x + tick / 2.0, 0.0))?;
    line!((dim_x - tick / 2.0, view_h), (dim_x + tick / 2.0, view_h))?;
    line!((-gap * 0.25, 0.0), (dim_x - tick / 2.0, 0.0))?;
    line!((-gap * 0.25, view_h), (dim_x - tick / 2.0, view_h))?;
    dxf::write_text(
        out,
        state,
        [plan.height_label_center.0, plan.height_label_center.1, 0.0],
        plan.text_h,
        &labels.height,
        TextAlign::Center,
        LAYER_TEXT,
    )?;
    // Scale bar in its own band under the width dimension.
    let bar_len = labels.scale_len;
    let bar_y = plan.bar_y;
    line!((0.0, bar_y), (bar_len, bar_y))?;
    line!((0.0, bar_y - tick / 2.0), (0.0, bar_y + tick / 2.0))?;
    line!(
        (bar_len / 2.0, bar_y - tick / 2.0),
        (bar_len / 2.0, bar_y + tick / 2.0)
    )?;
    line!((bar_len, bar_y - tick / 2.0), (bar_len, bar_y + tick / 2.0))?;
    dxf::write_text(
        out,
        state,
        [plan.scale_label_center.0, plan.scale_label_center.1, 0.0],
        plan.text_h,
        &labels.scale,
        TextAlign::Center,
        LAYER_TEXT,
    )?;
    Ok(())
}

// ---------------------------------------------------------------------------
// Entry points.
// ---------------------------------------------------------------------------

/// Wall-clock timer (wasm32 has no clock; see convert.rs).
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

fn generate<R: Read + Seek>(
    reader: &mut PlyReader<R>,
    base_name: &str,
    options: &ViewsOptions,
    sink: &mut dyn ProgressSink,
) -> Result<(Vec<ViewOutput>, ViewsSummary)> {
    options.validate()?;
    let timer = Timer::start();
    let model = load_model(reader, options, sink)?;

    if let Some(height) = options.section {
        if height > model.extents[2] {
            return Err(PlyError::invalid_option(format!(
                "--section {} {} is above the top of the model: the aligned height \
                 is {} {}. Give a cut height between 0 and {} (measured from the \
                 model's bottom), e.g. --section {}.",
                format_dimension(height),
                options.units.target.symbol(),
                format_dimension(model.extents[2]),
                options.units.target.symbol(),
                format_dimension(model.extents[2]),
                format_dimension(model.extents[2] / 4.0)
            )));
        }
    }

    let views = options.all_views();
    let total = views.len() as u64;
    let mut outputs = Vec::new();
    let mut previews = Vec::new();
    let mut output_bytes = 0u64;
    let mut notes = model.notes.clone();
    for (index, kind) in views.iter().enumerate() {
        if sink.cancelled() {
            return Err(PlyError::new(
                ErrorKind::Cancelled,
                "Views generation cancelled. Files already written are complete \
                 views; run again to regenerate the full set."
                    .to_string(),
            ));
        }
        let png = if options.png {
            Some(render_png(&model, *kind, options, options.size))
        } else {
            None
        };
        let dxf = if options.dxf {
            Some(render_dxf(&model, *kind, options)?)
        } else {
            None
        };
        if options.previews {
            previews.push((
                kind.name().to_string(),
                render_png(&model, *kind, options, options.size.min(512)),
            ));
        }
        output_bytes += png.as_ref().map(|p| p.len() as u64).unwrap_or(0)
            + dxf.as_ref().map(|d| d.len() as u64).unwrap_or(0);
        if *kind == ViewKind::Section {
            let (segments, points) = section_geometry(&model, options.section.unwrap_or(0.0));
            if segments.is_empty() && points.is_empty() {
                notes.push(format!(
                    "Section cut at {} {} intersects no geometry (the model may be \
                     hollow or open at that height), so the section view shows only \
                     the footprint outline.",
                    format_dimension(options.section.unwrap_or(0.0)),
                    options.units.target.symbol()
                ));
            }
        }
        outputs.push(ViewOutput {
            kind: *kind,
            stem: format!("{base_name}_{}", kind.name()),
            png,
            dxf,
        });
        sink.progress(&Progress {
            stage: Stage::RenderingViews,
            done: index as u64 + 1,
            total,
            output_bytes,
            resumed: false,
        });
    }

    let summary = ViewsSummary {
        mode_used: if model.is_mesh {
            Mode::Mesh
        } else {
            Mode::Point
        },
        vertices_in: model.vertices_in,
        faces_in: model.faces_in,
        vertices_used: model.positions.len() as u64,
        faces_used: model.faces.len() as u64,
        dimensions: model.extents,
        files: Vec::new(),
        output_bytes,
        previews,
        notes,
        elapsed_secs: timer.elapsed_secs(),
    };
    Ok((outputs, summary))
}

/// Generate views from PLY bytes (web version). `base_name` names the
/// outputs (`house` → `house_front.png`, ...).
pub fn generate_views_bytes(
    bytes: &[u8],
    label: &str,
    base_name: &str,
    options: &ViewsOptions,
    sink: &mut dyn ProgressSink,
) -> Result<(Vec<ViewOutput>, ViewsSummary)> {
    let mut reader = PlyReader::open(Source::new(Cursor::new(bytes), format!("\"{label}\"")))?;
    generate(&mut reader, base_name, options, sink)
}

/// Generate views from a PLY file and write them into `output_dir`
/// (created if missing) as `<base>_<view>.png/.dxf`. Each file is
/// written to a `.partial` name and renamed into place, so an
/// interrupted run never leaves a truncated view that looks finished.
pub fn generate_views_file(
    input: &Path,
    output_dir: &Path,
    options: &ViewsOptions,
    sink: &mut dyn ProgressSink,
) -> Result<ViewsSummary> {
    let base_name = input
        .file_stem()
        .map(|s| s.to_string_lossy().into_owned())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "scanforge".to_string());
    let file =
        File::open(input).map_err(|e| input_io_error(&format!("\"{}\"", input.display()), &e))?;
    let mut reader = PlyReader::open(Source::new(file, format!("\"{}\"", input.display())))?;
    let (outputs, mut summary) = generate(&mut reader, &base_name, options, sink)?;

    std::fs::create_dir_all(output_dir)
        .map_err(|e| output_io_error(&format!("output folder \"{}\"", output_dir.display()), &e))?;
    let mut written = Vec::new();
    for output in &outputs {
        if let Some(png) = &output.png {
            written.push(write_atomic(
                output_dir,
                &format!("{}.png", output.stem),
                png,
            )?);
        }
        if let Some(dxf) = &output.dxf {
            written.push(write_atomic(
                output_dir,
                &format!("{}.dxf", output.stem),
                dxf,
            )?);
        }
    }
    summary.files = written;
    Ok(summary)
}

/// Write `bytes` to `dir/name` via a `.partial` sibling + rename.
fn write_atomic(dir: &Path, name: &str, bytes: &[u8]) -> Result<PathBuf> {
    let final_path = dir.join(name);
    let partial_path = dir.join(format!("{name}.partial"));
    {
        let file = File::create(&partial_path)
            .map_err(|e| output_io_error(&format!("\"{}\"", partial_path.display()), &e))?;
        let mut writer = BufWriter::new(file);
        writer
            .write_all(bytes)
            .and_then(|_| writer.flush())
            .map_err(|e| output_io_error(&format!("\"{}\"", partial_path.display()), &e))?;
    }
    std::fs::rename(&partial_path, &final_path).map_err(|e| {
        let _ = std::fs::remove_file(&partial_path);
        output_io_error(&format!("\"{}\"", final_path.display()), &e)
    })?;
    Ok(final_path)
}

/// Bundle view outputs into one ZIP archive (stored entries; PNGs are
/// already compressed). The web version downloads this single file
/// instead of asking the browser for a dozen downloads.
pub fn bundle_zip(outputs: &[ViewOutput]) -> Vec<u8> {
    let mut zip = Vec::new();
    let mut central = Vec::new();
    let mut entries = 0u32;
    for output in outputs {
        let mut add = |name: &str, data: &[u8]| {
            let offset = zip.len() as u32;
            let crc = crate::image::crc32(data);
            // Local file header.
            zip.extend_from_slice(&0x0403_4B50u32.to_le_bytes());
            zip.extend_from_slice(&20u16.to_le_bytes()); // version needed
            zip.extend_from_slice(&0u16.to_le_bytes()); // flags
            zip.extend_from_slice(&0u16.to_le_bytes()); // stored
            zip.extend_from_slice(&0u16.to_le_bytes()); // time
            zip.extend_from_slice(&0x21u16.to_le_bytes()); // date 1980-01-01
            zip.extend_from_slice(&crc.to_le_bytes());
            zip.extend_from_slice(&(data.len() as u32).to_le_bytes());
            zip.extend_from_slice(&(data.len() as u32).to_le_bytes());
            zip.extend_from_slice(&(name.len() as u16).to_le_bytes());
            zip.extend_from_slice(&0u16.to_le_bytes()); // extra len
            zip.extend_from_slice(name.as_bytes());
            zip.extend_from_slice(data);
            // Central directory entry.
            central.extend_from_slice(&0x0201_4B50u32.to_le_bytes());
            central.extend_from_slice(&20u16.to_le_bytes()); // version made by
            central.extend_from_slice(&20u16.to_le_bytes()); // version needed
            central.extend_from_slice(&0u16.to_le_bytes());
            central.extend_from_slice(&0u16.to_le_bytes());
            central.extend_from_slice(&0u16.to_le_bytes());
            central.extend_from_slice(&0x21u16.to_le_bytes());
            central.extend_from_slice(&crc.to_le_bytes());
            central.extend_from_slice(&(data.len() as u32).to_le_bytes());
            central.extend_from_slice(&(data.len() as u32).to_le_bytes());
            central.extend_from_slice(&(name.len() as u16).to_le_bytes());
            central.extend_from_slice(&0u16.to_le_bytes()); // extra
            central.extend_from_slice(&0u16.to_le_bytes()); // comment
            central.extend_from_slice(&0u16.to_le_bytes()); // disk
            central.extend_from_slice(&0u16.to_le_bytes()); // internal attrs
            central.extend_from_slice(&0u32.to_le_bytes()); // external attrs
            central.extend_from_slice(&offset.to_le_bytes());
            central.extend_from_slice(name.as_bytes());
            entries += 1;
        };
        if let Some(png) = &output.png {
            add(&format!("{}.png", output.stem), png);
        }
        if let Some(dxf) = &output.dxf {
            add(&format!("{}.dxf", output.stem), dxf);
        }
    }
    let central_offset = zip.len() as u32;
    zip.extend_from_slice(&central);
    zip.extend_from_slice(&0x0605_4B50u32.to_le_bytes());
    zip.extend_from_slice(&0u16.to_le_bytes());
    zip.extend_from_slice(&0u16.to_le_bytes());
    zip.extend_from_slice(&(entries as u16).to_le_bytes());
    zip.extend_from_slice(&(entries as u16).to_le_bytes());
    zip.extend_from_slice(&(central.len() as u32).to_le_bytes());
    zip.extend_from_slice(&central_offset.to_le_bytes());
    zip.extend_from_slice(&0u16.to_le_bytes());
    zip
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn jacobi_recovers_known_eigenvectors() {
        // Diagonal matrix: eigenvalues are the diagonal.
        let (values, _) = jacobi_eigen([[3.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 2.0]]);
        let mut sorted = values;
        sorted.sort_by(|a, b| a.partial_cmp(b).unwrap());
        assert!((sorted[0] - 1.0).abs() < 1e-12);
        assert!((sorted[2] - 3.0).abs() < 1e-12);
        // Rotated: covariance of points stretched along (1,1,0)/√2.
        let m = [[2.0, 2.0, 0.0], [2.0, 2.0, 0.0], [0.0, 0.0, 0.5]];
        let (values, vectors) = jacobi_eigen(m);
        let top = (0..3)
            .max_by(|&a, &b| values[a].partial_cmp(&values[b]).unwrap())
            .unwrap();
        assert!((values[top] - 4.0).abs() < 1e-9);
        let v = vectors[top];
        assert!((v[0].abs() - std::f64::consts::FRAC_1_SQRT_2).abs() < 1e-9);
        assert!((v[1].abs() - std::f64::consts::FRAC_1_SQRT_2).abs() < 1e-9);
    }

    #[test]
    fn nice_scale_lengths_are_round() {
        assert_eq!(nice_scale_length(14.2), 10.0);
        assert_eq!(nice_scale_length(6.0), 5.0);
        assert_eq!(nice_scale_length(0.23), 0.2);
        assert_eq!(nice_scale_length(0.09), 0.05);
    }

    fn test_labels(view_w: f64, view_h: f64, title: &str) -> AnnotationLabels {
        let scale_len = nice_scale_length(view_w / 3.0);
        AnnotationLabels {
            title: title.to_string(),
            width: format!("{} FT", format_dimension(view_w)),
            height: format!("{} FT", format_dimension(view_h)),
            scale_len,
            scale: format!("{} FT", format_dimension(scale_len)),
        }
    }

    #[test]
    fn png_annotation_bands_never_overlay_object() {
        // House views, extreme aspects, flat/tall slivers, long labels.
        let aspects = [
            (39.37, 19.03),
            (26.25, 19.03),
            (39.37, 26.25),
            (1.0, 20.0),
            (20.0, 1.0),
            (0.01, 10.0),
            (10.0, 0.01),
            (1234.56, 789.01),
            (5.0, 5.0),
        ];
        for size in [64u32, 256, 512, 2048, 4096] {
            for (view_w, view_h) in aspects {
                for dimensions in [true, false] {
                    let labels = test_labels(view_w, view_h, "SECTION AT 4 FT");
                    let lay = layout(view_w, view_h, size, dimensions, &labels);
                    let ctx = format!("size {size} {view_w}x{view_h} dims {dimensions}");
                    assert!(
                        !lay.title.overlaps_interior(&lay.object),
                        "title overlays object: {ctx}"
                    );
                    assert!(
                        lay.title.far_y() <= lay.object.y,
                        "title band above object: {ctx}"
                    );
                    // Object and title stay on the canvas.
                    for rect in [lay.object, lay.title] {
                        assert!(rect.x >= 0.0 && rect.y >= 0.0, "{ctx}");
                        assert!(rect.right() <= lay.width as f64 + 0.5, "{ctx}");
                        assert!(rect.far_y() <= lay.height as f64 + 0.5, "{ctx}");
                    }
                    if dimensions {
                        let width = lay.width_dim.unwrap();
                        let height = lay.height_dim.unwrap();
                        let scale = lay.scale_band.unwrap();
                        for (name, band) in [("width", width), ("height", height), ("scale", scale)]
                        {
                            assert!(
                                !band.overlaps_interior(&lay.object),
                                "{name} band overlays object: {ctx}"
                            );
                            assert!(band.x >= 0.0 && band.y >= 0.0, "{name} off canvas: {ctx}");
                            assert!(
                                band.right() <= lay.width as f64 + 0.5,
                                "{name} off canvas right: {ctx}"
                            );
                            assert!(
                                band.far_y() <= lay.height as f64 + 0.5,
                                "{name} off canvas bottom: {ctx}"
                            );
                        }
                        // Bands are where the drawing convention puts
                        // them: height beside, width below, scale
                        // under the width dimension.
                        assert!(height.right() < lay.object.x, "height beside: {ctx}");
                        assert!(width.y > lay.object.far_y(), "width below: {ctx}");
                        assert!(scale.y >= width.far_y(), "scale under width: {ctx}");
                    } else {
                        assert!(lay.width_dim.is_none());
                        assert!(lay.height_dim.is_none());
                        assert!(lay.scale_band.is_none());
                    }
                }
            }
        }
    }

    #[test]
    fn dxf_annotation_bands_never_overlay_object() {
        // All six views + section of the house extents, plus extreme
        // aspects and long dimension labels.
        let extents = [39.37, 26.25, 19.03];
        let mut cases: Vec<(f64, f64, &str)> = ViewKind::SIX
            .iter()
            .chain([ViewKind::Section].iter())
            .map(|kind| {
                let (ua, _, va, _, _, _) = kind.axes();
                (extents[ua], extents[va], kind.title())
            })
            .collect();
        cases.extend([
            (1.0, 20.0, "LEFT"),
            (20.0, 1.0, "FRONT"),
            (0.01, 10.0, "LEFT"),
            (10.0, 0.01, "FRONT"),
            (1234.56, 789.01, "SECTION AT 400 FT"),
        ]);
        for (view_w, view_h, title) in cases {
            for dimensions in [true, false] {
                let mut labels = test_labels(view_w, view_h, title);
                labels.width = labels.width.to_lowercase();
                labels.height = labels.height.to_lowercase();
                labels.scale = labels.scale.to_lowercase();
                let plan = dxf_layout(view_w, view_h, dimensions, &labels);
                let ctx = format!("{title} {view_w}x{view_h} dims {dimensions}");
                assert!(
                    !plan.title.overlaps_interior(&plan.object),
                    "title overlays object: {ctx}"
                );
                assert!(plan.title.y > plan.object.far_y(), "title above: {ctx}");
                if dimensions {
                    let width = plan.width_dim.unwrap();
                    let height = plan.height_dim.unwrap();
                    let scale = plan.scale_band.unwrap();
                    for (name, band) in [("width", width), ("height", height), ("scale", scale)] {
                        assert!(
                            !band.overlaps_interior(&plan.object),
                            "{name} band overlays object: {ctx}"
                        );
                        // Drawing extents contain every band.
                        assert!(band.x >= plan.ext_min[0], "{name} extents: {ctx}");
                        assert!(band.y >= plan.ext_min[1], "{name} extents: {ctx}");
                        assert!(band.right() <= plan.ext_max[0], "{name} extents: {ctx}");
                        assert!(band.far_y() <= plan.ext_max[1], "{name} extents: {ctx}");
                    }
                    assert!(height.right() < plan.object.x, "height beside: {ctx}");
                    assert!(width.far_y() < plan.object.y, "width below: {ctx}");
                    assert!(scale.far_y() <= width.y, "scale under width: {ctx}");
                }
            }
        }
    }

    #[test]
    fn dimension_formatting_trims() {
        assert_eq!(format_dimension(42.60), "42.6");
        assert_eq!(format_dimension(4.0), "4");
        assert_eq!(format_dimension(0.126), "0.13");
    }
}
