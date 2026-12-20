//! Minimal, streaming DXF writer.
//!
//! DXF is a text format of group-code/value pairs, one per line. PlyForge
//! writes the smallest structure AutoCAD (and every other DXF reader)
//! accepts happily:
//!
//! * `HEADER` with `$ACADVER` (AC1021 / AutoCAD 2007, old enough for any
//!   reader, new enough for true color), `$INSUNITS` (the declared unit),
//!   `$MEASUREMENT`, and `$EXTMIN`/`$EXTMAX` when known.
//! * `TABLES` with a single layer `0` (plus the required `LTYPE` and
//!   `STYLE` entries some strict readers insist on).
//! * `ENTITIES`: `POINT` entities for point clouds; `POLYLINE` polyface
//!   meshes (vertex `VERTEX` records followed by face `VERTEX` records,
//!   closed by `SEQEND`) for meshes. True color rides in group code 420.
//! * `EOF`.
//!
//! Honest limits, documented for users in the README and repeated in the
//! conversion summary: DXF mesh/point entities cannot store vertex
//! normals, UV texture coordinates, or alpha. Geometry and true color
//! are preserved exactly.
//!
//! Polyface note: face records reference vertices by 1-based index within
//! their own `POLYLINE`, and several readers treat those indices as
//! 16-bit. PlyForge therefore splits large meshes into multiple polyface
//! entities of at most [`MAX_POLYFACE_VERTICES`] vertices each, so output
//! opens correctly everywhere instead of only in tolerant readers.

use std::io::Write;

use crate::units::Unit;

/// Maximum vertices in one polyface entity (safely under the 16-bit index
/// ceiling some DXF readers enforce).
pub const MAX_POLYFACE_VERTICES: usize = 30_000;

/// Layer every PlyForge entity is written to.
pub const LAYER: &str = "0";

/// Counting writer wrapper: the converter checkpoints `bytes_written` so
/// a resumed run can truncate the partial output to exactly the last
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
    /// checkpointing).
    pub fn inner_mut(&mut self) -> &mut W {
        &mut self.inner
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
/// which is exactly what DXF wants. Negative zero is normalized so output
/// does not contain the confusing `-0`.
pub fn format_coord(value: f64) -> String {
    if value == 0.0 {
        "0".to_string()
    } else {
        format!("{value}")
    }
}

/// Write one group-code/value pair (`code\nvalue\n`). Codes are
/// right-aligned in a 3-character field, per DXF convention.
fn pair<W: Write>(w: &mut W, code: i32, value: &str) -> std::io::Result<()> {
    writeln!(w, "{code:>3}")?;
    writeln!(w, "{value}")
}

/// Write the DXF header + tables and open the ENTITIES section.
///
/// `extents` is `(min, max)` in output units when known up front (point
/// clouds and meshes both learn extents during the vertex pass, but the
/// header must be written before entities stream; the converter passes
/// extents only when resuming is not a concern... in practice it passes
/// `None` and AutoCAD recomputes extents on open — the variables are a
/// hint, not a requirement).
pub fn write_header<W: Write>(
    w: &mut W,
    unit: Unit,
    extents: Option<([f64; 3], [f64; 3])>,
) -> std::io::Result<()> {
    pair(w, 0, "SECTION")?;
    pair(w, 2, "HEADER")?;
    pair(w, 9, "$ACADVER")?;
    pair(w, 1, "AC1021")?;
    pair(w, 9, "$INSUNITS")?;
    pair(w, 70, &unit.insunits_code().to_string())?;
    pair(w, 9, "$MEASUREMENT")?;
    pair(w, 70, if unit.is_metric() { "1" } else { "0" })?;
    if let Some((min, max)) = extents {
        pair(w, 9, "$EXTMIN")?;
        pair(w, 10, &format_coord(min[0]))?;
        pair(w, 20, &format_coord(min[1]))?;
        pair(w, 30, &format_coord(min[2]))?;
        pair(w, 9, "$EXTMAX")?;
        pair(w, 10, &format_coord(max[0]))?;
        pair(w, 20, &format_coord(max[1]))?;
        pair(w, 30, &format_coord(max[2]))?;
    }
    pair(w, 0, "ENDSEC")?;

    // Minimal tables: linetype + layer + style. Some readers reject DXF
    // files whose ENTITIES reference layer "0" without a LAYER table.
    pair(w, 0, "SECTION")?;
    pair(w, 2, "TABLES")?;

    pair(w, 0, "TABLE")?;
    pair(w, 2, "LTYPE")?;
    pair(w, 70, "1")?;
    pair(w, 0, "LTYPE")?;
    pair(w, 2, "Continuous")?;
    pair(w, 70, "0")?;
    pair(w, 3, "Solid line")?;
    pair(w, 72, "65")?;
    pair(w, 73, "0")?;
    pair(w, 40, "0")?;
    pair(w, 0, "ENDTAB")?;

    pair(w, 0, "TABLE")?;
    pair(w, 2, "LAYER")?;
    pair(w, 70, "1")?;
    pair(w, 0, "LAYER")?;
    pair(w, 2, LAYER)?;
    pair(w, 70, "0")?;
    pair(w, 62, "7")?;
    pair(w, 6, "Continuous")?;
    pair(w, 0, "ENDTAB")?;

    pair(w, 0, "TABLE")?;
    pair(w, 2, "STYLE")?;
    pair(w, 70, "1")?;
    pair(w, 0, "STYLE")?;
    pair(w, 2, "Standard")?;
    pair(w, 70, "0")?;
    pair(w, 40, "0")?;
    pair(w, 41, "1")?;
    pair(w, 50, "0")?;
    pair(w, 71, "0")?;
    pair(w, 42, "0.2")?;
    pair(w, 3, "txt")?;
    pair(w, 4, "")?;
    pair(w, 0, "ENDTAB")?;

    pair(w, 0, "ENDSEC")?;

    pair(w, 0, "SECTION")?;
    pair(w, 2, "ENTITIES")?;
    Ok(())
}

/// Pack an RGB triple into a DXF true-color integer (group code 420).
fn true_color(rgb: [u8; 3]) -> u32 {
    ((rgb[0] as u32) << 16) | ((rgb[1] as u32) << 8) | rgb[2] as u32
}

/// Write one `POINT` entity (point-cloud output).
pub fn write_point<W: Write>(
    w: &mut W,
    xyz: [f64; 3],
    color: Option<[u8; 3]>,
) -> std::io::Result<()> {
    pair(w, 0, "POINT")?;
    pair(w, 8, LAYER)?;
    if let Some(rgb) = color {
        pair(w, 420, &true_color(rgb).to_string())?;
    }
    pair(w, 10, &format_coord(xyz[0]))?;
    pair(w, 20, &format_coord(xyz[1]))?;
    pair(w, 30, &format_coord(xyz[2]))?;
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

/// Write one polyface mesh entity: a `POLYLINE` header, one `VERTEX` per
/// vertex (with true color), one `VERTEX` per face (indices in group
/// codes 71–74), and `SEQEND`.
///
/// `vertices` must contain at most [`MAX_POLYFACE_VERTICES`] entries and
/// every face index must reference them (1-based).
pub fn write_polyface<W: Write>(
    w: &mut W,
    vertices: &[([f64; 3], Option<[u8; 3]>)],
    faces: &[PolyfaceFace],
) -> std::io::Result<()> {
    debug_assert!(vertices.len() <= MAX_POLYFACE_VERTICES);
    pair(w, 0, "POLYLINE")?;
    pair(w, 8, LAYER)?;
    pair(w, 66, "1")?; // vertices follow
    pair(w, 10, "0")?;
    pair(w, 20, "0")?;
    pair(w, 30, "0")?;
    pair(w, 70, "64")?; // polyface mesh flag
    pair(w, 71, &vertices.len().to_string())?;
    pair(w, 72, &faces.len().to_string())?;
    for (xyz, color) in vertices {
        pair(w, 0, "VERTEX")?;
        pair(w, 8, LAYER)?;
        if let Some(rgb) = color {
            pair(w, 420, &true_color(*rgb).to_string())?;
        }
        pair(w, 10, &format_coord(xyz[0]))?;
        pair(w, 20, &format_coord(xyz[1]))?;
        pair(w, 30, &format_coord(xyz[2]))?;
        pair(w, 70, "192")?; // 128 (polyface) + 64 (mesh vertex)
    }
    for face in faces {
        pair(w, 0, "VERTEX")?;
        pair(w, 8, LAYER)?;
        if let Some(rgb) = face.color {
            pair(w, 420, &true_color(rgb).to_string())?;
        }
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
    pair(w, 0, "SEQEND")?;
    pair(w, 8, LAYER)?;
    Ok(())
}

/// Close the ENTITIES section and end the file.
pub fn write_footer<W: Write>(w: &mut W) -> std::io::Result<()> {
    pair(w, 0, "ENDSEC")?;
    pair(w, 0, "EOF")?;
    Ok(())
}
