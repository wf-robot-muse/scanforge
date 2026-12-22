//! Streaming DXF writer emitting a complete AC1024 (AutoCAD 2010)
//! drawing.
//!
//! DXF is a text format of group-code/value pairs, one per line. A file
//! that declares a modern version must carry that version's full
//! structure, and ScanForge writes all of it:
//!
//! * `HEADER`: `$ACADVER` (AC1024), `$INSUNITS` (the declared unit),
//!   `$MEASUREMENT`, `$HANDSEED`, `$EXTMIN`/`$EXTMAX`,
//!   `$LIMMIN`/`$LIMMAX`, and the drawing variables AutoCAD expects.
//! * `CLASSES`, `TABLES` (VPORT with a `*Active` viewport framed on the
//!   geometry, LTYPE, LAYER, STYLE, VIEW, UCS, APPID, DIMSTYLE,
//!   BLOCK_RECORD), and `BLOCKS` (`*Model_Space`, `*Paper_Space`) — the
//!   standard skeleton records in [`crate::dxf_skeleton`].
//! * `ENTITIES`: `POINT` entities for point clouds; `POLYLINE` polyface
//!   meshes for meshes; `LINE`/`TEXT`/`POINT` for views. Every entity
//!   carries a unique handle (group 5), its owner (330: the
//!   `*Model_Space` block record, except polyface `VERTEX`/`SEQEND`
//!   records, which AutoCAD requires to be owned by their `POLYLINE`),
//!   subclass markers (100), layer, and true color (420) where the
//!   source had color. Layer `0` is always declared in the LAYER
//!   table, even when entities use named layers — AutoCAD requires it.
//! * `OBJECTS`: root dictionary, layouts, materials, and the other
//!   standard objects, then `EOF`.
//!
//! Why so complete: ScanForge's first writer emitted only
//! HEADER/TABLES/ENTITIES; AutoCAD 2027 opened it as a black screen.
//! A hand-completed skeleton with a 34-variable HEADER still opened
//! black for mesh/view DXFs, while the identical entities inside a
//! reference library's skeleton opened correctly (Wade's diagnostics,
//! 2026-12-21). The skeleton therefore mirrors that reference
//! template comprehensively — full 250-variable HEADER, same
//! table/object inventory, `$HANDSEED` patched to the actual next
//! free handle. It is ~16 KB of fixed records, paid once per file.
//!
//! Framing: extents, limits, and the `*Active` viewport are derived
//! from the actual geometry bounds, so the drawing opens with the model
//! filling the view instead of a speck in a 1000-unit viewport. Bounds
//! are only known after the last entity streams past, so the header and
//! viewport carry fixed-width placeholder values that
//! [`write_footer`] patches in place (seek back, overwrite same-length
//! text) once bounds are final. That keeps the writer single-pass and
//! bounded-memory, and resume-safe: a checkpointed partial file still
//! contains the placeholders, and the resumed run patches them at the
//! end. Bounds themselves are checkpointed by the converter.
//!
//! Honest limits, documented for users in the README: DXF mesh/point
//! entities cannot store vertex normals, UV texture coordinates, or
//! alpha. Geometry and true color are preserved exactly.
//!
//! Polyface note: face records reference vertices by 1-based index
//! within their own `POLYLINE`, and several readers treat those indices
//! as 16-bit. ScanForge therefore splits large meshes into multiple
//! polyface entities of at most [`MAX_POLYFACE_VERTICES`] vertices
//! each.

use std::io::{Seek, SeekFrom, Write};

use crate::dxf_skeleton;
use crate::units::Unit;

/// Maximum vertices in one polyface entity (safely under the 16-bit
/// index ceiling some DXF readers enforce).
pub const MAX_POLYFACE_VERTICES: usize = 30_000;

/// Layer every ScanForge conversion entity is written to.
pub const LAYER: &str = "0";

/// Handle of the `*Model_Space` BLOCK_RECORD: the owner (330) of every
/// top-level entity in ENTITIES (polyface `VERTEX`/`SEQEND` records are
/// owned by their `POLYLINE` instead). Fixed by the skeleton records.
const MODEL_SPACE_HANDLE: &str = "17";

/// First handle allocated to entities. Skeleton records use the low
/// range (below 0x40); entities start well clear of them.
pub const FIRST_ENTITY_HANDLE: u64 = 0x100;

/// Width of the fixed-width placeholder values patched by
/// [`write_footer`]. Formatted values are padded to exactly this many
/// characters so patching never shifts a byte.
const PATCH_WIDTH: usize = 24;

/// Counting writer wrapper: the converter checkpoints `bytes_written`
/// so a resumed run can truncate the partial output to exactly the last
/// durable byte.
pub struct CountingWriter<W: Write> {
    inner: W,
    /// Total bytes accepted so far.
    pub bytes_written: u64,
}

impl<W: Write> CountingWriter<W> {
    /// Wrap `inner`, starting the count at `already_written` (nonzero
    /// when resuming onto a truncated partial file).
    pub fn new(inner: W, already_written: u64) -> Self {
        CountingWriter {
            inner,
            bytes_written: already_written,
        }
    }

    /// Flush the underlying writer.
    pub fn flush(&mut self) -> std::io::Result<()> {
        self.inner.flush()
    }

    /// Borrow the underlying writer (e.g. to sync a file before
    /// checkpointing, or to patch header placeholders at the end).
    pub fn inner_mut(&mut self) -> &mut W {
        &mut self.inner
    }

    /// Consume the wrapper, returning the underlying writer.
    pub fn into_inner(self) -> W {
        self.inner
    }
}

impl<W: Write> Write for CountingWriter<W> {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        let n = self.inner.write(buf)?;
        self.bytes_written += n as u64;
        Ok(n)
    }

    fn flush(&mut self) -> std::io::Result<()> {
        self.inner.flush()
    }
}

/// Format a coordinate for DXF. Rust's `Display` for `f64` prints the
/// shortest decimal that round-trips and never uses exponent notation,
/// which is exactly what DXF wants. Negative zero is normalized so
/// output does not contain the confusing `-0`.
pub fn format_coord(value: f64) -> String {
    if value == 0.0 {
        "0".to_string()
    } else {
        format!("{value}")
    }
}

/// Format a value for a fixed-width patch slot: scientific notation
/// padded to [`PATCH_WIDTH`] characters. DXF readers accept exponent
/// form for real group codes, and the fixed width is what makes
/// in-place patching possible.
fn format_patch(value: f64) -> String {
    let text = format!("{value:.12e}");
    debug_assert!(text.len() <= PATCH_WIDTH);
    format!("{text:>PATCH_WIDTH$}")
}

/// Which header/viewport value a placeholder slot receives at patch
/// time.
#[derive(Debug, Clone, Copy)]
enum Patch {
    ExtMin(usize),
    ExtMax(usize),
    LimMin(usize),
    LimMax(usize),
    ViewportCenterX,
    ViewportCenterY,
    ViewportHeight,
    Handseed,
}

/// Mutable DXF writing state: the entity handle allocator, the running
/// geometry bounds (for extents/limits/viewport framing), and the byte
/// offsets of the fixed-width placeholder values in the header and
/// VPORT table that [`write_footer`] patches once bounds are final.
#[derive(Debug, Clone)]
pub struct DxfState {
    next_handle: u64,
    /// Texture image file name for the MATERIAL object, if the source
    /// declared one (written into OBJECTS by [`write_footer`]).
    texture: Option<String>,
    bounds_min: [f64; 3],
    bounds_max: [f64; 3],
    has_bounds: bool,
    bounds_locked: bool,
    patches: Vec<(u64, Patch)>,
}

impl DxfState {
    /// Allocate the next entity handle, formatted as DXF hex.
    fn handle(&mut self) -> String {
        let handle = self.next_handle;
        self.next_handle += 1;
        format!("{handle:X}")
    }

    /// Declare a texture image: the footer adds a `ScanForgeTexture`
    /// MATERIAL object (diffuse map = this file name, copied into the
    /// job folder by the caller) to the ACAD_MATERIAL dictionary.
    pub fn set_texture(&mut self, file_name: &str) {
        self.texture = Some(file_name.to_string());
    }

    /// The next handle that will be allocated (for tests/diagnostics).
    pub fn next_handle(&self) -> u64 {
        self.next_handle
    }

    /// Expand the running bounds to include a written point. No-op once
    /// bounds are locked with [`DxfState::set_bounds`].
    pub fn observe(&mut self, xyz: [f64; 3]) {
        if self.bounds_locked {
            return;
        }
        if !self.has_bounds {
            self.bounds_min = xyz;
            self.bounds_max = xyz;
            self.has_bounds = true;
            return;
        }
        for axis in 0..3 {
            self.bounds_min[axis] = self.bounds_min[axis].min(xyz[axis]);
            self.bounds_max[axis] = self.bounds_max[axis].max(xyz[axis]);
        }
    }

    /// Set the exact drawing bounds and lock them (views DXF, whose
    /// layout — geometry plus annotation bands — is known up front).
    pub fn set_bounds(&mut self, min: [f64; 3], max: [f64; 3]) {
        self.bounds_min = min;
        self.bounds_max = max;
        self.has_bounds = true;
        self.bounds_locked = true;
    }

    /// Current bounds as `(min, max)`, if any geometry was observed or
    /// set. The converter checkpoints these so a resumed run frames the
    /// whole drawing, not just the part it wrote itself.
    pub fn bounds(&self) -> Option<([f64; 3], [f64; 3])> {
        self.has_bounds
            .then_some((self.bounds_min, self.bounds_max))
    }

    /// Restore bounds recovered from a checkpoint.
    pub fn restore_bounds(&mut self, bounds: Option<([f64; 3], [f64; 3])>) {
        if let Some((min, max)) = bounds {
            self.bounds_min = min;
            self.bounds_max = max;
            self.has_bounds = true;
        }
    }

    /// Effective bounds for framing: observed bounds, or a unit box at
    /// the origin for an empty drawing (defensive; conversions always
    /// have geometry).
    fn framing_bounds(&self) -> ([f64; 3], [f64; 3]) {
        self.bounds().unwrap_or(([0.0; 3], [1.0, 1.0, 1.0]))
    }
}

/// Write one group-code/value pair (`code\nvalue\n`). Codes are
/// right-aligned in a 3-character field, per DXF convention.
fn pair<W: Write>(w: &mut W, code: i32, value: &str) -> std::io::Result<()> {
    writeln!(w, "{code:>3}")?;
    writeln!(w, "{value}")
}

/// Placeholder tokens embedded in the rendered header/tables. Each is
/// exactly [`PATCH_WIDTH`] characters and unique, so its byte offset
/// can be found in the rendered buffer and the slot overwritten with a
/// same-width formatted value at patch time.
const TOKENS: &[(&str, Patch)] = &[
    ("@PF_EXTMIN_X@...........", Patch::ExtMin(0)),
    ("@PF_EXTMIN_Y@...........", Patch::ExtMin(1)),
    ("@PF_EXTMIN_Z@...........", Patch::ExtMin(2)),
    ("@PF_EXTMAX_X@...........", Patch::ExtMax(0)),
    ("@PF_EXTMAX_Y@...........", Patch::ExtMax(1)),
    ("@PF_EXTMAX_Z@...........", Patch::ExtMax(2)),
    ("@PF_LIMMIN_X@...........", Patch::LimMin(0)),
    ("@PF_LIMMIN_Y@...........", Patch::LimMin(1)),
    ("@PF_LIMMAX_X@...........", Patch::LimMax(0)),
    ("@PF_LIMMAX_Y@...........", Patch::LimMax(1)),
    ("@PF_VPCX@...............", Patch::ViewportCenterX),
    ("@PF_VPCY@...............", Patch::ViewportCenterY),
    ("@PF_VPH@................", Patch::ViewportHeight),
    ("@PF_HANDSEED@...........", Patch::Handseed),
];

/// Render the HEADER + CLASSES + TABLES + BLOCKS skeleton and open the
/// ENTITIES section, as one buffer. Rendering first (rather than
/// streaming pair by pair) is what lets us record the placeholder
/// offsets for later patching; the skeleton is ~10 KB, so the buffer
/// is bounded and tiny next to the entity stream.
fn render_skeleton(unit: Unit, layers: &[(&str, i32)]) -> Vec<u8> {
    let mut out: Vec<u8> = Vec::with_capacity(20 * 1024);
    // HEADER: the reference template's full variable set, with the
    // unit-dependent values substituted. Extents/limits/handseed are
    // fixed-width placeholder slots patched by `write_footer`.
    let header = dxf_skeleton::HEADER_SECTION
        .replace("{{INSUNITS}}", &unit.insunits_code().to_string())
        .replace("{{MEASUREMENT}}", if unit.is_metric() { "1" } else { "0" });
    out.extend_from_slice(header.as_bytes());

    out.extend_from_slice(dxf_skeleton::CLASSES_SECTION.as_bytes());

    // TABLES, with the caller's layers spliced into the LAYER table.
    // Layer entries take fixed handles from 0x40 up (clear of the
    // skeleton's low range and of entity handles at 0x100+), owner is
    // the LAYER table itself (handle 1), and each references the
    // standard plot-style (390) and material (347) objects.
    //
    // Layer "0" is always declared, first, even when the caller only
    // asked for named layers (views: GEOMETRY/DIMENSIONS/TEXT):
    // AutoCAD requires layer 0 in every drawing, and a LAYER table
    // without it opened as a black screen in AutoCAD 2027 (Wade's
    // diagnostics, 2026-12-21). The reference template declares it
    // first, then Defpoints, then any named layers — but handle
    // numbering here simply follows declaration order.
    let mut effective_layers: Vec<(&str, i32)> = Vec::with_capacity(layers.len() + 1);
    if !layers.iter().any(|(name, _)| *name == LAYER) {
        effective_layers.push((LAYER, 7));
    }
    effective_layers.extend_from_slice(layers);
    let layers = &effective_layers[..];
    let tables_before = dxf_skeleton::TABLES_BEFORE_LAYERS
        .replace("{{LAYER_COUNT}}", &(layers.len() + 1).to_string());
    out.extend_from_slice(tables_before.as_bytes());
    let mut layer_records: Vec<u8> = Vec::new();
    for (i, (name, color)) in layers.iter().enumerate() {
        let handle = format!("{:X}", 0x40 + i);
        let _ = pair(&mut layer_records, 0, "LAYER");
        let _ = pair(&mut layer_records, 5, &handle);
        let _ = pair(&mut layer_records, 330, "1");
        let _ = pair(&mut layer_records, 100, "AcDbSymbolTableRecord");
        let _ = pair(&mut layer_records, 100, "AcDbLayerTableRecord");
        let _ = pair(&mut layer_records, 2, name);
        let _ = pair(&mut layer_records, 70, "0");
        let _ = pair(&mut layer_records, 62, &color.to_string());
        let _ = pair(&mut layer_records, 6, "Continuous");
        let _ = pair(&mut layer_records, 370, "-3");
        let _ = pair(&mut layer_records, 390, "13");
        let _ = pair(&mut layer_records, 347, "21");
    }
    // Defpoints, the standard non-plotting layer every drawing carries.
    let defpoints_handle = format!("{:X}", 0x40 + layers.len());
    let _ = pair(&mut layer_records, 0, "LAYER");
    let _ = pair(&mut layer_records, 5, &defpoints_handle);
    let _ = pair(&mut layer_records, 330, "1");
    let _ = pair(&mut layer_records, 100, "AcDbSymbolTableRecord");
    let _ = pair(&mut layer_records, 100, "AcDbLayerTableRecord");
    let _ = pair(&mut layer_records, 2, "Defpoints");
    let _ = pair(&mut layer_records, 70, "0");
    let _ = pair(&mut layer_records, 62, "7");
    let _ = pair(&mut layer_records, 6, "Continuous");
    let _ = pair(&mut layer_records, 290, "0");
    let _ = pair(&mut layer_records, 370, "-3");
    let _ = pair(&mut layer_records, 390, "13");
    let _ = pair(&mut layer_records, 347, "21");
    out.extend_from_slice(&layer_records);
    out.extend_from_slice(dxf_skeleton::TABLES_AFTER_LAYERS.as_bytes());
    out.extend_from_slice(dxf_skeleton::BLOCKS_SECTION.as_bytes());

    let _ = pair(&mut out, 0, "SECTION");
    let _ = pair(&mut out, 2, "ENTITIES");
    out
}

/// Find placeholder offsets in a rendered skeleton and blank the slots
/// to same-width zeros, so even an unpatched partial file contains
/// parseable numbers.
fn prepare_skeleton(mut buf: Vec<u8>) -> (Vec<u8>, Vec<(u64, Patch)>) {
    let mut patches = Vec::with_capacity(TOKENS.len());
    for (token, patch) in TOKENS {
        debug_assert_eq!(token.len(), PATCH_WIDTH);
        let pos = buf
            .windows(token.len())
            .position(|window| window == token.as_bytes())
            .expect("skeleton placeholder present");
        buf[pos..pos + PATCH_WIDTH].copy_from_slice(format_patch(0.0).as_bytes());
        patches.push((pos as u64, *patch));
    }
    (buf, patches)
}

/// Write the complete DXF skeleton (HEADER through BLOCKS) and open
/// ENTITIES, returning the state entity writers thread through.
/// `extents`, when known up front (views), locks the framing bounds;
/// otherwise bounds accumulate from written geometry and are patched
/// in by [`write_footer`].
pub fn write_header<W: Write>(
    w: &mut W,
    unit: Unit,
    extents: Option<([f64; 3], [f64; 3])>,
) -> std::io::Result<DxfState> {
    write_header_with_layers(w, unit, extents, &[(LAYER, 7)])
}

/// Like [`write_header`], but declares extra named layers (name, ACI
/// color index) in the LAYER table. The views exporter uses this so
/// geometry, dimensions, and text land on separate CAD layers
/// (`GEOMETRY`, `DIMENSIONS`, `TEXT`) that can be toggled in AutoCAD.
pub fn write_header_with_layers<W: Write>(
    w: &mut W,
    unit: Unit,
    extents: Option<([f64; 3], [f64; 3])>,
    layers: &[(&str, i32)],
) -> std::io::Result<DxfState> {
    let (buf, patches) = prepare_skeleton(render_skeleton(unit, layers));
    w.write_all(&buf)?;
    let mut state = DxfState {
        next_handle: FIRST_ENTITY_HANDLE,
        texture: None,
        bounds_min: [0.0; 3],
        bounds_max: [0.0; 3],
        has_bounds: false,
        bounds_locked: false,
        patches,
    };
    if let Some((min, max)) = extents {
        state.set_bounds(min, max);
    }
    Ok(state)
}

/// Reconstruct the state for a resumed conversion: the skeleton is
/// already in the partial file, so nothing is written; placeholder
/// offsets are recomputed by rendering the same skeleton (same unit,
/// same layers — the checkpoint fingerprint guarantees both), the
/// handle allocator resumes after the entities already written, and
/// bounds are restored from the checkpoint.
pub fn resumed_state(
    unit: Unit,
    layers: &[(&str, i32)],
    next_handle: u64,
    bounds: Option<([f64; 3], [f64; 3])>,
) -> DxfState {
    let (_, patches) = prepare_skeleton(render_skeleton(unit, layers));
    let mut state = DxfState {
        next_handle,
        texture: None,
        bounds_min: [0.0; 3],
        bounds_max: [0.0; 3],
        has_bounds: false,
        bounds_locked: false,
        patches,
    };
    state.restore_bounds(bounds);
    state
}

/// Pack an RGB triple into a DXF true-color integer (group code 420).
fn true_color(rgb: [u8; 3]) -> u32 {
    ((rgb[0] as u32) << 16) | ((rgb[1] as u32) << 8) | rgb[2] as u32
}

/// Common entity preamble: type, handle, owner, AcDbEntity subclass,
/// layer, and true color when present. Top-level entities are owned by
/// the `*Model_Space` block record.
fn entity_head<W: Write>(
    w: &mut W,
    state: &mut DxfState,
    entity: &str,
    layer: &str,
    color: Option<[u8; 3]>,
) -> std::io::Result<String> {
    entity_head_owned(w, state, entity, layer, color, MODEL_SPACE_HANDLE)
}

/// Like [`entity_head`], with an explicit owner (330). Polyface
/// `VERTEX` records must be owned by their `POLYLINE`'s handle, not by
/// `*Model_Space` — AutoCAD 2027 opened meshes whose vertices were
/// model-space-owned as a black screen (Wade's diagnostics,
/// 2026-12-21; the reference writer owns them by the polyline).
fn entity_head_owned<W: Write>(
    w: &mut W,
    state: &mut DxfState,
    entity: &str,
    layer: &str,
    color: Option<[u8; 3]>,
    owner: &str,
) -> std::io::Result<String> {
    let handle = state.handle();
    pair(w, 0, entity)?;
    pair(w, 5, &handle)?;
    pair(w, 330, owner)?;
    pair(w, 100, "AcDbEntity")?;
    pair(w, 8, layer)?;
    if let Some(rgb) = color {
        pair(w, 420, &true_color(rgb).to_string())?;
    }
    Ok(handle)
}

/// Per-entity data beyond geometry/color: layer, transparency, and
/// XDATA name=value pairs (scalar fields, IDs, UVs). XDATA is written
/// under the registered `SCANFORGE` APPID.
#[derive(Debug, Clone, Default)]
pub struct EntityExtras {
    /// Layer name (classification/material/EDGES/...); `None` = "0".
    pub layer: Option<String>,
    /// Alpha opacity 0-255; written as DXF transparency (440) when
    /// below 255.
    pub alpha: Option<u8>,
    /// XDATA entries as (name, value) text pairs.
    pub xdata: Vec<(String, String)>,
}

impl EntityExtras {
    fn layer(&self) -> &str {
        self.layer.as_deref().unwrap_or(LAYER)
    }
}

/// Sanitize a layer name for DXF: strip characters AutoCAD forbids in
/// layer names and cap length. Input-derived, so treat as untrusted.
pub fn sanitize_layer(name: &str) -> String {
    let clean: String = name
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '$' | '.') {
                c
            } else {
                '_'
            }
        })
        .take(255)
        .collect();
    if clean.is_empty() {
        LAYER.to_string()
    } else {
        clean
    }
}

/// Write transparency (440) + XDATA trailer for an entity. Must be
/// called after the entity's subclass geometry records.
fn entity_trailer<W: Write>(w: &mut W, extras: &EntityExtras) -> std::io::Result<()> {
    if let Some(alpha) = extras.alpha {
        if alpha < 255 {
            // 440: 0x02000000 | opacity byte.
            pair(w, 440, &(0x0200_0000u32 | alpha as u32).to_string())?;
        }
    }
    if !extras.xdata.is_empty() {
        pair(w, 1001, "SCANFORGE")?;
        for (name, value) in &extras.xdata {
            let clean_name: String = name
                .chars()
                .filter(|c| !matches!(c, '\n' | '\r' | '='))
                .take(64)
                .collect();
            let clean_value: String = value
                .chars()
                .filter(|c| !matches!(c, '\n' | '\r'))
                .take(240)
                .collect();
            pair(w, 1000, &format!("{clean_name}={clean_value}"))?;
        }
    }
    Ok(())
}

/// Write one `POINT` entity with layer/transparency/XDATA.
pub fn write_point_ex<W: Write>(
    w: &mut W,
    state: &mut DxfState,
    xyz: [f64; 3],
    color: Option<[u8; 3]>,
    extras: &EntityExtras,
) -> std::io::Result<()> {
    state.observe(xyz);
    entity_head(w, state, "POINT", extras.layer(), color)?;
    pair(w, 100, "AcDbPoint")?;
    pair(w, 10, &format_coord(xyz[0]))?;
    pair(w, 20, &format_coord(xyz[1]))?;
    pair(w, 30, &format_coord(xyz[2]))?;
    entity_trailer(w, extras)
}

/// Write one `LINE` entity with layer/transparency/XDATA (edges).
pub fn write_line_ex<W: Write>(
    w: &mut W,
    state: &mut DxfState,
    from: [f64; 3],
    to: [f64; 3],
    color: Option<[u8; 3]>,
    extras: &EntityExtras,
) -> std::io::Result<()> {
    state.observe(from);
    state.observe(to);
    entity_head(w, state, "LINE", extras.layer(), color)?;
    pair(w, 100, "AcDbLine")?;
    pair(w, 10, &format_coord(from[0]))?;
    pair(w, 20, &format_coord(from[1]))?;
    pair(w, 30, &format_coord(from[2]))?;
    pair(w, 11, &format_coord(to[0]))?;
    pair(w, 21, &format_coord(to[1]))?;
    pair(w, 31, &format_coord(to[2]))?;
    entity_trailer(w, extras)
}

/// Write one `3DFACE` entity: a single triangle/quad face with its
/// own true color, layer, transparency, and XDATA. Used when faces
/// carry per-face data a polyface cannot express per-face.
pub fn write_3dface<W: Write>(
    w: &mut W,
    state: &mut DxfState,
    corners: &[[f64; 3]],
    color: Option<[u8; 3]>,
    extras: &EntityExtras,
) -> std::io::Result<()> {
    debug_assert!(corners.len() == 3 || corners.len() == 4);
    for xyz in corners {
        state.observe(*xyz);
    }
    entity_head(w, state, "3DFACE", extras.layer(), color)?;
    pair(w, 100, "AcDbFace")?;
    let codes = [(10, 20, 30), (11, 21, 31), (12, 22, 32), (13, 23, 33)];
    for (i, (cx, cy, cz)) in codes.iter().enumerate() {
        let xyz = corners.get(i).copied().unwrap_or(corners[2]);
        pair(w, *cx, &format_coord(xyz[0]))?;
        pair(w, *cy, &format_coord(xyz[1]))?;
        pair(w, *cz, &format_coord(xyz[2]))?;
    }
    entity_trailer(w, extras)
}

/// Write one `POINT` entity (point-cloud output).
pub fn write_point<W: Write>(
    w: &mut W,
    state: &mut DxfState,
    xyz: [f64; 3],
    color: Option<[u8; 3]>,
) -> std::io::Result<()> {
    write_point_on_layer(w, state, xyz, color, LAYER)
}

/// Write one `POINT` entity on a named layer (views linework puts
/// projected points on `GEOMETRY`).
pub fn write_point_on_layer<W: Write>(
    w: &mut W,
    state: &mut DxfState,
    xyz: [f64; 3],
    color: Option<[u8; 3]>,
    layer: &str,
) -> std::io::Result<()> {
    state.observe(xyz);
    entity_head(w, state, "POINT", layer, color)?;
    pair(w, 100, "AcDbPoint")?;
    pair(w, 10, &format_coord(xyz[0]))?;
    pair(w, 20, &format_coord(xyz[1]))?;
    pair(w, 30, &format_coord(xyz[2]))?;
    Ok(())
}

/// Write one `LINE` entity on a named layer (view edges, section
/// segments, dimension/scale-bar geometry).
pub fn write_line<W: Write>(
    w: &mut W,
    state: &mut DxfState,
    from: [f64; 3],
    to: [f64; 3],
    color: Option<[u8; 3]>,
    layer: &str,
) -> std::io::Result<()> {
    state.observe(from);
    state.observe(to);
    entity_head(w, state, "LINE", layer, color)?;
    pair(w, 100, "AcDbLine")?;
    pair(w, 10, &format_coord(from[0]))?;
    pair(w, 20, &format_coord(from[1]))?;
    pair(w, 30, &format_coord(from[2]))?;
    pair(w, 11, &format_coord(to[0]))?;
    pair(w, 21, &format_coord(to[1]))?;
    pair(w, 31, &format_coord(to[2]))?;
    Ok(())
}

/// Horizontal text alignment for [`write_text`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TextAlign {
    /// Anchor at the left edge of the text.
    Left,
    /// Anchor at the horizontal center of the text.
    Center,
    /// Anchor at the right edge of the text.
    Right,
}

/// Write one `TEXT` entity on a named layer. `height` is in drawing
/// units (true scale, like all views geometry). The alignment point is
/// written in group codes 11/21/31 with the justification flags DXF
/// requires (72 = horizontal, 73 = vertical-middle) whenever the anchor
/// is not plain left-baseline.
pub fn write_text<W: Write>(
    w: &mut W,
    state: &mut DxfState,
    anchor: [f64; 3],
    height: f64,
    text: &str,
    align: TextAlign,
    layer: &str,
) -> std::io::Result<()> {
    state.observe(anchor);
    entity_head(w, state, "TEXT", layer, None)?;
    pair(w, 100, "AcDbText")?;
    pair(w, 10, &format_coord(anchor[0]))?;
    pair(w, 20, &format_coord(anchor[1]))?;
    pair(w, 30, &format_coord(anchor[2]))?;
    pair(w, 40, &format_coord(height))?;
    // DXF text cannot contain newlines; labels ScanForge generates never
    // do, but sanitize anyway because file-derived names reach here.
    let clean: String = text
        .chars()
        .map(|c| if c == '\n' || c == '\r' { ' ' } else { c })
        .collect();
    pair(w, 1, &clean)?;
    if align != TextAlign::Left {
        pair(
            w,
            72,
            match align {
                TextAlign::Center => "1",
                TextAlign::Right => "2",
                TextAlign::Left => "0",
            },
        )?;
        pair(w, 11, &format_coord(anchor[0]))?;
        pair(w, 21, &format_coord(anchor[1]))?;
        pair(w, 31, &format_coord(anchor[2]))?;
    }
    // DXF splits TEXT across two AcDbText subclass records; the second
    // marker is always written (the reference writer emits it even for
    // plain left-aligned text, with no group 7 style name — the
    // Standard style is the default), and the vertical justification
    // lives in the second record when the anchor is aligned.
    pair(w, 100, "AcDbText")?;
    if align != TextAlign::Left {
        pair(w, 73, "2")?; // vertical: middle
    }
    Ok(())
}

/// One face in a polyface chunk: 1-based local vertex indices (3 or 4 of
/// them; longer polygons are fan-triangulated by the converter) plus an
/// optional face color.
pub struct PolyfaceFace {
    /// Local 1-based vertex indices; `indices[3] == 0` marks a triangle.
    pub indices: [u32; 4],
    /// Face true color, if the source PLY carried per-face colors.
    pub color: Option<[u8; 3]>,
}

/// Write one polyface mesh entity: a `POLYLINE` header, one `VERTEX`
/// per vertex (with true color), one `VERTEX` per face (indices in
/// group codes 71–74), and `SEQEND`. Every record carries its own
/// handle/owner/subclass markers; `SEQEND` is owned by the `POLYLINE`.
///
/// `vertices` must contain at most [`MAX_POLYFACE_VERTICES`] entries
/// and every face index must reference them (1-based).
pub fn write_polyface<W: Write>(
    w: &mut W,
    state: &mut DxfState,
    vertices: &[([f64; 3], Option<[u8; 3]>)],
    faces: &[PolyfaceFace],
) -> std::io::Result<()> {
    debug_assert!(vertices.len() <= MAX_POLYFACE_VERTICES);
    for (xyz, _) in vertices {
        state.observe(*xyz);
    }
    let polyline_handle = entity_head(w, state, "POLYLINE", LAYER, None)?;
    pair(w, 100, "AcDbPolyFaceMesh")?;
    pair(w, 66, "1")?; // vertices follow
    pair(w, 10, "0")?;
    pair(w, 20, "0")?;
    pair(w, 30, "0")?;
    pair(w, 70, "64")?; // polyface mesh flag
    pair(w, 71, &vertices.len().to_string())?;
    pair(w, 72, &faces.len().to_string())?;
    for (xyz, color) in vertices {
        entity_head_owned(w, state, "VERTEX", LAYER, *color, &polyline_handle)?;
        pair(w, 100, "AcDbVertex")?;
        pair(w, 100, "AcDbPolyFaceMeshVertex")?;
        pair(w, 10, &format_coord(xyz[0]))?;
        pair(w, 20, &format_coord(xyz[1]))?;
        pair(w, 30, &format_coord(xyz[2]))?;
        pair(w, 70, "192")?; // 128 (polyface) + 64 (mesh vertex)
    }
    for face in faces {
        entity_head_owned(w, state, "VERTEX", LAYER, face.color, &polyline_handle)?;
        // Face records carry AcDbFaceRecord only — no AcDbVertex marker
        // (that extra marker was one of the entity-level defects
        // AutoCAD 2027 rejected; coordinate vertices above keep
        // AcDbVertex + AcDbPolyFaceMeshVertex).
        pair(w, 100, "AcDbFaceRecord")?;
        pair(w, 10, "0")?;
        pair(w, 20, "0")?;
        pair(w, 30, "0")?;
        pair(w, 70, "128")?; // polyface face record
        pair(w, 71, &face.indices[0].to_string())?;
        pair(w, 72, &face.indices[1].to_string())?;
        pair(w, 73, &face.indices[2].to_string())?;
        if face.indices[3] != 0 {
            pair(w, 74, &face.indices[3].to_string())?;
        }
    }
    let seqend_handle = state.handle();
    pair(w, 0, "SEQEND")?;
    pair(w, 5, &seqend_handle)?;
    pair(w, 330, &polyline_handle)?;
    pair(w, 100, "AcDbEntity")?;
    pair(w, 8, LAYER)?;
    Ok(())
}

/// Viewport framing for the `*Active` VPORT: center on the bounds,
/// height covering the model (the skeleton's aspect ratio is 1.34)
/// with a small margin, so the drawing opens with the model filling
/// the view. Degenerate bounds (a single point) get a unit height.
fn viewport_framing(min: [f64; 3], max: [f64; 3]) -> (f64, f64, f64) {
    let center_x = (min[0] + max[0]) / 2.0;
    let center_y = (min[1] + max[1]) / 2.0;
    let width = (max[0] - min[0]).abs();
    let height = (max[1] - min[1]).abs();
    let view_height = height.max(width / 1.34) * 1.15;
    (
        center_x,
        center_y,
        if view_height > 0.0 && view_height.is_finite() {
            view_height
        } else {
            1.0
        },
    )
}

/// MATERIAL object records for the texture, or empty. The handle is
/// allocated from the entity range so $HANDSEED stays ahead of it;
/// the ACAD_MATERIAL dictionary entry is spliced by the skeleton
/// template placeholders.
fn texture_material_records(state: &DxfState) -> String {
    let Some(texture) = &state.texture else {
        return String::new();
    };
    let clean: String = texture
        .chars()
        .filter(|c| !matches!(c, '\n' | '\r'))
        .take(512)
        .collect();
    format!(
        "  0\nMATERIAL\n  5\n{handle:X}\n102\n{{ACAD_REACTORS\n330\nE\n102\n}}\n330\nE\n100\nAcDbMaterial\n  1\nScanForgeTexture\n  2\nPLY texture (copied into the job folder; AutoCAD texture display on DXF mesh is fragile)\n 70\n0\n 40\n1.0\n 71\n1\n 41\n1.0\n 91\n-1023410177\n 42\n1.0\n 72\n2\n  3\n{clean}\n 73\n1\n 74\n1\n 75\n1\n 44\n0.5\n 73\n0\n 45\n1.0\n 46\n1.0\n 77\n1\n  4\n\n 78\n1\n 79\n1\n170\n1\n 48\n1.0\n171\n1\n  6\n\n172\n1\n173\n1\n174\n1\n140\n1.0\n141\n1.0\n175\n1\n  7\n\n176\n1\n177\n1\n178\n1\n143\n1.0\n179\n1\n  8\n\n270\n1\n271\n1\n",
        handle = state.next_handle
    )
}

/// Close ENTITIES, write OBJECTS and EOF, then patch the header/VPORT
/// placeholders with the final bounds and framing.
///
/// The writer must be seekable (a file or an in-memory cursor) for the
/// patch step; patching overwrites same-width text, so the byte count
/// the converter checkpointed stays exact.
pub fn write_footer<W: Write + Seek>(
    w: &mut CountingWriter<W>,
    state: &DxfState,
) -> std::io::Result<()> {
    let (min, max) = state.framing_bounds();
    pair(w, 0, "ENDSEC")?;
    let objects = dxf_skeleton::OBJECTS_SECTION
        .replace(
            "{{TEXTURE_MATERIAL_ENTRY}}",
            &if state.texture.is_some() {
                format!("  3\nScanForgeTexture\n350\n{:X}\n", state.next_handle)
            } else {
                String::new()
            },
        )
        .replace("{{TEXTURE_MATERIAL}}", &texture_material_records(state))
        .replace("{{EXTMIN_X}}", &format_coord(min[0]))
        .replace("{{EXTMIN_Y}}", &format_coord(min[1]))
        .replace("{{EXTMIN_Z}}", &format_coord(min[2]))
        .replace("{{EXTMAX_X}}", &format_coord(max[0]))
        .replace("{{EXTMAX_Y}}", &format_coord(max[1]))
        .replace("{{EXTMAX_Z}}", &format_coord(max[2]));
    w.write_all(objects.as_bytes())?;
    pair(w, 0, "EOF")?;
    w.flush()?;

    // Limits: bounds in XY, expanded a hair when degenerate so
    // LIMMIN < LIMMAX always holds.
    let mut lim_min = [min[0], min[1]];
    let mut lim_max = [max[0], max[1]];
    for axis in 0..2 {
        if lim_max[axis] <= lim_min[axis] {
            lim_min[axis] -= 0.5;
            lim_max[axis] += 0.5;
        }
    }
    let (center_x, center_y, view_height) = viewport_framing(min, max);

    let inner = w.inner_mut();
    for (offset, patch) in &state.patches {
        if matches!(patch, Patch::Handseed) {
            // $HANDSEED is the actual next free handle (entity handles
            // allocate from 0x100 up; skeleton/layer handles are below
            // that), right-aligned hex in the fixed-width slot.
            inner.seek(SeekFrom::Start(*offset))?;
            let seed = state.next_handle + u64::from(state.texture.is_some());
            inner.write_all(format!("{:>PATCH_WIDTH$X}", seed).as_bytes())?;
            continue;
        }
        let value = match patch {
            Patch::ExtMin(axis) => min[*axis],
            Patch::ExtMax(axis) => max[*axis],
            Patch::LimMin(axis) => lim_min[*axis],
            Patch::LimMax(axis) => lim_max[*axis],
            Patch::ViewportCenterX => center_x,
            Patch::ViewportCenterY => center_y,
            Patch::ViewportHeight => view_height,
            Patch::Handseed => unreachable!("patched above"),
        };
        inner.seek(SeekFrom::Start(*offset))?;
        inner.write_all(format_patch(value).as_bytes())?;
    }
    inner.seek(SeekFrom::End(0))?;
    inner.flush()
}
