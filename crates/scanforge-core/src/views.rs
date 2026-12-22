//! Six principal orthogonal views (front/back/left/right/top/bottom)
//! plus an optional section cut, from any hub input — PLY, OBJ+MTL,
//! E57, LAS, LAZ, or GLB, mesh or point cloud. PLY loads through the
//! streaming reader; the other formats load through the hub scene
//! loaders ([`crate::inspect::load_scene_file`] /
//! [`crate::inspect::load_scene_bytes`]), which already combine
//! multi-scan E57 and multi-mesh GLB into one scene, so one combined
//! view set is produced. Meshes render shaded faces (full texture by
//! default, else material/face/vertex color); point clouds render
//! colored points (RGB, else classification colors, else intensity
//! shading, else plain depth shading).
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
use crate::inspect::{load_scene_bytes, load_scene_file, InputFormat};
use crate::model::Scene;
use crate::ply::{PlyReader, Source};
use crate::units::{Unit, Units};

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

/// How PNG views are colored (`--appearance`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Appearance {
    /// Color/texture as in the file (default): full texture, else
    /// material/face/vertex color; points RGB, else classification
    /// colors, else intensity shading.
    #[default]
    Color,
    /// Plain shading only: flat-shaded faces / depth-shaded points,
    /// ignoring file color and texture.
    Plain,
    /// Linework only: visible mesh edges / ink points on white.
    /// (DXF views are always linework.)
    Line,
}

impl Appearance {
    /// CLI/GUI name (`color`, `plain`, `line`).
    pub fn name(self) -> &'static str {
        match self {
            Appearance::Color => "color",
            Appearance::Plain => "plain",
            Appearance::Line => "line",
        }
    }

    /// Parse `--appearance` (aliases: `colour`, `texture`, `shaded`,
    /// `lines`, `wireframe`).
    pub fn parse(text: &str) -> Result<Appearance> {
        match text.trim().to_ascii_lowercase().as_str() {
            "color" | "colour" | "texture" | "textured" => Ok(Appearance::Color),
            "plain" | "shaded" | "shading" => Ok(Appearance::Plain),
            "line" | "lines" | "linework" | "wireframe" => Ok(Appearance::Line),
            other => Err(PlyError::invalid_option(format!(
                "Unknown appearance \"{other}\". Use --appearance color (color/texture \
                 as in the file, the default), --appearance plain (plain shading), or \
                 --appearance line (linework only)."
            ))),
        }
    }
}

/// Point rendering size (`--point-size`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum PointSize {
    /// Sized by density (default): sparse clouds get large points,
    /// dense clouds single pixels.
    #[default]
    Auto,
    /// Single pixels.
    Small,
    /// Medium splats.
    Medium,
    /// Large splats.
    Large,
}

impl PointSize {
    /// CLI/GUI name (`auto`, `small`, `medium`, `large`).
    pub fn name(self) -> &'static str {
        match self {
            PointSize::Auto => "auto",
            PointSize::Small => "small",
            PointSize::Medium => "medium",
            PointSize::Large => "large",
        }
    }

    /// Parse `--point-size`.
    pub fn parse(text: &str) -> Result<PointSize> {
        match text.trim().to_ascii_lowercase().as_str() {
            "auto" => Ok(PointSize::Auto),
            "small" | "s" => Ok(PointSize::Small),
            "medium" | "med" | "m" => Ok(PointSize::Medium),
            "large" | "l" => Ok(PointSize::Large),
            other => Err(PlyError::invalid_option(format!(
                "Unknown point size \"{other}\". Use --point-size auto (by density, \
                 the default), small, medium, or large."
            ))),
        }
    }

    /// Splat radius in pixels for a cloud of `count` points rendered
    /// at PNG long edge `size`.
    fn radius(self, count: usize, size: u32) -> i32 {
        match self {
            PointSize::Small => 0,
            PointSize::Medium => ((size / 1024) as i32).max(1),
            PointSize::Large => ((size / 600) as i32).max(2),
            PointSize::Auto => {
                if size < 1024 {
                    0
                } else if count < 5_000 {
                    2
                } else if count < 50_000 {
                    1
                } else {
                    0
                }
            }
        }
    }
}

/// Options for one views run. Units follow the conversion rule:
/// an explicit choice wins, else units declared in the file (E57/GLB
/// declare meters by spec), else a formatted missing-units error for
/// that file — dimensions are meaningless without them.
#[derive(Debug, Clone)]
pub struct ViewsOptions {
    /// Explicit units, when `units_explicit` is true. Label-only
    /// keeps coordinates and labels dimensions in that unit;
    /// `source:target` scales first. When `units_explicit` is false
    /// the file's declared units are the source, and `units.target`
    /// is the output unit only when `scale_to_target` is true
    /// (otherwise output stays in the declared unit, unchanged).
    pub units: Units,
    /// True when the user explicitly chose units (CLI `-u`, GUI
    /// dropdowns); explicit units always win over the file's.
    pub units_explicit: bool,
    /// With declared source units, scale output to `units.target`.
    pub scale_to_target: bool,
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
    /// PNG coloring (`--appearance`, default color/texture).
    pub appearance: Appearance,
    /// Point splat size (`--point-size`, default auto).
    pub point_size: PointSize,
    /// Section slab thickness in target units (`--section-thickness`):
    /// total thickness centered on the cut. Point clouds gather slab
    /// points; meshes also draw the slab-bound cuts faintly. `None`
    /// keeps the default thin slab (2% of height, points only).
    /// Requires `section`.
    pub section_thickness: Option<f64>,
}

impl ViewsOptions {
    /// Defaults for `units`: all six views, PNG + DXF, dimensions on,
    /// 2048px, no section, no reduction.
    pub fn new(units: Units) -> Self {
        ViewsOptions {
            units,
            units_explicit: true,
            scale_to_target: false,
            views: ViewKind::SIX.to_vec(),
            png: true,
            dxf: true,
            section: None,
            size: 2048,
            dimensions: true,
            reduce: None,
            previews: false,
            appearance: Appearance::Color,
            point_size: PointSize::Auto,
            section_thickness: None,
        }
    }

    /// Defaults using each file's declared units (E57/GLB meters by
    /// spec; PLY/OBJ header declaration; LAS/LAZ only when carried).
    /// `target` scales the output to that unit; `None` keeps the
    /// declared unit unchanged. A file declaring no units is a
    /// formatted missing-units error.
    pub fn declared(target: Option<Unit>) -> Self {
        let mut options = ViewsOptions::new(Units::label_only(target.unwrap_or(Unit::Meter)));
        options.units_explicit = false;
        options.scale_to_target = target.is_some();
        options
    }

    /// Resolve the units for one file: explicit wins, else the
    /// file's declaration, else the formatted missing-units error
    /// naming the file and the remedy. Returns the units to render
    /// with plus a report note when the declaration was used (or
    /// overridden).
    pub fn resolve_units(
        &self,
        declared: Option<Unit>,
        label: &str,
    ) -> Result<(Units, Option<String>)> {
        if self.units_explicit {
            let note = match declared {
                Some(unit) if unit != self.units.source => Some(format!(
                    "Units: {} (explicit choice wins over the {} declared in the file).",
                    self.units.describe(),
                    unit.name()
                )),
                _ => None,
            };
            return Ok((self.units, note));
        }
        match declared {
            Some(unit) => {
                if self.scale_to_target {
                    Ok((
                        Units {
                            source: unit,
                            target: self.units.target,
                        },
                        Some(format!(
                            "Units: {} (declared in file) scaled to {}.",
                            unit.name(),
                            self.units.target.name()
                        )),
                    ))
                } else {
                    Ok((
                        Units::label_only(unit),
                        Some(format!(
                            "Units: {} (declared in file) — output unchanged.",
                            unit.name()
                        )),
                    ))
                }
            }
            None => Err(PlyError::new(
                ErrorKind::MissingUnits,
                format!(
                    "Units are not declared in {label}, and no -u was given. \
                     ScanForge never guesses units. Re-run with the units the file \
                     was written in, for example:\n    scanforge views {label} -u m\n\
                     (E57 and GLB declare meters by spec and need no -u; PLY/OBJ \
                     declare units in a header comment, LAS/LAZ only when the file \
                     carries them.) Run scanforge views -? for all switches."
                ),
            )),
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
        if let Some(t) = self.section_thickness {
            if self.section.is_none() {
                return Err(PlyError::invalid_option(
                    "--section-thickness needs a section cut to thicken: add \
                     --section <height> (the slab is centered on that cut), or drop \
                     --section-thickness."
                        .to_string(),
                ));
            }
            if !t.is_finite() || t <= 0.0 {
                return Err(PlyError::invalid_option(format!(
                    "--section-thickness {t} is not a valid slab thickness. Give the \
                     total thickness in target units, e.g. --section 1.2 \
                     --section-thickness 0.3 gathers points within 0.15 either side \
                     of the 1.2 cut."
                )));
            }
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
    /// empty section, ...). Includes the units-resolution and
    /// "Views rendered from:" lines, so job reports carry them.
    pub notes: Vec<String>,
    /// Units actually rendered with (explicit or declared-resolved).
    pub units_used: Units,
    /// Source format label (`PLY`, `OBJ`, `E57`, `LAS`, `LAZ`, `GLB`).
    pub source_format: String,
    /// What was rendered, e.g. `OBJ mesh, textured faces` or
    /// `LAZ point cloud, classification-colored points, point size auto`.
    pub render_description: String,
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
    /// Source format label (`PLY`, `OBJ`, ...).
    source_format: String,
    /// Per-triangle texture coordinates (empty when untextured).
    face_uvs: Vec<[[f32; 2]; 3]>,
    /// Per-triangle index into `textures`, when textured.
    face_texture: Vec<Option<usize>>,
    /// Decoded texture images (full texture rendering).
    textures: Vec<DecodedTexture>,
    /// How point/face color was sourced, for the render description:
    /// `vertex color`, `material color`, `texture`, `RGB`,
    /// `classification`, `intensity`, or `plain`.
    color_source: &'static str,
    /// Vertices not referenced by any face (combined mesh+points
    /// scenes render these as points alongside the faces).
    loose_points: Vec<u32>,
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
    texture_bytes: Option<&[u8]>,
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
    // Point color fallback data, collected only when needed: a point
    // cloud with no RGB colors by classification, else intensity.
    let want_point_fallback =
        !is_mesh && !header.has_vertex_color() && options.appearance == Appearance::Color;
    let mut classifications: Vec<Option<i64>> = Vec::new();
    let mut intensities: Vec<Option<f64>> = Vec::new();
    // Vertex UVs by original index, only for a textured mesh.
    let want_uv = is_mesh && header.has_uv() && options.appearance == Appearance::Color;
    let mut vertex_uvs: Vec<Option<[f32; 2]>> = Vec::new();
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
                    if want_point_fallback {
                        classifications.push(extra_classification(&v.extras));
                        intensities.push(extra_intensity(&v.extras));
                    }
                    next_keep += stride;
                }
            } else {
                positions.push(p);
                colors.push(pack_color(v.color));
                if want_point_fallback {
                    classifications.push(extra_classification(&v.extras));
                    intensities.push(extra_intensity(&v.extras));
                }
            }
            if want_uv {
                vertex_uvs.push(v.uv.map(|uv| [uv[0] as f32, uv[1] as f32]));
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
    let mut face_uvs: Vec<[[f32; 2]; 3]> = Vec::new();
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
                    if want_uv {
                        let corner = |k: usize| -> [f32; 2] {
                            if face.texcoords.len() == face.indices.len() * 2 {
                                [
                                    face.texcoords[k * 2] as f32,
                                    face.texcoords[k * 2 + 1] as f32,
                                ]
                            } else {
                                vertex_uvs
                                    .get(face.indices[k] as usize)
                                    .copied()
                                    .flatten()
                                    .unwrap_or([0.0, 0.0])
                            }
                        };
                        face_uvs.push([corner(0), corner(i), corner(i + 1)]);
                    }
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

    let extents = finalize_positions(&mut positions, reader.label())?;
    notes.push(
        "Auto-aligned to principal axes (bounding-box refined): up follows the \
         file's +Z and front is the long facade. PCA cannot know which long side \
         is the building's real front, so front/back (and left/right) may be \
         swapped versus intent."
            .to_string(),
    );

    // Point color fallback + texture decode + color source naming.
    let mut color_source: &'static str = if is_mesh {
        if header.has_face_color() {
            "face color"
        } else if header.has_vertex_color() {
            "vertex color"
        } else {
            "plain"
        }
    } else if header.has_vertex_color() {
        "RGB"
    } else {
        "plain"
    };
    if want_point_fallback {
        color_source = resolve_point_colors(&mut colors, &classifications, &intensities);
    }
    let mut textures: Vec<DecodedTexture> = Vec::new();
    let mut face_texture: Vec<Option<usize>> = Vec::new();
    if is_mesh && options.appearance == Appearance::Color {
        match (header.texture_file(), texture_bytes, face_uvs.is_empty()) {
            (Some(name), Some(bytes), false) => match decode_texture(bytes) {
                Ok(texture) => {
                    textures.push(texture);
                    face_texture = vec![Some(0); faces.len()];
                    color_source = "texture";
                    notes.push(format!(
                        "Texture {name} rendered in full on the faces (UV-mapped)."
                    ));
                }
                Err(why) => notes.push(format!(
                    "Texture {name} could not be decoded for views ({why}); faces \
                     render with {} instead.",
                    if color_source == "plain" {
                        "plain shading"
                    } else {
                        color_source
                    }
                )),
            },
            (Some(name), _, _) => notes.push(format!(
                "Texture {name} is declared in the PLY header but its image was not \
                 available beside the input; faces render with {} instead. Keep the \
                 texture image beside the .ply for full texture views.",
                if color_source == "plain" {
                    "plain shading"
                } else {
                    color_source
                }
            )),
            _ => {}
        }
    }
    if face_texture.is_empty() {
        face_texture = vec![None; faces.len()];
    }
    let loose_points = loose_points(&positions, &faces);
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
        source_format: "PLY".to_string(),
        face_uvs,
        face_texture,
        textures,
        color_source,
        loose_points,
    })
}

/// Classification from PLY extras (`classification` / `class`).
fn extra_classification(extras: &[(String, crate::ply::ScalarValue)]) -> Option<i64> {
    extras
        .iter()
        .find(|(name, _)| name == "classification" || name == "class")
        .map(|(_, value)| value.as_i64())
}

/// Intensity from PLY extras.
fn extra_intensity(extras: &[(String, crate::ply::ScalarValue)]) -> Option<f64> {
    extras
        .iter()
        .find(|(name, _)| name == "intensity")
        .map(|(_, value)| value.as_f64())
        .filter(|v| v.is_finite())
}

/// Vertices no face references (combined mesh+points scenes).
fn loose_points(positions: &[[f32; 3]], faces: &[[u32; 3]]) -> Vec<u32> {
    if faces.is_empty() {
        return Vec::new();
    }
    let mut used = vec![false; positions.len()];
    for face in faces {
        for &index in face {
            if let Some(slot) = used.get_mut(index as usize) {
                *slot = true;
            }
        }
    }
    used.iter()
        .enumerate()
        .filter(|(_, u)| !**u)
        .map(|(i, _)| i as u32)
        .collect()
}

/// Snap the PCA frame to the model's faces, swap width/depth so
/// front is the long facade, shift the minimum corner to the origin,
/// and return exact extents. Shared by the PLY and scene loaders.
fn finalize_positions(positions: &mut [[f32; 3]], label: &str) -> Result<[f64; 3]> {
    refine_alignment(positions);
    let (mut min, mut max) = ([f32::INFINITY; 3], [f32::NEG_INFINITY; 3]);
    for p in positions.iter() {
        for i in 0..3 {
            min[i] = min[i].min(p[i]);
            max[i] = max[i].max(p[i]);
        }
    }
    if (max[1] - min[1]) > (max[0] - min[0]) {
        for p in positions.iter_mut() {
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
    for p in positions.iter_mut() {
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
        return Err(PlyError::invalid_input(format!(
            "{label} has all vertices at one point, so it has no size to draw views \
             of. Check the export — a real model spans some extent."
        )));
    }
    Ok(extents)
}

/// ASPRS-style classification colors (LAS classes 0-18 named; other
/// values get a deterministic golden-angle hue so distinct classes
/// stay distinct).
fn classification_color(class: i64) -> Rgb {
    match class {
        0 => [160, 160, 160],  // never classified
        1 => [200, 200, 200],  // unclassified
        2 => [165, 113, 78],   // ground
        3 => [144, 238, 144],  // low vegetation
        4 => [60, 179, 113],   // medium vegetation
        5 => [0, 100, 0],      // high vegetation
        6 => [220, 20, 60],    // building
        7 => [255, 0, 255],    // low point / noise
        8 => [128, 128, 0],    // reserved / model key-point
        9 => [30, 144, 255],   // water
        10 => [255, 215, 0],   // rail
        11 => [105, 105, 105], // road surface
        12 => [255, 165, 0],   // overlap
        13 => [0, 206, 209],   // wire guard
        14 => [255, 255, 0],   // wire conductor
        15 => [255, 69, 0],    // transmission tower
        16 => [255, 20, 147],  // wire connector
        17 => [139, 69, 19],   // bridge deck
        18 => [148, 0, 211],   // high noise
        other => {
            let hue = ((other.unsigned_abs() as f64) * 137.508) % 360.0;
            hsl_to_rgb(hue, 0.65, 0.55)
        }
    }
}

fn hsl_to_rgb(hue: f64, saturation: f64, lightness: f64) -> Rgb {
    let c = (1.0 - (2.0 * lightness - 1.0).abs()) * saturation;
    let x = c * (1.0 - ((hue / 60.0) % 2.0 - 1.0).abs());
    let m = lightness - c / 2.0;
    let (r, g, b) = match hue {
        h if h < 60.0 => (c, x, 0.0),
        h if h < 120.0 => (x, c, 0.0),
        h if h < 180.0 => (0.0, c, x),
        h if h < 240.0 => (0.0, x, c),
        h if h < 300.0 => (x, 0.0, c),
        _ => (c, 0.0, x),
    };
    [
        ((r + m) * 255.0).round().clamp(0.0, 255.0) as u8,
        ((g + m) * 255.0).round().clamp(0.0, 255.0) as u8,
        ((b + m) * 255.0).round().clamp(0.0, 255.0) as u8,
    ]
}

/// Intensity ramp (viridis-like stops), `t` in 0..=1.
fn intensity_color(t: f64) -> Rgb {
    const STOPS: [(f64, [f64; 3]); 5] = [
        (0.0, [68.0, 1.0, 84.0]),
        (0.25, [59.0, 82.0, 139.0]),
        (0.5, [33.0, 145.0, 140.0]),
        (0.75, [94.0, 201.0, 98.0]),
        (1.0, [253.0, 231.0, 37.0]),
    ];
    let t = t.clamp(0.0, 1.0);
    for pair in STOPS.windows(2) {
        let (t0, c0) = pair[0];
        let (t1, c1) = pair[1];
        if t <= t1 {
            let f = if t1 > t0 { (t - t0) / (t1 - t0) } else { 0.0 };
            return [
                (c0[0] + f * (c1[0] - c0[0])).round() as u8,
                (c0[1] + f * (c1[1] - c0[1])).round() as u8,
                (c0[2] + f * (c1[2] - c0[2])).round() as u8,
            ];
        }
    }
    [253, 231, 37]
}

/// Color points that have no RGB: classification colors when any
/// classification is present, else intensity shading (normalized to
/// the cloud's intensity range), else leave plain. Returns the
/// color-source name for the render description.
fn resolve_point_colors(
    colors: &mut [u32],
    classifications: &[Option<i64>],
    intensities: &[Option<f64>],
) -> &'static str {
    if classifications.iter().any(|c| c.is_some()) {
        for (color, class) in colors.iter_mut().zip(classifications) {
            if *color == 0 {
                if let Some(class) = class {
                    *color = pack_color(Some(classification_color(*class)));
                }
            }
        }
        return "classification";
    }
    let mut range: Option<(f64, f64)> = None;
    for value in intensities.iter().flatten() {
        range = Some(match range {
            None => (*value, *value),
            Some((lo, hi)) => (lo.min(*value), hi.max(*value)),
        });
    }
    if let Some((lo, hi)) = range {
        for (color, value) in colors.iter_mut().zip(intensities) {
            if *color == 0 {
                if let Some(value) = value {
                    let t = if hi > lo {
                        (value - lo) / (hi - lo)
                    } else {
                        0.5
                    };
                    *color = pack_color(Some(intensity_color(t)));
                }
            }
        }
        return "intensity";
    }
    "plain"
}

/// Load and align a hub scene (OBJ/E57/LAS/LAZ/GLB; multi-scan and
/// multi-mesh sources already combined by their readers) into the
/// render model. Same alignment, reduction, and honest-notes rules
/// as the PLY loader.
fn model_from_scene(
    scene: &Scene,
    label: &str,
    options: &ViewsOptions,
    sink: &mut dyn ProgressSink,
) -> Result<Model> {
    let is_mesh = scene.is_mesh();
    let vertices_in = scene.vertices.len() as u64;
    let faces_in = scene.faces.len() as u64;
    let mut notes: Vec<String> = scene.notes.clone();
    if scene.vertices.is_empty() {
        return Err(PlyError::invalid_input(format!(
            "{label} contains no {} to render. The file read correctly but holds \
             0 {}; check the export in the source application.",
            if is_mesh { "vertices" } else { "points" },
            if is_mesh { "vertices" } else { "points" }
        )));
    }
    scene.validate(label)?;
    let reduce_total = if is_mesh { faces_in } else { vertices_in };
    let reduce_target = match options.reduce {
        Some(reduce) => {
            let target = reduce.target_for(reduce_total);
            if target >= reduce_total && reduce_total > 0 {
                return Err(PlyError::new(
                    ErrorKind::ReduceTargetTooLarge,
                    format!(
                        "--reduce {} asks to keep {} {}, but {label} only has {} — \
                         there is nothing to reduce. Give a smaller percentage or \
                         count, or drop --reduce to render everything.",
                        reduce.describe(),
                        thousands(target),
                        if is_mesh { "faces" } else { "points" },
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
            "{label} has {} vertices and {} faces; views hold geometry in memory \
             to project it six times, and this model is beyond the safe limit. \
             Add --reduce (e.g. -r 2000000) to render a reduced model.",
            thousands(vertices_in),
            thousands(faces_in)
        )));
    }

    sink.progress(&Progress {
        stage: Stage::Aligning,
        done: 0,
        total: vertices_in,
        output_bytes: 0,
        resumed: false,
    });
    // Centroid + covariance over all vertices (combined scans/meshes).
    let n = scene.vertices.len() as f64;
    let (mut sum, mut sums) = ([0.0f64; 3], [[0.0f64; 3]; 3]);
    for v in &scene.vertices {
        for i in 0..3 {
            sum[i] += v.pos[i];
            for j in 0..3 {
                sums[i][j] += v.pos[i] * v.pos[j];
            }
        }
    }
    let centroid = [sum[0] / n, sum[1] / n, sum[2] / n];
    let mut covariance = [[0.0; 3]; 3];
    for i in 0..3 {
        for j in 0..3 {
            covariance[i][j] = sums[i][j] / n - centroid[i] * centroid[j];
        }
    }
    let (eigenvalues, vectors) = jacobi_eigen(covariance);
    let frame = choose_frame(eigenvalues, vectors);
    let scale = options.units.scale_factor();
    let aligned: Vec<[f32; 3]> = scene
        .vertices
        .iter()
        .map(|v| {
            let d = [
                v.pos[0] - centroid[0],
                v.pos[1] - centroid[1],
                v.pos[2] - centroid[2],
            ];
            [
                (dot(d, frame[0]) * scale) as f32,
                (dot(d, frame[1]) * scale) as f32,
                (dot(d, frame[2]) * scale) as f32,
            ]
        })
        .collect();
    if sink.cancelled() {
        return Err(PlyError::new(
            ErrorKind::Cancelled,
            "Views generation cancelled while loading the model. No view files \
             were finalized; run again to generate them."
                .to_string(),
        ));
    }

    // Vertex colors: RGB as stored; point fallback resolved below.
    let has_rgb = scene.has_vertex_color();
    let mut all_colors: Vec<u32> = scene
        .vertices
        .iter()
        .map(|v| pack_color(v.color.map(|c| [c[0], c[1], c[2]])))
        .collect();
    let mut color_source: &'static str = if has_rgb {
        if is_mesh {
            "vertex color"
        } else {
            "RGB"
        }
    } else {
        "plain"
    };
    if !is_mesh && !has_rgb && options.appearance == Appearance::Color {
        let classifications: Vec<Option<i64>> =
            scene.vertices.iter().map(|v| v.classification).collect();
        let intensities: Vec<Option<f64>> = scene
            .vertices
            .iter()
            .map(|v| v.intensity.filter(|x| x.is_finite()))
            .collect();
        color_source = resolve_point_colors(&mut all_colors, &classifications, &intensities);
        match color_source {
            "classification" => notes.push(
                "No RGB in the file: points are colored by classification \
                 (ASPRS-style class colors)."
                    .to_string(),
            ),
            "intensity" => notes.push(
                "No RGB or classification in the file: points are shaded by \
                 intensity (normalized to the cloud's intensity range)."
                    .to_string(),
            ),
            _ => {}
        }
    }

    // Reduction: point stride-thin; mesh vertex clustering (same
    // surface-area cell estimate as the PLY loader).
    let mut positions: Vec<[f32; 3]> = Vec::new();
    let mut colors: Vec<u32> = Vec::new();
    let mut remap: Vec<u32> = vec![0; scene.vertices.len()];
    if is_mesh {
        if let Some(target) = reduce_target {
            let ext: Vec<f64> = eigenvalues
                .iter()
                .map(|e| e.max(0.0).sqrt() * 4.0 * scale)
                .collect();
            let area = 2.0 * (ext[0] * ext[1] + ext[1] * ext[2] + ext[0] * ext[2]);
            let clusters = (target as f64 / 2.0).max(1.0);
            let cell = (area / clusters).sqrt().max(1e-12);
            let mut index: HashMap<(i64, i64, i64), u32> = HashMap::new();
            let mut sums: Vec<([f64; 3], [f64; 3], u64)> = Vec::new();
            for (i, p) in aligned.iter().enumerate() {
                let key = (
                    (p[0] as f64 / cell).floor() as i64,
                    (p[1] as f64 / cell).floor() as i64,
                    (p[2] as f64 / cell).floor() as i64,
                );
                let id = *index.entry(key).or_insert_with(|| {
                    sums.push(([0.0; 3], [0.0; 3], 0));
                    (sums.len() - 1) as u32
                });
                let entry = &mut sums[id as usize];
                for axis in 0..3 {
                    entry.0[axis] += p[axis] as f64;
                }
                if let Some(c) = unpack_color(all_colors[i]) {
                    for axis in 0..3 {
                        entry.1[axis] += c[axis] as f64;
                    }
                }
                entry.2 += 1;
                remap[i] = id;
            }
            positions = sums
                .iter()
                .map(|(sum, _, count)| {
                    [
                        (sum[0] / *count as f64) as f32,
                        (sum[1] / *count as f64) as f32,
                        (sum[2] / *count as f64) as f32,
                    ]
                })
                .collect();
            colors = sums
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
        } else {
            positions = aligned.clone();
            colors = all_colors.clone();
            for (i, slot) in remap.iter_mut().enumerate() {
                *slot = i as u32;
            }
        }
    } else if let Some(target) = reduce_target {
        let stride = (vertices_in as f64 / target as f64).max(1.0);
        let mut next_keep = 0.0f64;
        for (i, p) in aligned.iter().enumerate() {
            if i as f64 >= next_keep {
                remap[i] = positions.len() as u32;
                positions.push(*p);
                colors.push(all_colors[i]);
                next_keep += stride;
            }
        }
        notes.push(format!(
            "Point cloud thinned before rendering: {} points in, {} rendered \
             (target {}).",
            thousands(vertices_in),
            thousands(positions.len() as u64),
            thousands(target)
        ));
    } else {
        positions = aligned.clone();
        colors = all_colors.clone();
        for (i, slot) in remap.iter_mut().enumerate() {
            *slot = i as u32;
        }
    }

    // Materials: diffuse color + texture image by name.
    let material_by_name: HashMap<&str, &crate::model::Material> = scene
        .materials
        .iter()
        .map(|m| (m.name.as_str(), m))
        .collect();
    let mut textures: Vec<DecodedTexture> = Vec::new();
    let mut texture_index: HashMap<String, usize> = HashMap::new();
    let mut texture_failed: Vec<String> = Vec::new();
    if options.appearance == Appearance::Color {
        for texture in &scene.textures {
            match decode_texture(&texture.bytes) {
                Ok(decoded) => {
                    texture_index.insert(crate::model::basename(&texture.name), textures.len());
                    textures.push(decoded);
                }
                Err(why) => texture_failed.push(format!("{} ({why})", texture.name)),
            }
        }
        if !texture_failed.is_empty() {
            notes.push(format!(
                "Texture image(s) could not be decoded for views: {}; affected \
                 faces render with material/vertex color or plain shading.",
                texture_failed.join(", ")
            ));
        }
    }
    let declared_texture = scene
        .texture_name
        .clone()
        .or_else(|| scene.materials.iter().find_map(|m| m.texture.clone()));

    // Faces: fan-triangulate, face/material color, per-corner UVs,
    // texture assignment (material texture, else the scene texture).
    let mut faces: Vec<[u32; 3]> = Vec::new();
    let mut face_colors: Vec<u32> = Vec::new();
    let mut face_uvs: Vec<[[f32; 2]; 3]> = Vec::new();
    let mut face_texture: Vec<Option<usize>> = Vec::new();
    let mut any_material_color = false;
    let mut any_texture = false;
    let dedupe = is_mesh && reduce_target.is_some();
    let mut seen: HashSet<[u32; 3]> = HashSet::new();
    for face in &scene.faces {
        if face.indices.len() < 3 {
            continue;
        }
        let material = face
            .material
            .as_deref()
            .and_then(|name| material_by_name.get(name).copied());
        let material_color = material.and_then(|m| m.diffuse).map(|d| {
            [
                (d[0].clamp(0.0, 1.0) * 255.0).round() as u8,
                (d[1].clamp(0.0, 1.0) * 255.0).round() as u8,
                (d[2].clamp(0.0, 1.0) * 255.0).round() as u8,
            ]
        });
        if material_color.is_some() {
            any_material_color = true;
        }
        let face_color = face.color.map(|c| [c[0], c[1], c[2]]).or(material_color);
        let texture_name = material
            .and_then(|m| m.texture.clone())
            .or_else(|| declared_texture.clone());
        let tex_idx = texture_name
            .as_ref()
            .and_then(|name| texture_index.get(&crate::model::basename(name)).copied());
        let has_uv = face.texcoords.len() == face.indices.len()
            || face
                .indices
                .iter()
                .all(|&i| scene.vertices[i as usize].uv.is_some());
        for i in 1..face.indices.len() - 1 {
            let corners = [0usize, i, i + 1];
            let mut tri = [
                remap[face.indices[0] as usize],
                remap[face.indices[i] as usize],
                remap[face.indices[i + 1] as usize],
            ];
            if dedupe {
                if tri[0] == tri[1] || tri[1] == tri[2] || tri[0] == tri[2] {
                    continue;
                }
                let mut key = tri;
                key.sort_unstable();
                if !seen.insert(key) {
                    continue;
                }
            }
            let _ = &mut tri;
            faces.push(tri);
            face_colors.push(pack_color(face_color));
            face_uvs.push(corners.map(|k| {
                if face.texcoords.len() == face.indices.len() {
                    let uv = face.texcoords[k];
                    [uv[0] as f32, uv[1] as f32]
                } else {
                    scene.vertices[face.indices[k] as usize]
                        .uv
                        .map(|uv| [uv[0] as f32, uv[1] as f32])
                        .unwrap_or([0.0, 0.0])
                }
            }));
            let assigned = if has_uv { tex_idx } else { None };
            if assigned.is_some() {
                any_texture = true;
            }
            face_texture.push(assigned);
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
    if is_mesh && options.appearance == Appearance::Color {
        if any_texture {
            color_source = "texture";
            notes.push("Texture rendered in full on the faces (UV-mapped).".to_string());
        } else if scene.mtl_name.is_some()
            && scene.materials.is_empty()
            && scene.source_format == "OBJ"
            && !notes.iter().any(|n| n.contains("mtl") || n.contains("MTL"))
        {
            notes.push(format!(
                "{} not found beside {label} — rendered plain shading. Put the \
                 .mtl (and its textures) beside the .obj for color/texture.",
                scene.mtl_name.as_deref().unwrap_or("The .mtl file")
            ));
        } else if let Some(name) = &declared_texture {
            if !texture_index.contains_key(&crate::model::basename(name))
                && texture_failed.is_empty()
            {
                notes.push(format!(
                    "Texture {name} is declared but its image was not available; \
                     faces render with material/vertex color or plain shading. \
                     Keep the texture image beside the input for full texture views."
                ));
            }
        }
        if any_material_color
            && (color_source == "plain" || (color_source == "vertex color" && !has_rgb))
        {
            color_source = "material color";
        }
        if scene.has_face_color() && color_source == "plain" {
            color_source = "face color";
        }
    }
    if positions.is_empty() {
        return Err(PlyError::invalid_input(format!(
            "{label} produced no geometry to draw. Check that the export actually \
             wrote vertices."
        )));
    }
    let extents = finalize_positions(&mut positions, label)?;
    notes.push(
        "Auto-aligned to principal axes (bounding-box refined): up follows the \
         file's +Z and front is the long facade. PCA cannot know which long side \
         is the building's real front, so front/back (and left/right) may be \
         swapped versus intent."
            .to_string(),
    );
    let loose = loose_points(&positions, &faces);
    if is_mesh && !loose.is_empty() {
        notes.push(format!(
            "Combined mesh + points: {} vertices belong to no face and render as \
             points alongside the shaded faces (one combined view set).",
            thousands(loose.len() as u64)
        ));
    }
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
        source_format: scene.source_format.clone(),
        face_uvs,
        face_texture,
        textures,
        color_source,
        loose_points: loose,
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
/// point clouds (a slab around the cut). Coordinates are plan
/// `(x, y)` in target units. `thickness` is the total slab thickness
/// (`--section-thickness`); `None` keeps the default thin slab
/// (half-thickness 1% of height). Meshes with an explicit thickness
/// also return the slab-bound cuts (at height ± thickness/2) as faint
/// segments. Points carry their vertex index for coloring.
type SectionGeometry = (
    Vec<[(f64, f64); 2]>,
    Vec<[(f64, f64); 2]>,
    Vec<(f64, f64, usize)>,
);

fn section_segments_at(model: &Model, height: f64) -> Vec<[(f64, f64); 2]> {
    let mut segments = Vec::new();
    for face in &model.faces {
        let pts = [
            model.positions[face[0] as usize],
            model.positions[face[1] as usize],
            model.positions[face[2] as usize],
        ];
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
    segments
}

fn section_geometry(model: &Model, height: f64, thickness: Option<f64>) -> SectionGeometry {
    let mut segments = Vec::new();
    let mut slab_segments = Vec::new();
    let mut points = Vec::new();
    if model.is_mesh {
        segments = section_segments_at(model, height);
        if let Some(thickness) = thickness {
            slab_segments = section_segments_at(model, height - thickness / 2.0);
            slab_segments.extend(section_segments_at(model, height + thickness / 2.0));
        }
        // Loose points in a combined scene gather in the slab too.
        let half = thickness
            .map(|t| t / 2.0)
            .unwrap_or_else(|| (model.extents[2] * 0.01).max(1e-9));
        for &index in &model.loose_points {
            let p = model.positions[index as usize];
            if (p[2] as f64 - height).abs() <= half {
                points.push((p[0] as f64, p[1] as f64, index as usize));
            }
        }
    } else {
        let half = thickness
            .map(|t| t / 2.0)
            .unwrap_or_else(|| (model.extents[2] * 0.01).max(1e-9));
        for (i, p) in model.positions.iter().enumerate() {
            if (p[2] as f64 - height).abs() <= half {
                points.push((p[0] as f64, p[1] as f64, i));
            }
        }
    }
    (segments, slab_segments, points)
}

// ---------------------------------------------------------------------------
// Texture decoding (full texture rendering, zero dependencies).
//
// PNG (inflate + unfilter, all color types, Adam7) and baseline JPEG
// (Huffman DCT, common chroma subsampling) are decoded here; anything
// else (progressive JPEG, CMYK, ...) returns a named reason and the
// caller falls back to material/vertex color with a report note.
// Input is untrusted: dimensions and pixel counts are capped before
// allocation, and every read is bounds-checked.
// ---------------------------------------------------------------------------

/// A decoded texture image, RGB8 row-major from the top row.
struct DecodedTexture {
    width: u32,
    height: u32,
    pixels: Vec<Rgb>,
}

impl DecodedTexture {
    /// Nearest-neighbour sample with repeat wrapping. `v` is measured
    /// from the bottom for OBJ/PLY UVs and from the top for GLB UVs;
    /// the caller passes `flip_v` accordingly.
    fn sample(&self, u: f32, v: f32, flip_v: bool) -> Rgb {
        let u = u - u.floor();
        let v = v - v.floor();
        let v = if flip_v { 1.0 - v } else { v };
        let x = ((u * self.width as f32) as u32).min(self.width - 1);
        let y = ((v * self.height as f32) as u32).min(self.height - 1);
        self.pixels[(y * self.width + x) as usize]
    }
}

const MAX_TEXTURE_DIM: u32 = 16_384;
const MAX_TEXTURE_PIXELS: u64 = 64_000_000;

fn check_texture_dims(width: u32, height: u32) -> std::result::Result<(), String> {
    if width == 0 || height == 0 || width > MAX_TEXTURE_DIM || height > MAX_TEXTURE_DIM {
        return Err(format!("image dimensions {width}x{height} are unsupported"));
    }
    if width as u64 * height as u64 > MAX_TEXTURE_PIXELS {
        return Err(format!(
            "image {width}x{height} exceeds the {MAX_TEXTURE_PIXELS}-pixel texture cap"
        ));
    }
    Ok(())
}

/// Decode a PNG or JPEG texture image.
fn decode_texture(bytes: &[u8]) -> std::result::Result<DecodedTexture, String> {
    if bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
        decode_png(bytes)
    } else if bytes.starts_with(&[0xFF, 0xD8]) {
        decode_jpeg(bytes)
    } else {
        Err("not a PNG or JPEG image".to_string())
    }
}

// --- DEFLATE (RFC 1951) -----------------------------------------------------

struct BitReader<'a> {
    data: &'a [u8],
    pos: usize,
    bit: u32,
}

impl<'a> BitReader<'a> {
    fn new(data: &'a [u8]) -> Self {
        BitReader {
            data,
            pos: 0,
            bit: 0,
        }
    }

    fn bits(&mut self, count: u32) -> std::result::Result<u32, String> {
        let mut value = 0u32;
        for i in 0..count {
            let byte = *self
                .data
                .get(self.pos)
                .ok_or_else(|| "compressed data ends early".to_string())?;
            value |= (((byte >> self.bit) & 1) as u32) << i;
            self.bit += 1;
            if self.bit == 8 {
                self.bit = 0;
                self.pos += 1;
            }
        }
        Ok(value)
    }

    fn align_byte(&mut self) {
        if self.bit != 0 {
            self.bit = 0;
            self.pos += 1;
        }
    }
}

/// Canonical Huffman decoder built from code lengths.
struct Huffman {
    /// `(code, length, symbol)` sorted for linear-scan decode; code
    /// sizes here are small (<= 288 symbols) and texture rows are
    /// short, so clarity beats a table.
    entries: Vec<(u32, u8, u16)>,
    max_len: u8,
}

impl Huffman {
    fn new(lengths: &[u8]) -> std::result::Result<Huffman, String> {
        let max_len = *lengths.iter().max().unwrap_or(&0);
        // DEFLATE codes cap at 15 bits, JPEG at 16.
        if max_len > 16 {
            return Err("invalid Huffman code lengths".to_string());
        }
        let mut bl_count = [0u32; 17];
        for &len in lengths {
            if len > 0 {
                bl_count[len as usize] += 1;
            }
        }
        let mut next_code = [0u32; 17];
        let mut code = 0u32;
        for bits in 1..17 {
            code = (code + bl_count[bits - 1]) << 1;
            next_code[bits] = code;
        }
        let mut entries = Vec::new();
        for (symbol, &len) in lengths.iter().enumerate() {
            if len > 0 {
                entries.push((next_code[len as usize], len, symbol as u16));
                next_code[len as usize] += 1;
            }
        }
        if entries.is_empty() {
            return Err("empty Huffman code".to_string());
        }
        Ok(Huffman { entries, max_len })
    }

    fn decode(&self, reader: &mut BitReader) -> std::result::Result<u16, String> {
        let mut code = 0u32;
        for len in 1..=self.max_len {
            code = (code << 1) | reader.bits(1)?;
            for &(entry_code, entry_len, symbol) in &self.entries {
                if entry_len == len && entry_code == code {
                    return Ok(symbol);
                }
            }
        }
        Err("invalid Huffman code in compressed data".to_string())
    }
}

const LENGTH_BASE: [u32; 29] = [
    3, 4, 5, 6, 7, 8, 9, 10, 11, 13, 15, 17, 19, 23, 27, 31, 35, 43, 51, 59, 67, 83, 99, 115, 131,
    163, 195, 227, 258,
];
const LENGTH_EXTRA: [u32; 29] = [
    0, 0, 0, 0, 0, 0, 0, 0, 1, 1, 1, 1, 2, 2, 2, 2, 3, 3, 3, 3, 4, 4, 4, 4, 5, 5, 5, 5, 0,
];
const DIST_BASE: [u32; 30] = [
    1, 2, 3, 4, 5, 7, 9, 13, 17, 25, 33, 49, 65, 97, 129, 193, 257, 385, 513, 769, 1025, 1537,
    2049, 3073, 4097, 6145, 8193, 12289, 16385, 24577,
];
const DIST_EXTRA: [u32; 30] = [
    0, 0, 0, 0, 1, 1, 2, 2, 3, 3, 4, 4, 5, 5, 6, 6, 7, 7, 8, 8, 9, 9, 10, 10, 11, 11, 12, 12, 13,
    13,
];

/// Inflate a raw DEFLATE stream, capping output at `max_output`.
fn inflate(data: &[u8], max_output: usize) -> std::result::Result<Vec<u8>, String> {
    let mut reader = BitReader::new(data);
    let mut out: Vec<u8> = Vec::new();
    loop {
        let last = reader.bits(1)?;
        let block_type = reader.bits(2)?;
        match block_type {
            0 => {
                reader.align_byte();
                let len_bytes = data
                    .get(reader.pos..reader.pos + 4)
                    .ok_or_else(|| "stored block header truncated".to_string())?;
                let len = u16::from_le_bytes([len_bytes[0], len_bytes[1]]) as usize;
                let nlen = u16::from_le_bytes([len_bytes[2], len_bytes[3]]);
                if len as u16 != !nlen {
                    return Err("stored block length check failed".to_string());
                }
                reader.pos += 4;
                let block = data
                    .get(reader.pos..reader.pos + len)
                    .ok_or_else(|| "stored block truncated".to_string())?;
                if out.len() + len > max_output {
                    return Err("decompressed image exceeds its declared size".to_string());
                }
                out.extend_from_slice(block);
                reader.pos += len;
            }
            1 | 2 => {
                let (literal, distance) = if block_type == 1 {
                    let mut lit_lengths = [0u8; 288];
                    lit_lengths[..144].fill(8);
                    lit_lengths[144..256].fill(9);
                    lit_lengths[256..280].fill(7);
                    lit_lengths[280..288].fill(8);
                    (Huffman::new(&lit_lengths)?, Huffman::new(&[5u8; 30])?)
                } else {
                    let hlit = reader.bits(5)? as usize + 257;
                    let hdist = reader.bits(5)? as usize + 1;
                    let hclen = reader.bits(4)? as usize + 4;
                    if hlit > 288 || hdist > 32 {
                        return Err("invalid dynamic Huffman header".to_string());
                    }
                    const ORDER: [usize; 19] = [
                        16, 17, 18, 0, 8, 7, 9, 6, 10, 5, 11, 4, 12, 3, 13, 2, 14, 1, 15,
                    ];
                    let mut code_lengths = [0u8; 19];
                    for &slot in ORDER.iter().take(hclen) {
                        code_lengths[slot] = reader.bits(3)? as u8;
                    }
                    let code_huffman = Huffman::new(&code_lengths)?;
                    let mut lengths = vec![0u8; hlit + hdist];
                    let mut i = 0;
                    while i < lengths.len() {
                        let symbol = code_huffman.decode(&mut reader)?;
                        match symbol {
                            0..=15 => {
                                lengths[i] = symbol as u8;
                                i += 1;
                            }
                            16 => {
                                if i == 0 {
                                    return Err("repeat code with no previous length".into());
                                }
                                let previous = lengths[i - 1];
                                let repeat = 3 + reader.bits(2)? as usize;
                                if i + repeat > lengths.len() {
                                    return Err("code length repeat overruns".into());
                                }
                                for _ in 0..repeat {
                                    lengths[i] = previous;
                                    i += 1;
                                }
                            }
                            17 => {
                                let repeat = 3 + reader.bits(3)? as usize;
                                if i + repeat > lengths.len() {
                                    return Err("code length repeat overruns".into());
                                }
                                i += repeat;
                            }
                            18 => {
                                let repeat = 11 + reader.bits(7)? as usize;
                                if i + repeat > lengths.len() {
                                    return Err("code length repeat overruns".into());
                                }
                                i += repeat;
                            }
                            _ => return Err("invalid code length symbol".into()),
                        }
                    }
                    (
                        Huffman::new(&lengths[..hlit])?,
                        Huffman::new(&lengths[hlit..])?,
                    )
                };
                loop {
                    let symbol = literal.decode(&mut reader)?;
                    match symbol {
                        0..=255 => {
                            if out.len() >= max_output {
                                return Err("decompressed image exceeds its declared size".into());
                            }
                            out.push(symbol as u8);
                        }
                        256 => break,
                        257..=285 => {
                            let index = (symbol - 257) as usize;
                            let length = LENGTH_BASE[index] as usize
                                + reader.bits(LENGTH_EXTRA[index])? as usize;
                            let dist_symbol = distance.decode(&mut reader)? as usize;
                            if dist_symbol >= 30 {
                                return Err("invalid distance code".into());
                            }
                            let dist = DIST_BASE[dist_symbol] as usize
                                + reader.bits(DIST_EXTRA[dist_symbol])? as usize;
                            if dist > out.len() {
                                return Err("distance reaches before output start".into());
                            }
                            if out.len() + length > max_output {
                                return Err("decompressed image exceeds its declared size".into());
                            }
                            let start = out.len() - dist;
                            for k in 0..length {
                                let byte = out[start + k];
                                out.push(byte);
                            }
                        }
                        _ => return Err("invalid literal/length symbol".into()),
                    }
                }
            }
            _ => return Err("invalid DEFLATE block type".into()),
        }
        if last == 1 {
            break;
        }
    }
    Ok(out)
}

// --- PNG --------------------------------------------------------------------

fn decode_png(bytes: &[u8]) -> std::result::Result<DecodedTexture, String> {
    let mut pos = 8usize;
    let (mut width, mut height, mut bit_depth, mut color_type, mut interlace) =
        (0u32, 0u32, 0u8, 0u8, 0u8);
    let mut palette: Vec<Rgb> = Vec::new();
    let mut idat: Vec<u8> = Vec::new();
    let mut seen_ihdr = false;
    while pos + 8 <= bytes.len() {
        let len = u32::from_be_bytes(bytes[pos..pos + 4].try_into().unwrap()) as usize;
        let kind = &bytes[pos + 4..pos + 8];
        let data = bytes
            .get(pos + 8..pos + 8 + len)
            .ok_or_else(|| "PNG chunk truncated".to_string())?;
        match kind {
            b"IHDR" => {
                if data.len() < 13 {
                    return Err("PNG IHDR truncated".into());
                }
                width = u32::from_be_bytes(data[0..4].try_into().unwrap());
                height = u32::from_be_bytes(data[4..8].try_into().unwrap());
                bit_depth = data[8];
                color_type = data[9];
                interlace = data[12];
                seen_ihdr = true;
                check_texture_dims(width, height)?;
            }
            b"PLTE" => {
                palette = data.as_chunks::<3>().0.to_vec();
            }
            b"IDAT" => {
                if idat.len() + len > 512_000_000 {
                    return Err("PNG compressed data too large".into());
                }
                idat.extend_from_slice(data);
            }
            b"IEND" => break,
            _ => {}
        }
        pos += 8 + len + 4; // length + kind + data + CRC (CRC not verified)
    }
    if !seen_ihdr {
        return Err("PNG has no IHDR".into());
    }
    let channels: usize = match color_type {
        0 => 1,
        2 => 3,
        3 => 1,
        4 => 2,
        6 => 4,
        other => return Err(format!("unsupported PNG color type {other}")),
    };
    if !matches!(bit_depth, 1 | 2 | 4 | 8 | 16) {
        return Err(format!("unsupported PNG bit depth {bit_depth}"));
    }
    if bit_depth < 8 && !matches!(color_type, 0 | 3) {
        return Err("unsupported PNG bit depth for its color type".into());
    }
    if color_type == 3 && palette.is_empty() {
        return Err("palette PNG has no PLTE chunk".into());
    }
    // zlib stream: 2-byte header, DEFLATE, Adler-32 (not verified).
    if idat.len() < 2 {
        return Err("PNG has no image data".into());
    }
    let bits_per_pixel = channels * bit_depth as usize;
    let row_bytes = |w: u32| (w as usize * bits_per_pixel).div_ceil(8);
    let max_output = (row_bytes(width) + 1) * height as usize * 2 + 1024;
    let raw = inflate(&idat[2..], max_output)?;

    let mut pixels = vec![[0u8; 3]; (width * height) as usize];
    // Adam7 pass origins/steps; non-interlaced is one full pass.
    let passes: &[(u32, u32, u32, u32)] = if interlace == 1 {
        &[
            (0, 0, 8, 8),
            (4, 0, 8, 8),
            (0, 4, 4, 8),
            (2, 0, 4, 4),
            (0, 2, 2, 4),
            (1, 0, 2, 2),
            (0, 1, 1, 2),
        ]
    } else if interlace == 0 {
        &[(0, 0, 1, 1)]
    } else {
        return Err(format!("unsupported PNG interlace method {interlace}"));
    };
    let bpp = bits_per_pixel.div_ceil(8).max(1);
    let mut offset = 0usize;
    for &(x0, y0, dx, dy) in passes {
        if width <= x0 || height <= y0 {
            continue;
        }
        let pass_w = (width - x0).div_ceil(dx);
        let pass_h = (height - y0).div_ceil(dy);
        let stride = row_bytes(pass_w);
        let mut previous = vec![0u8; stride];
        for row in 0..pass_h {
            let filter = *raw
                .get(offset)
                .ok_or_else(|| "PNG image data truncated".to_string())?;
            let line = raw
                .get(offset + 1..offset + 1 + stride)
                .ok_or_else(|| "PNG image data truncated".to_string())?;
            offset += 1 + stride;
            let mut recon = vec![0u8; stride];
            for i in 0..stride {
                let left = if i >= bpp { recon[i - bpp] } else { 0 };
                let up = previous[i];
                let up_left = if i >= bpp { previous[i - bpp] } else { 0 };
                let predictor = match filter {
                    0 => 0,
                    1 => left,
                    2 => up,
                    3 => ((left as u16 + up as u16) / 2) as u8,
                    4 => paeth(left, up, up_left),
                    other => return Err(format!("unknown PNG filter {other}")),
                };
                recon[i] = line[i].wrapping_add(predictor);
            }
            for col in 0..pass_w {
                let samples =
                    png_samples(&recon, col as usize, channels, bit_depth, color_type == 3);
                let rgb = match color_type {
                    0 | 4 => [samples[0], samples[0], samples[0]],
                    3 => *palette
                        .get(samples[0] as usize)
                        .ok_or_else(|| "PNG palette index out of range".to_string())?,
                    _ => [samples[0], samples[1], samples[2]],
                };
                let x = x0 + col * dx;
                let y = y0 + row * dy;
                pixels[(y * width + x) as usize] = rgb;
            }
            previous = recon;
        }
    }
    Ok(DecodedTexture {
        width,
        height,
        pixels,
    })
}

fn paeth(a: u8, b: u8, c: u8) -> u8 {
    let (a, b, c) = (a as i32, b as i32, c as i32);
    let p = a + b - c;
    let (pa, pb, pc) = ((p - a).abs(), (p - b).abs(), (p - c).abs());
    if pa <= pb && pa <= pc {
        a as u8
    } else if pb <= pc {
        b as u8
    } else {
        c as u8
    }
}

/// Extract one pixel's samples scaled to 8 bits (palette indices are
/// returned unscaled).
fn png_samples(row: &[u8], col: usize, channels: usize, bit_depth: u8, palette: bool) -> [u8; 4] {
    let mut out = [0u8; 4];
    match bit_depth {
        8 => {
            for (i, slot) in out.iter_mut().enumerate().take(channels) {
                *slot = row.get(col * channels + i).copied().unwrap_or(0);
            }
        }
        16 => {
            for (i, slot) in out.iter_mut().enumerate().take(channels) {
                *slot = row.get((col * channels + i) * 2).copied().unwrap_or(0);
            }
        }
        depth => {
            // Sub-byte gray/palette: unpack and scale gray to 8 bits.
            let per_byte = 8 / depth as usize;
            let byte = row.get(col / per_byte).copied().unwrap_or(0);
            let shift = 8 - depth as usize * (col % per_byte + 1);
            let mask = ((1u16 << depth) - 1) as u8;
            let value = (byte >> shift) & mask;
            out[0] = if palette {
                value // palette index, unscaled
            } else {
                // Gray: scale to 8 bits by bit repetition.
                let max = (1u16 << depth) - 1;
                ((value as u16 * 255) / max) as u8
            };
        }
    }
    out
}

// --- Baseline JPEG ------------------------------------------------------------

struct JpegComponent {
    id: u8,
    h: usize,
    v: usize,
    quant_table: usize,
    dc_table: usize,
    ac_table: usize,
    dc_pred: i32,
    width: usize,
    height: usize,
    data: Vec<u8>,
}

struct JpegBits<'a> {
    data: &'a [u8],
    pos: usize,
    accumulator: u32,
    count: u32,
}

impl<'a> JpegBits<'a> {
    fn new(data: &'a [u8]) -> Self {
        JpegBits {
            data,
            pos: 0,
            accumulator: 0,
            count: 0,
        }
    }

    fn bit(&mut self) -> std::result::Result<u32, String> {
        if self.count == 0 {
            let byte = *self
                .data
                .get(self.pos)
                .ok_or_else(|| "JPEG scan data ends early".to_string())?;
            self.pos += 1;
            if byte == 0xFF {
                // Stuffed 0xFF00, or a marker (restart handled by caller
                // alignment; anything else ends the scan).
                match self.data.get(self.pos) {
                    Some(0x00) => self.pos += 1,
                    _ => return Err("unexpected marker inside JPEG scan".into()),
                }
            }
            self.accumulator = byte as u32;
            self.count = 8;
        }
        self.count -= 1;
        Ok((self.accumulator >> self.count) & 1)
    }

    fn bits(&mut self, count: u32) -> std::result::Result<u32, String> {
        let mut value = 0;
        for _ in 0..count {
            value = (value << 1) | self.bit()?;
        }
        Ok(value)
    }

    fn receive_extend(&mut self, count: u32) -> std::result::Result<i32, String> {
        if count == 0 {
            return Ok(0);
        }
        let value = self.bits(count)? as i32;
        if value < (1 << (count - 1)) {
            Ok(value - ((1 << count) - 1))
        } else {
            Ok(value)
        }
    }

    /// Skip to the next restart marker and consume it.
    fn restart(&mut self) -> std::result::Result<(), String> {
        self.count = 0;
        // Scan forward for FF Dn (entropy data may end mid-byte; the
        // marker is byte-aligned after padding bits).
        while self.pos + 1 < self.data.len() {
            if self.data[self.pos] == 0xFF && (0xD0..=0xD7).contains(&self.data[self.pos + 1]) {
                self.pos += 2;
                return Ok(());
            }
            self.pos += 1;
        }
        Err("JPEG restart marker not found".into())
    }
}

const ZIGZAG: [usize; 64] = [
    0, 1, 8, 16, 9, 2, 3, 10, 17, 24, 32, 25, 18, 11, 4, 5, 12, 19, 26, 33, 40, 48, 41, 34, 27, 20,
    13, 6, 7, 14, 21, 28, 35, 42, 49, 56, 57, 50, 43, 36, 29, 22, 15, 23, 30, 37, 44, 51, 58, 59,
    52, 45, 38, 31, 39, 46, 53, 60, 61, 54, 47, 55, 62, 63,
];

fn jpeg_huffman(counts: &[u8], symbols: &[u8]) -> std::result::Result<Huffman, String> {
    if counts.len() != 16 {
        return Err("bad JPEG Huffman table".into());
    }
    let mut lengths = vec![0u8; symbols.len()];
    let mut at = 0usize;
    for (len, &count) in counts.iter().enumerate() {
        for _ in 0..count {
            if at >= lengths.len() {
                return Err("JPEG Huffman table overruns its symbols".into());
            }
            lengths[at] = (len + 1) as u8;
            at += 1;
        }
    }
    // Huffman::new assigns codes by symbol order; JPEG symbols are the
    // values, so build entries directly instead.
    let mut huffman = Huffman::new(&lengths)?;
    for (entry, &symbol) in huffman.entries.iter_mut().zip(symbols.iter()) {
        entry.2 = symbol as u16;
    }
    Ok(huffman)
}

fn jpeg_decode_symbol(table: &Huffman, bits: &mut JpegBits) -> std::result::Result<u16, String> {
    let mut code = 0u32;
    for len in 1..=table.max_len {
        code = (code << 1) | bits.bit()?;
        for &(entry_code, entry_len, symbol) in &table.entries {
            if entry_len == len && entry_code == code {
                return Ok(symbol);
            }
        }
    }
    Err("invalid JPEG Huffman code".into())
}

fn decode_jpeg(bytes: &[u8]) -> std::result::Result<DecodedTexture, String> {
    let mut pos = 2usize; // past SOI
    let mut quant: Vec<Option<[i32; 64]>> = vec![None, None, None, None];
    let mut dc_tables: Vec<Option<Huffman>> = (0..4).map(|_| None).collect();
    let mut ac_tables: Vec<Option<Huffman>> = (0..4).map(|_| None).collect();
    let (mut width, mut height) = (0u32, 0u32);
    let mut components: Vec<JpegComponent> = Vec::new();
    let mut restart_interval = 0usize;
    let mut adobe_transform: Option<u8> = None;
    loop {
        // Find marker.
        while pos < bytes.len() && bytes[pos] != 0xFF {
            pos += 1;
        }
        while pos < bytes.len() && bytes[pos] == 0xFF {
            pos += 1;
        }
        let marker = *bytes
            .get(pos)
            .ok_or_else(|| "JPEG ends before a scan".to_string())?;
        pos += 1;
        match marker {
            0xD8 | 0x01 | 0xD0..=0xD7 => continue,
            0xD9 => return Err("JPEG has no scan data".into()),
            0xC2 => {
                return Err("progressive JPEG texture (re-export as baseline JPEG or PNG)".into())
            }
            0xC0 | 0xC1 | 0xC3 | 0xC5..=0xC7 | 0xC9..=0xCB | 0xCD..=0xCF => {
                if marker != 0xC0 && marker != 0xC1 {
                    return Err(format!("unsupported JPEG frame type 0xFF{marker:02X}"));
                }
                let len = jpeg_segment_len(bytes, pos)?;
                let seg = &bytes[pos + 2..pos + len];
                if seg.len() < 6 {
                    return Err("JPEG frame header truncated".into());
                }
                if seg[0] != 8 {
                    return Err(format!("unsupported JPEG precision {}", seg[0]));
                }
                height = u16::from_be_bytes([seg[1], seg[2]]) as u32;
                width = u16::from_be_bytes([seg[3], seg[4]]) as u32;
                check_texture_dims(width, height)?;
                let count = seg[5] as usize;
                if count == 0 || count > 4 || seg.len() < 6 + count * 3 {
                    return Err("unsupported JPEG component count".into());
                }
                components = (0..count)
                    .map(|i| {
                        let at = 6 + i * 3;
                        JpegComponent {
                            id: seg[at],
                            h: (seg[at + 1] >> 4) as usize,
                            v: (seg[at + 1] & 0x0F) as usize,
                            quant_table: seg[at + 2] as usize,
                            dc_table: 0,
                            ac_table: 0,
                            dc_pred: 0,
                            width: 0,
                            height: 0,
                            data: Vec::new(),
                        }
                    })
                    .collect();
                pos += len;
            }
            0xDB => {
                let len = jpeg_segment_len(bytes, pos)?;
                let seg = &bytes[pos + 2..pos + len];
                let mut at = 0;
                while at < seg.len() {
                    let precision = seg[at] >> 4;
                    let table = (seg[at] & 0x0F) as usize;
                    at += 1;
                    if table >= 4 {
                        return Err("bad JPEG quant table id".into());
                    }
                    let mut values = [0i32; 64];
                    for (i, slot) in values.iter_mut().enumerate() {
                        *slot = if precision == 0 {
                            let value = *seg
                                .get(at + i)
                                .ok_or_else(|| "JPEG quant table truncated".to_string())?;
                            value as i32
                        } else {
                            let hi = *seg
                                .get(at + i * 2)
                                .ok_or_else(|| "JPEG quant table truncated".to_string())?;
                            let lo = *seg
                                .get(at + i * 2 + 1)
                                .ok_or_else(|| "JPEG quant table truncated".to_string())?;
                            u16::from_be_bytes([hi, lo]) as i32
                        };
                    }
                    at += if precision == 0 { 64 } else { 128 };
                    quant[table] = Some(values);
                }
                pos += len;
            }
            0xC4 => {
                let len = jpeg_segment_len(bytes, pos)?;
                let seg = &bytes[pos + 2..pos + len];
                let mut at = 0;
                while at < seg.len() {
                    let class = seg[at] >> 4;
                    let table = (seg[at] & 0x0F) as usize;
                    at += 1;
                    if table >= 4 || at + 16 > seg.len() {
                        return Err("bad JPEG Huffman table".into());
                    }
                    let counts = &seg[at..at + 16];
                    let total: usize = counts.iter().map(|c| *c as usize).sum();
                    at += 16;
                    let symbols = seg
                        .get(at..at + total)
                        .ok_or_else(|| "JPEG Huffman symbols truncated".to_string())?;
                    let huffman = jpeg_huffman(counts, symbols)?;
                    if class == 0 {
                        dc_tables[table] = Some(huffman);
                    } else {
                        ac_tables[table] = Some(huffman);
                    }
                    at += total;
                }
                pos += len;
            }
            0xDD => {
                let len = jpeg_segment_len(bytes, pos)?;
                if len >= 4 {
                    restart_interval =
                        u16::from_be_bytes([bytes[pos + 2], bytes[pos + 3]]) as usize;
                }
                pos += len;
            }
            0xEE => {
                let len = jpeg_segment_len(bytes, pos)?;
                let seg = &bytes[pos + 2..pos + len];
                if seg.starts_with(b"Adobe") && seg.len() >= 12 {
                    adobe_transform = Some(seg[11]);
                }
                pos += len;
            }
            0xDA => {
                let len = jpeg_segment_len(bytes, pos)?;
                let seg = &bytes[pos + 2..pos + len];
                if seg.is_empty() {
                    return Err("JPEG scan header truncated".into());
                }
                let count = seg[0] as usize;
                if count != components.len() || seg.len() < 1 + count * 2 {
                    return Err("JPEG scan does not cover every component".into());
                }
                for i in 0..count {
                    let id = seg[1 + i * 2];
                    let tables = seg[2 + i * 2];
                    let component = components
                        .iter_mut()
                        .find(|c| c.id == id)
                        .ok_or_else(|| "JPEG scan names an unknown component".to_string())?;
                    component.dc_table = (tables >> 4) as usize;
                    component.ac_table = (tables & 0x0F) as usize;
                }
                let scan = &bytes[pos + len..];
                return jpeg_decode_scan(
                    width,
                    height,
                    &mut components,
                    &quant,
                    &dc_tables,
                    &ac_tables,
                    restart_interval,
                    adobe_transform,
                    scan,
                );
            }
            _ => {
                let len = jpeg_segment_len(bytes, pos)?;
                pos += len;
            }
        }
    }
}

fn jpeg_segment_len(bytes: &[u8], pos: usize) -> std::result::Result<usize, String> {
    let hi = *bytes
        .get(pos)
        .ok_or_else(|| "JPEG segment truncated".to_string())?;
    let lo = *bytes
        .get(pos + 1)
        .ok_or_else(|| "JPEG segment truncated".to_string())?;
    let len = u16::from_be_bytes([hi, lo]) as usize;
    if len < 2 || pos + len > bytes.len() {
        return Err("JPEG segment length out of range".into());
    }
    Ok(len)
}

#[allow(clippy::too_many_arguments)]
fn jpeg_decode_scan(
    width: u32,
    height: u32,
    components: &mut [JpegComponent],
    quant: &[Option<[i32; 64]>],
    dc_tables: &[Option<Huffman>],
    ac_tables: &[Option<Huffman>],
    restart_interval: usize,
    adobe_transform: Option<u8>,
    scan: &[u8],
) -> std::result::Result<DecodedTexture, String> {
    if components.is_empty() || width == 0 || height == 0 {
        return Err("JPEG scan before frame header".into());
    }
    if components.len() == 4 {
        return Err("CMYK JPEG texture (re-export as RGB JPEG or PNG)".into());
    }
    let h_max = components.iter().map(|c| c.h).max().unwrap_or(1);
    let v_max = components.iter().map(|c| c.v).max().unwrap_or(1);
    if h_max == 0
        || v_max == 0
        || components
            .iter()
            .any(|c| c.h == 0 || c.v == 0 || c.h > 4 || c.v > 4)
    {
        return Err("unsupported JPEG sampling factors".into());
    }
    for component in components.iter_mut() {
        component.width = (width as usize * component.h).div_ceil(h_max);
        component.height = (height as usize * component.v).div_ceil(v_max);
        component.data = vec![0u8; component.width * component.height];
        component.dc_pred = 0;
    }
    let mcus_x = (width as usize).div_ceil(8 * h_max);
    let mcus_y = (height as usize).div_ceil(8 * v_max);
    let mut bits = JpegBits::new(scan);
    let mut mcu = 0usize;
    for my in 0..mcus_y {
        for mx in 0..mcus_x {
            if restart_interval > 0 && mcu > 0 && mcu.is_multiple_of(restart_interval) {
                bits.restart()?;
                for component in components.iter_mut() {
                    component.dc_pred = 0;
                }
            }
            mcu += 1;
            for component in components.iter_mut() {
                let (ch, cv) = (component.h, component.v);
                for by in 0..cv {
                    for bx in 0..ch {
                        let block =
                            jpeg_decode_block(component, quant, dc_tables, ac_tables, &mut bits)?;
                        let origin_x = (mx * ch + bx) * 8;
                        let origin_y = (my * cv + by) * 8;
                        let (cw, chh) = (component.width, component.height);
                        for y in 0..8 {
                            for x in 0..8 {
                                let (px, py) = (origin_x + x, origin_y + y);
                                if px < cw && py < chh {
                                    component.data[py * cw + px] = block[y * 8 + x];
                                }
                            }
                        }
                    }
                }
            }
        }
    }
    // Upsample (nearest) + color convert.
    let sample = |component: &JpegComponent, x: usize, y: usize| -> f64 {
        let cx = (x * component.width / width.max(1) as usize).min(component.width - 1);
        let cy = (y * component.height / height.max(1) as usize).min(component.height - 1);
        component.data[cy * component.width + cx] as f64
    };
    let rgb_ids = components.len() == 3
        && components[0].id == b'R'
        && components[1].id == b'G'
        && components[2].id == b'B';
    let mut pixels = Vec::with_capacity((width * height) as usize);
    for y in 0..height as usize {
        for x in 0..width as usize {
            let rgb = if components.len() == 1 {
                let g = sample(&components[0], x, y) as u8;
                [g, g, g]
            } else if rgb_ids || adobe_transform == Some(0) {
                [
                    sample(&components[0], x, y) as u8,
                    sample(&components[1], x, y) as u8,
                    sample(&components[2], x, y) as u8,
                ]
            } else {
                let yy = sample(&components[0], x, y);
                let cb = sample(&components[1], x, y) - 128.0;
                let cr = sample(&components[2], x, y) - 128.0;
                [
                    (yy + 1.402 * cr).round().clamp(0.0, 255.0) as u8,
                    (yy - 0.34414 * cb - 0.71414 * cr).round().clamp(0.0, 255.0) as u8,
                    (yy + 1.772 * cb).round().clamp(0.0, 255.0) as u8,
                ]
            };
            pixels.push(rgb);
        }
    }
    Ok(DecodedTexture {
        width,
        height,
        pixels,
    })
}

fn jpeg_decode_block(
    component: &mut JpegComponent,
    quant: &[Option<[i32; 64]>],
    dc_tables: &[Option<Huffman>],
    ac_tables: &[Option<Huffman>],
    bits: &mut JpegBits,
) -> std::result::Result<[u8; 64], String> {
    let quant_table = quant
        .get(component.quant_table)
        .and_then(|t| t.as_ref())
        .ok_or_else(|| "JPEG component has no quant table".to_string())?;
    let dc_table = dc_tables
        .get(component.dc_table)
        .and_then(|t| t.as_ref())
        .ok_or_else(|| "JPEG component has no DC table".to_string())?;
    let ac_table = ac_tables
        .get(component.ac_table)
        .and_then(|t| t.as_ref())
        .ok_or_else(|| "JPEG component has no AC table".to_string())?;
    let mut coefficients = [0i32; 64];
    let category = jpeg_decode_symbol(dc_table, bits)? as u32;
    if category > 15 {
        return Err("bad JPEG DC category".into());
    }
    component.dc_pred += bits.receive_extend(category)?;
    coefficients[0] = component.dc_pred * quant_table[0];
    let mut k = 1usize;
    while k < 64 {
        let symbol = jpeg_decode_symbol(ac_table, bits)?;
        let run = (symbol >> 4) as usize;
        let size = (symbol & 0x0F) as u32;
        if size == 0 {
            if run == 15 {
                k += 16;
                continue;
            }
            break; // end of block
        }
        k += run;
        if k >= 64 || size > 15 {
            return Err("JPEG AC coefficient out of range".into());
        }
        let value = bits.receive_extend(size)?;
        coefficients[ZIGZAG[k]] = value * quant_table[k];
        k += 1;
    }
    // Inverse DCT (float, direct form — blocks are 8x8).
    let mut out = [0u8; 64];
    for y in 0..8 {
        for x in 0..8 {
            let mut sum = 0.0f64;
            for v in 0..8 {
                for u in 0..8 {
                    let cu = if u == 0 {
                        std::f64::consts::FRAC_1_SQRT_2
                    } else {
                        1.0
                    };
                    let cv = if v == 0 {
                        std::f64::consts::FRAC_1_SQRT_2
                    } else {
                        1.0
                    };
                    sum += cu
                        * cv
                        * coefficients[v * 8 + u] as f64
                        * (((2 * x + 1) as f64 * u as f64 * std::f64::consts::PI) / 16.0).cos()
                        * (((2 * y + 1) as f64 * v as f64 * std::f64::consts::PI) / 16.0).cos();
                }
            }
            out[y * 8 + x] = (sum / 4.0 + 128.0).round().clamp(0.0, 255.0) as u8;
        }
    }
    Ok(out)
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
    let appearance = options.appearance;

    if kind == ViewKind::Section {
        let height = options.section.unwrap_or(0.0);
        let (segments, slab_segments, points) =
            section_geometry(model, height, options.section_thickness);
        let brush = if size >= 1024 { 1 } else { 0 };
        let faint = [203, 213, 225];
        for seg in &slab_segments {
            let (x0, y0) = lay.px(seg[0].0, seg[0].1);
            let (x1, y1) = lay.px(seg[1].0, seg[1].1);
            canvas.line(x0 as i32, y0 as i32, x1 as i32, y1 as i32, 0, faint);
        }
        for seg in &segments {
            let (x0, y0) = lay.px(seg[0].0, seg[0].1);
            let (x1, y1) = lay.px(seg[1].0, seg[1].1);
            canvas.line(x0 as i32, y0 as i32, x1 as i32, y1 as i32, brush, INK);
        }
        let radius = options.point_size.radius(points.len(), size);
        for &(x, y, index) in &points {
            let (px, py) = lay.px(x, y);
            let color = match appearance {
                Appearance::Color => unpack_color(model.colors[index]).unwrap_or(INK),
                _ => INK,
            };
            canvas.splat(px as i32, py as i32, radius.max(brush), 0.0, color);
        }
        // Faint plan outline so an empty section still shows the
        // footprint it was cut from.
        let (x0, y0) = lay.px(0.0, 0.0);
        let (x1, y1) = lay.px(view_w, view_h);
        canvas.line(x0 as i32, y0 as i32, x1 as i32, y0 as i32, 0, faint);
        canvas.line(x1 as i32, y0 as i32, x1 as i32, y1 as i32, 0, faint);
        canvas.line(x1 as i32, y1 as i32, x0 as i32, y1 as i32, 0, faint);
        canvas.line(x0 as i32, y1 as i32, x0 as i32, y0 as i32, 0, faint);
    } else if model.is_mesh && appearance == Appearance::Line {
        // Linework only: visible edges (show-through acceptable, as
        // in the DXF), plus loose points as ink dots.
        let brush = if size >= 2048 { 1 } else { 0 };
        for seg in visible_edges(model, kind) {
            let (x0, y0) = lay.px(seg[0].0, seg[0].1);
            let (x1, y1) = lay.px(seg[1].0, seg[1].1);
            canvas.line(x0 as i32, y0 as i32, x1 as i32, y1 as i32, brush, INK);
        }
        let radius = options.point_size.radius(model.loose_points.len(), size);
        for &index in &model.loose_points {
            let (u, v, near) = project(model, kind, model.positions[index as usize]);
            let (px, py) = lay.px(u, v);
            canvas.splat(px as i32, py as i32, radius, near as f32, INK);
        }
    } else if model.is_mesh {
        // GLB UVs are top-origin; OBJ/PLY UVs are bottom-origin.
        let flip_v = model.source_format != "GLB";
        for (i, face) in model.faces.iter().enumerate() {
            let normal = face_normal(model, *face);
            let shade = flat_shade(normal, dir);
            let mut screen = [(0.0f32, 0.0f32, 0.0f32); 3];
            for (k, &index) in face.iter().enumerate() {
                let (u, v, near) = project(model, kind, model.positions[index as usize]);
                let (px, py) = lay.px(u, v);
                screen[k] = (px, py, near as f32);
            }
            let textured = if appearance == Appearance::Color {
                model
                    .face_texture
                    .get(i)
                    .copied()
                    .flatten()
                    .and_then(|t| model.textures.get(t))
                    .zip(model.face_uvs.get(i))
            } else {
                None
            };
            if let Some((texture, uvs)) = textured {
                rasterize_textured(&mut canvas, screen, *uvs, texture, flip_v);
                continue;
            }
            let face_color = if appearance == Appearance::Color {
                unpack_color(model.face_colors[i])
            } else {
                None
            };
            let mut pts = [(0.0f32, 0.0f32, 0.0f32, shade); 3];
            for (k, &index) in face.iter().enumerate() {
                let color = match appearance {
                    Appearance::Color => face_color
                        .or_else(|| unpack_color(model.colors[index as usize]))
                        .unwrap_or(shade),
                    _ => shade,
                };
                pts[k] = (screen[k].0, screen[k].1, screen[k].2, color);
            }
            canvas.triangle(pts);
        }
        // Loose points of a combined scene, over the faces.
        if !model.loose_points.is_empty() {
            draw_points(
                &mut canvas,
                model,
                kind,
                &lay,
                options,
                size,
                &model.loose_points,
            );
        }
    } else {
        let all: Vec<u32> = (0..model.positions.len() as u32).collect();
        draw_points(&mut canvas, model, kind, &lay, options, size, &all);
    }

    annotate_png(&mut canvas, &lay, &labels, options.dimensions);
    canvas.to_png()
}

/// Draw colored/plain/ink points at the chosen point size.
fn draw_points(
    canvas: &mut Canvas,
    model: &Model,
    kind: ViewKind,
    lay: &Layout,
    options: &ViewsOptions,
    size: u32,
    indices: &[u32],
) {
    let radius = options.point_size.radius(indices.len(), size);
    let (_, _, _, _, na, _) = kind.axes();
    let depth_extent = model.extents[na].max(1e-9);
    for &index in indices {
        let i = index as usize;
        let (u, v, near) = project(model, kind, model.positions[i]);
        let (px, py) = lay.px(u, v);
        let color = match options.appearance {
            Appearance::Line => INK,
            Appearance::Plain => depth_shade(near, depth_extent),
            Appearance::Color => {
                unpack_color(model.colors[i]).unwrap_or_else(|| depth_shade(near, depth_extent))
            }
        };
        canvas.splat(px as i32, py as i32, radius, near as f32, color);
    }
}

/// Plain depth shading for uncolored points.
fn depth_shade(near: f64, depth_extent: f64) -> Rgb {
    let t = 0.35 + 0.65 * ((near / depth_extent) + 0.5).clamp(0.0, 1.0);
    [
        (71.0 * t + 60.0) as u8,
        (85.0 * t + 60.0) as u8,
        (105.0 * t + 70.0) as u8,
    ]
}

/// Rasterize one UV-mapped triangle sampling the full texture
/// (barycentric UV interpolation, depth-tested like `Canvas::triangle`).
fn rasterize_textured(
    canvas: &mut Canvas,
    pts: [(f32, f32, f32); 3],
    uvs: [[f32; 2]; 3],
    texture: &DecodedTexture,
    flip_v: bool,
) {
    let [(x0, y0, d0), (x1, y1, d1), (x2, y2, d2)] = pts;
    let area = (x1 - x0) * (y2 - y0) - (y1 - y0) * (x2 - x0);
    if area.abs() < 1e-9 {
        return;
    }
    let min_x = x0.min(x1).min(x2).floor().max(0.0) as i32;
    let max_x = x0.max(x1).max(x2).ceil().min(canvas.width as f32 - 1.0) as i32;
    let min_y = y0.min(y1).min(y2).floor().max(0.0) as i32;
    let max_y = y0.max(y1).max(y2).ceil().min(canvas.height as f32 - 1.0) as i32;
    if min_x > max_x || min_y > max_y {
        return;
    }
    for y in min_y..=max_y {
        for x in min_x..=max_x {
            let px = x as f32 + 0.5;
            let py = y as f32 + 0.5;
            let w0 = ((x1 - px) * (y2 - py) - (y1 - py) * (x2 - px)) / area;
            let w1 = ((x2 - px) * (y0 - py) - (y2 - py) * (x0 - px)) / area;
            let w2 = 1.0 - w0 - w1;
            if w0 < -0.001 || w1 < -0.001 || w2 < -0.001 {
                continue;
            }
            let depth = w0 * d0 + w1 * d1 + w2 * d2;
            let u = w0 * uvs[0][0] + w1 * uvs[1][0] + w2 * uvs[2][0];
            let v = w0 * uvs[0][1] + w1 * uvs[1][1] + w2 * uvs[2][1];
            canvas.set_depth(x, y, depth, texture.sample(u, v, flip_v));
        }
    }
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

        // DXF is always true-scale linework: visible mesh edges
        // (show-through acceptable) and projected points. Point true
        // color follows --appearance color; plain/line write no color.
        let point_color = |index: usize| -> Option<Rgb> {
            if options.appearance == Appearance::Color {
                unpack_color(model.colors[index])
            } else {
                None
            }
        };
        if kind == ViewKind::Section {
            let (segments, slab_segments, points) = section_geometry(
                model,
                options.section.unwrap_or(0.0),
                options.section_thickness,
            );
            for seg in &slab_segments {
                dxf::write_line(
                    out,
                    &mut state,
                    [seg[0].0, seg[0].1, 0.0],
                    [seg[1].0, seg[1].1, 0.0],
                    None,
                    LAYER_GEOMETRY,
                )?;
            }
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
            for &(x, y, index) in &points {
                dxf::write_point_on_layer(
                    out,
                    &mut state,
                    [x, y, 0.0],
                    point_color(index),
                    LAYER_GEOMETRY,
                )?;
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
            for &index in &model.loose_points {
                let (u, v, _) = project(model, kind, model.positions[index as usize]);
                dxf::write_point_on_layer(
                    out,
                    &mut state,
                    [u, v, 0.0],
                    point_color(index as usize),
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
                    point_color(i),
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

/// Render description for summaries/reports, e.g.
/// `OBJ mesh, textured faces` / `LAZ point cloud, RGB points, point
/// size auto`.
fn render_description(model: &Model, options: &ViewsOptions) -> String {
    let kind = if model.is_mesh { "mesh" } else { "point cloud" };
    let what = match (model.is_mesh, options.appearance) {
        (true, Appearance::Line) => "visible-edge linework".to_string(),
        (true, Appearance::Plain) => "shaded faces (plain)".to_string(),
        (true, Appearance::Color) => match model.color_source {
            "texture" => "textured faces".to_string(),
            "plain" => "shaded faces".to_string(),
            other => format!("shaded faces, {other}"),
        },
        (false, Appearance::Line) => {
            format!("ink points, point size {}", options.point_size.name())
        }
        (false, Appearance::Plain) => format!(
            "plain depth-shaded points, point size {}",
            options.point_size.name()
        ),
        (false, Appearance::Color) => {
            let source = match model.color_source {
                "RGB" => "RGB points".to_string(),
                "classification" => "classification-colored points".to_string(),
                "intensity" => "intensity-shaded points".to_string(),
                _ => "plain depth-shaded points".to_string(),
            };
            format!("{source}, point size {}", options.point_size.name())
        }
    };
    format!("{} {kind}, {what}", model.source_format)
}

fn generate(
    model: Model,
    base_name: &str,
    options: &ViewsOptions,
    units_note: Option<String>,
    sink: &mut dyn ProgressSink,
) -> Result<(Vec<ViewOutput>, ViewsSummary)> {
    options.validate()?;
    let timer = Timer::start();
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
    let description = render_description(&model, options);
    let mut notes = Vec::new();
    if let Some(note) = units_note {
        notes.push(note);
    }
    notes.push(format!("Views rendered from: {description}."));
    if options.dxf {
        notes.push(
            "DXF views are true-scale linework: visible mesh edges (show-through \
             acceptable, not full hidden-line removal) and projected points."
                .to_string(),
        );
    }
    notes.extend(model.notes.iter().cloned());

    let views = options.all_views();
    let total = views.len() as u64;
    let mut outputs = Vec::new();
    let mut previews = Vec::new();
    let mut output_bytes = 0u64;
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
            let (segments, slab_segments, points) = section_geometry(
                &model,
                options.section.unwrap_or(0.0),
                options.section_thickness,
            );
            if segments.is_empty() && slab_segments.is_empty() && points.is_empty() {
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
        units_used: options.units,
        source_format: model.source_format.clone(),
        render_description: description,
        elapsed_secs: timer.elapsed_secs(),
    };
    Ok((outputs, summary))
}

/// Unknown-format error for views (formatted, per file).
fn unknown_views_format(label: &str) -> PlyError {
    PlyError::unsupported_input(format!(
        "{label} is not a format ScanForge reads. Views accept .ply, .obj, .e57, \
         .las, .laz, and .glb files, for example:\n    scanforge views scan.ply \
         -u m\nRun scanforge views -? for all switches."
    ))
}

/// Generate views from input bytes in any hub format (web version).
/// `label` names the file (extension/magic dispatch); `base_name`
/// names the outputs (`house` → `house_front.png`, ...). OBJ MTL /
/// texture sidecars are unavailable from bytes alone and are noted;
/// PLY texture sidecars likewise.
pub fn generate_views_bytes(
    bytes: &[u8],
    label: &str,
    base_name: &str,
    options: &ViewsOptions,
    sink: &mut dyn ProgressSink,
) -> Result<(Vec<ViewOutput>, ViewsSummary)> {
    options.validate()?;
    let format = InputFormat::detect(label, bytes).ok_or_else(|| unknown_views_format(label))?;
    if format == InputFormat::Ply {
        let mut reader = PlyReader::open(Source::new(Cursor::new(bytes), format!("\"{label}\"")))?;
        let (units, note) = options.resolve_units(reader.header.declared_units(), label)?;
        let mut resolved = options.clone();
        resolved.units = units;
        resolved.units_explicit = true;
        let model = load_model(&mut reader, &resolved, None, sink)?;
        return generate(model, base_name, &resolved, note, sink);
    }
    let scene = load_scene_bytes(bytes, label)?;
    let (units, note) = options.resolve_units(scene.declared_units, label)?;
    let mut resolved = options.clone();
    resolved.units = units;
    resolved.units_explicit = true;
    let model = model_from_scene(&scene, label, &resolved, sink)?;
    generate(model, base_name, &resolved, note, sink)
}

/// Generate views from an input file in any hub format and write them
/// into `output_dir` (created if missing) as
/// `<base>_<view>.png/.dxf`. OBJ MTL/textures and a PLY texture image
/// are read from beside the input. Each file is written to a
/// `.partial` name and renamed into place, so an interrupted run
/// never leaves a truncated view that looks finished.
pub fn generate_views_file(
    input: &Path,
    output_dir: &Path,
    options: &ViewsOptions,
    sink: &mut dyn ProgressSink,
) -> Result<ViewsSummary> {
    options.validate()?;
    let base_name = input
        .file_stem()
        .map(|s| s.to_string_lossy().into_owned())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "scanforge".to_string());
    let label = input.display().to_string();
    let format = match InputFormat::from_label(&label) {
        Some(format) => format,
        None => {
            // Magic-byte fallback for extensionless/renamed files.
            let mut head = [0u8; 16];
            let read = File::open(input)
                .and_then(|mut f| f.read(&mut head))
                .map_err(|e| input_io_error(&format!("\"{label}\""), &e))?;
            InputFormat::from_magic(&head[..read]).ok_or_else(|| unknown_views_format(&label))?
        }
    };
    let (outputs, mut summary) = if format == InputFormat::Ply {
        let file = File::open(input).map_err(|e| input_io_error(&format!("\"{label}\""), &e))?;
        let mut reader = PlyReader::open(Source::new(file, format!("\"{label}\"")))?;
        let (units, note) = options.resolve_units(reader.header.declared_units(), &label)?;
        let mut resolved = options.clone();
        resolved.units = units;
        resolved.units_explicit = true;
        // PLY texture sidecar beside the input (basename only — the
        // header value is untrusted and must not escape the folder).
        let texture_bytes = reader.header.texture_file().and_then(|name| {
            let base = crate::model::basename(&name);
            let path = input
                .parent()
                .map(|p| p.join(&base))
                .unwrap_or_else(|| PathBuf::from(&base));
            std::fs::read(path).ok()
        });
        let model = load_model(&mut reader, &resolved, texture_bytes.as_deref(), sink)?;
        generate(model, &base_name, &resolved, note, sink)?
    } else {
        let scene = load_scene_file(input)?;
        let (units, note) = options.resolve_units(scene.declared_units, &label)?;
        let mut resolved = options.clone();
        resolved.units = units;
        resolved.units_explicit = true;
        let model = model_from_scene(&scene, &label, &resolved, sink)?;
        generate(model, &base_name, &resolved, note, sink)?
    };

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
    fn base64_decode(text: &str) -> Vec<u8> {
        let value = |c: u8| -> u32 {
            match c {
                b'A'..=b'Z' => (c - b'A') as u32,
                b'a'..=b'z' => (c - b'a' + 26) as u32,
                b'0'..=b'9' => (c - b'0' + 52) as u32,
                b'+' => 62,
                b'/' => 63,
                _ => 0,
            }
        };
        let bytes: Vec<u8> = text.bytes().filter(|c| !c.is_ascii_whitespace()).collect();
        let mut out = Vec::new();
        for chunk in bytes.chunks(4) {
            let mut acc = 0u32;
            let mut pad = 0;
            for &c in chunk {
                acc = (acc << 6) | value(c);
                if c == b'=' {
                    pad += 1;
                }
            }
            acc <<= 6 * (4 - chunk.len());
            out.push((acc >> 16) as u8);
            if pad < 2 {
                out.push((acc >> 8) as u8);
            }
            if pad < 1 {
                out.push(acc as u8);
            }
        }
        out
    }

    #[test]
    fn texture_png_round_trip_and_jpeg_baseline() {
        // PNG: encode with the core encoder, decode back exactly.
        let mut rgb = Vec::new();
        for y in 0..8u8 {
            for x in 0..8u8 {
                rgb.extend_from_slice(&[x * 30, y * 30, 99]);
            }
        }
        let png = crate::image::encode_png(8, 8, &rgb);
        let decoded = decode_texture(&png).unwrap();
        assert_eq!((decoded.width, decoded.height), (8, 8));
        assert_eq!(decoded.pixels[0], [0, 0, 99]);
        assert_eq!(decoded.pixels[63], [210, 210, 99]);
        // Sampling wraps and flips v for OBJ/PLY UVs.
        assert_eq!(decoded.sample(0.0, 0.0, true), [0, 210, 99]);
        assert_eq!(decoded.sample(1.0, 1.0, false), [0, 0, 99]);

        // Baseline JPEG (16x16 gradient, generated fixture): corners
        // land near the source colors.
        let jpeg = base64_decode(
            "/9j/4AAQSkZJRgABAQAAAQABAAD/2wBDAAMCAgICAgMCAgIDAwMDBAYEBAQEBAgGBgUGCQgKCgkICQkKDA8MCgsOCwkJDRENDg8QEBEQCgwSExIQEw8QEBD/2wBDAQMDAwQDBAgEBAgQCwkLEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBD/wAARCAAQABADASIAAhEBAxEB/8QAHwAAAQUBAQEBAQEAAAAAAAAAAAECAwQFBgcICQoL/8QAtRAAAgEDAwIEAwUFBAQAAAF9AQIDAAQRBRIhMUEGE1FhByJxFDKBkaEII0KxwRVS0fAkM2JyggkKFhcYGRolJicoKSo0NTY3ODk6Q0RFRkdISUpTVFVWV1hZWmNkZWZnaGlqc3R1dnd4eXqDhIWGh4iJipKTlJWWl5iZmqKjpKWmp6ipqrKztLW2t7i5usLDxMXGx8jJytLT1NXW19jZ2uHi4+Tl5ufo6erx8vP09fb3+Pn6/8QAHwEAAwEBAQEBAQEBAQAAAAAAAAECAwQFBgcICQoL/8QAtREAAgECBAQDBAcFBAQAAQJ3AAECAxEEBSExBhJBUQdhcRMiMoEIFEKRobHBCSMzUvAVYnLRChYkNOEl8RcYGRomJygpKjU2Nzg5OkNERUZHSElKU1RVVldYWVpjZGVmZ2hpanN0dXZ3eHl6goOEhYaHiImKkpOUlZaXmJmaoqOkpaanqKmqsrO0tba3uLm6wsPExcbHyMnK0tPU1dbX2Nna4uPk5ebn6Onq8vP09fb3+Pn6/9oADAMBAAIRAxEAPwD5V8KfCn7n+jfpXs3hP4U/c/0b9K9i8J/Cn7n+jenavZvCnwp+5/o36V18Q+IG/vk+D3ij/D9/t1P/2Q==",
        );
        let decoded = decode_texture(&jpeg).unwrap();
        assert_eq!((decoded.width, decoded.height), (16, 16));
        let top_left = decoded.pixels[0];
        let bottom_right = decoded.pixels[255];
        assert!(top_left[0] < 40 && top_left[1] < 40, "{top_left:?}");
        assert!(
            bottom_right[0] > 200 && bottom_right[1] > 200,
            "{bottom_right:?}"
        );
        assert!((decoded.pixels[8 * 16 + 8][2] as i32 - 128).abs() < 24);

        // Progressive JPEG is a named fallback, not a crash.
        let progressive = base64_decode(
            "/9j/4AAQSkZJRgABAQAAAQABAAD/2wBDAAMCAgICAgMCAgIDAwMDBAYEBAQEBAgGBgUGCQgKCgkICQkKDA8MCgsOCwkJDRENDg8QEBEQCgwSExIQEw8QEBD/2wBDAQMDAwQDBAgEBAgQCwkLEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBD/wgARCAAQABADASIAAhEBAxEB/8QAFQABAQAAAAAAAAAAAAAAAAAABgf/xAAVAQEBAAAAAAAAAAAAAAAAAAABA//aAAwDAQACEAMQAAABlTNizqf/xAAWEAADAAAAAAAAAAAAAAAAAAAABAX/2gAIAQEAAQUCVlCkoUlCso//xAAXEQEAAwAAAAAAAAAAAAAAAAAGACEy/9oACAEDAQE/AR6jNz//xAAXEQADAQAAAAAAAAAAAAAAAAAABQZh/9oACAECAQE/AWFBp//EABUQAQEAAAAAAAAAAAAAAAAAAAAy/9oACAEBAAY/ApSlL//EABUQAQEAAAAAAAAAAAAAAAAAAAAx/9oACAEBAAE/IZkSJM//2gAMAwEAAgADAAAAEAv/xAAWEQADAAAAAAAAAAAAAAAAAAAAQaH/2gAIAQMBAT8Qms//xAAVEQEBAAAAAAAAAAAAAAAAAAAAMf/aAAgBAgEBPxCz/8QAFxABAQEBAAAAAAAAAAAAAAAAAPFBof/aAAgBAQABPxCWhuHiW//Z",
        );
        let err = decode_texture(&progressive).err().unwrap();
        assert!(err.contains("progressive"), "{err}");
        assert!(decode_texture(b"not an image").is_err());
        assert!(decode_texture(&png[..20]).is_err());
    }

    #[test]
    fn appearance_point_size_and_classification_colors() {
        assert_eq!(Appearance::parse("color").unwrap(), Appearance::Color);
        assert_eq!(Appearance::parse("PLAIN").unwrap(), Appearance::Plain);
        assert_eq!(Appearance::parse("line").unwrap(), Appearance::Line);
        assert!(Appearance::parse("sparkly").is_err());
        assert_eq!(PointSize::parse("auto").unwrap(), PointSize::Auto);
        assert_eq!(PointSize::parse("large").unwrap(), PointSize::Large);
        assert!(PointSize::parse("huge").is_err());
        // Auto: sparse large, dense single-pixel; explicit sizes scale.
        assert_eq!(PointSize::Auto.radius(2_005, 2048), 2);
        assert_eq!(PointSize::Auto.radius(200_533, 2048), 0);
        assert_eq!(PointSize::Small.radius(10, 2048), 0);
        assert!(PointSize::Large.radius(10, 2048) > PointSize::Medium.radius(10, 2048));
        // Classification palette: ground/building/water distinct,
        // unknown classes deterministic and distinct.
        assert_ne!(classification_color(2), classification_color(6));
        assert_ne!(classification_color(6), classification_color(9));
        assert_eq!(classification_color(42), classification_color(42));
        assert_ne!(classification_color(42), classification_color(43));
        // Intensity ramp endpoints differ.
        assert_ne!(intensity_color(0.0), intensity_color(1.0));
    }
}
