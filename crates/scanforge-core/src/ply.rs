//! Streaming PLY reader (ASCII and binary, little- and big-endian).
//!
//! Design constraints, in order:
//!
//! 1. **Bounded memory.** Records are read in chunks; the whole file is
//!    never loaded. A multi-gigabyte scan converts in the same RAM as a
//!    kilobyte test file (plus whatever `--reduce` clustering needs, which
//!    is proportional to the *target* size, not the input).
//! 2. **Untrusted input.** Every count, length, and index from the file is
//!    range-checked before it sizes an allocation or an offset. Header
//!    size, line length, element/property counts, list lengths, and face
//!    indices all have hard caps, and violations produce descriptive
//!    errors naming the element, record index, and byte offset.
//! 3. **Resumable.** The reader tracks absolute byte offsets exactly, so
//!    the converter can checkpoint "next record starts at byte N" and a
//!    later run can seek straight there.
//!
//! PLY recap: a text header (`ply`, `format ...`, `element name count`,
//! `property type name`, `property list count_type item_type name`,
//! `end_header`) followed by the element records in header order. A
//! `vertex` element with `x/y/z` is required; a `face` element with a
//! list property (`vertex_indices`) makes it a mesh, otherwise it is a
//! point cloud.

use std::io::{Read, Seek, SeekFrom};

use crate::error::{input_io_error, ErrorKind, PlyError, Result};

/// Hard cap on header size. Real headers are a few hundred bytes; anything
/// approaching this is corrupt or hostile.
const MAX_HEADER_BYTES: u64 = 1 << 20;
/// Hard cap on one ASCII record line.
const MAX_LINE_BYTES: usize = 16 << 20;
/// Hard caps on header structure counts.
const MAX_ELEMENTS: usize = 1024;
const MAX_PROPERTIES: usize = 4096;
/// Hard cap on one list property's length (a face with more indices than
/// this is not a face).
const MAX_LIST_LEN: u64 = 10_000_000;
/// Sanity cap on declared element counts (10^12 records cannot exist in
/// any real file; larger claims are corrupt headers).
const MAX_ELEMENT_COUNT: u64 = 1_000_000_000_000;

/// PLY data encoding from the `format` header line.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PlyFormat {
    /// Text records, whitespace-separated, one record per line.
    Ascii,
    /// Binary records, little-endian.
    BinaryLittleEndian,
    /// Binary records, big-endian.
    BinaryBigEndian,
}

impl PlyFormat {
    /// Human name for summaries and errors.
    pub fn name(self) -> &'static str {
        match self {
            PlyFormat::Ascii => "ASCII",
            PlyFormat::BinaryLittleEndian => "binary little-endian",
            PlyFormat::BinaryBigEndian => "binary big-endian",
        }
    }

    fn is_binary(self) -> bool {
        self != PlyFormat::Ascii
    }

    fn big_endian(self) -> bool {
        self == PlyFormat::BinaryBigEndian
    }
}

/// Scalar property types in PLY (both the classic names — `uchar`,
/// `float` — and the sized names — `uint8`, `float32` — are accepted).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ScalarType {
    /// Signed 8-bit (`char` / `int8`).
    I8,
    /// Unsigned 8-bit (`uchar` / `uint8`).
    U8,
    /// Signed 16-bit (`short` / `int16`).
    I16,
    /// Unsigned 16-bit (`ushort` / `uint16`).
    U16,
    /// Signed 32-bit (`int` / `int32`).
    I32,
    /// Unsigned 32-bit (`uint` / `uint32`).
    U32,
    /// 32-bit float (`float` / `float32`).
    F32,
    /// 64-bit float (`double` / `float64`).
    F64,
}

impl ScalarType {
    fn parse(name: &str) -> Option<ScalarType> {
        Some(match name {
            "char" | "int8" => ScalarType::I8,
            "uchar" | "uint8" => ScalarType::U8,
            "short" | "int16" => ScalarType::I16,
            "ushort" | "uint16" => ScalarType::U16,
            "int" | "int32" => ScalarType::I32,
            "uint" | "uint32" => ScalarType::U32,
            "float" | "float32" => ScalarType::F32,
            "double" | "float64" => ScalarType::F64,
            _ => return None,
        })
    }

    /// Encoded size in binary PLY.
    pub fn size(self) -> usize {
        match self {
            ScalarType::I8 | ScalarType::U8 => 1,
            ScalarType::I16 | ScalarType::U16 => 2,
            ScalarType::I32 | ScalarType::U32 | ScalarType::F32 => 4,
            ScalarType::F64 => 8,
        }
    }

    fn is_float(self) -> bool {
        matches!(self, ScalarType::F32 | ScalarType::F64)
    }
}

/// One property of an element: either a scalar or a variable-length list.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Property {
    /// `property <type> <name>`
    Scalar {
        /// Value type.
        ty: ScalarType,
        /// Property name (`x`, `red`, `nx`, ...).
        name: String,
    },
    /// `property list <count_type> <item_type> <name>`
    List {
        /// Type of the leading count.
        count_ty: ScalarType,
        /// Type of each item.
        item_ty: ScalarType,
        /// Property name (`vertex_indices`, ...).
        name: String,
    },
}

impl Property {
    /// The property's name regardless of kind.
    pub fn name(&self) -> &str {
        match self {
            Property::Scalar { name, .. } | Property::List { name, .. } => name,
        }
    }
}

/// One `element` declaration: a named run of `count` records.
#[derive(Debug, Clone)]
pub struct Element {
    /// Element name (`vertex`, `face`, or something application-specific).
    pub name: String,
    /// Declared record count.
    pub count: u64,
    /// Properties in record order.
    pub properties: Vec<Property>,
}

impl Element {
    /// Binary record size if every property is scalar (fixed-size
    /// records can be skipped with a seek and read in bulk).
    pub fn fixed_record_size(&self) -> Option<usize> {
        let mut total = 0usize;
        for prop in &self.properties {
            match prop {
                Property::Scalar { ty, .. } => total += ty.size(),
                Property::List { .. } => return None,
            }
        }
        Some(total)
    }

    /// Index of the scalar property with this name, if present.
    fn scalar_index(&self, name: &str) -> Option<usize> {
        self.properties
            .iter()
            .position(|p| matches!(p, Property::Scalar { name: n, .. } if n == name))
    }

    fn scalar_type(&self, index: usize) -> ScalarType {
        match &self.properties[index] {
            Property::Scalar { ty, .. } => *ty,
            Property::List { .. } => unreachable!("scalar_index only finds scalars"),
        }
    }
}

/// Parsed PLY header plus the derived facts the converter needs.
#[derive(Debug, Clone)]
pub struct Header {
    /// Data encoding.
    pub format: PlyFormat,
    /// Elements in file order.
    pub elements: Vec<Element>,
    /// `comment` / `obj_info` lines, preserved for the summary.
    pub comments: Vec<String>,
    /// Absolute byte offset where record data begins.
    pub data_offset: u64,
    /// FNV-1a hash of the raw header bytes; part of checkpoint identity.
    pub header_hash: u64,
    /// Index into `elements` of the `vertex` element.
    pub vertex_element: usize,
    /// Index into `elements` of the `face` element, if any.
    pub face_element: Option<usize>,
}

impl Header {
    /// Units explicitly declared in a header comment (`units: meters`,
    /// `unit: ft`, `units = m`), or `None` when the file declares none
    /// or its declarations conflict/are ambiguous. See
    /// [`crate::units::declared_units_from_comments`]; magnitude is
    /// never guessed. Front-ends surface this via
    /// [`crate::HeaderInfo::declared_units`].
    pub fn declared_units(&self) -> Option<crate::units::Unit> {
        crate::units::declared_units_from_comments(&self.comments)
    }

    /// Declared vertex count.
    pub fn vertex_count(&self) -> u64 {
        self.elements[self.vertex_element].count
    }

    /// Declared face count (0 for point clouds).
    pub fn face_count(&self) -> u64 {
        self.face_element
            .map(|i| self.elements[i].count)
            .unwrap_or(0)
    }

    /// True when the file is a mesh (has faces), false for point cloud.
    pub fn is_mesh(&self) -> bool {
        self.face_element.is_some() && self.face_count() > 0
    }

    /// True when vertices carry red/green/blue color properties.
    pub fn has_vertex_color(&self) -> bool {
        let v = &self.elements[self.vertex_element];
        color_indices(v).is_some()
    }

    /// True when faces carry red/green/blue color properties.
    pub fn has_face_color(&self) -> bool {
        self.face_element
            .map(|i| color_indices(&self.elements[i]).is_some())
            .unwrap_or(false)
    }

    /// True when vertices carry `nx`/`ny`/`nz` normals.
    pub fn has_normals(&self) -> bool {
        let v = &self.elements[self.vertex_element];
        ["nx", "ny", "nz"]
            .iter()
            .all(|n| v.scalar_index(n).is_some())
    }

    /// True when vertices carry texture coordinates.
    pub fn has_uv(&self) -> bool {
        let v = &self.elements[self.vertex_element];
        let has = |names: &[&str]| names.iter().any(|n| v.scalar_index(n).is_some());
        has(&["u", "s", "texture_u"]) && has(&["v", "t", "texture_v"])
    }

    /// True when vertices or faces carry an alpha property.
    pub fn has_alpha(&self) -> bool {
        let has = |el: &Element| {
            el.scalar_index("alpha").is_some() || el.scalar_index("diffuse_alpha").is_some()
        };
        has(&self.elements[self.vertex_element])
            || self
                .face_element
                .map(|i| has(&self.elements[i]))
                .unwrap_or(false)
    }

    /// Index of the `edge` element, if present (vertex1/vertex2 pairs).
    pub fn edge_element(&self) -> Option<usize> {
        self.elements.iter().position(|e| e.name == "edge")
    }

    /// Texture image named by a `comment TextureFile <image>` header
    /// line (the Metashape/Geomagic convention), if declared. Only the
    /// file name is returned; callers must treat it as untrusted and
    /// never follow directory components out of the input folder.
    pub fn texture_file(&self) -> Option<String> {
        for comment in &self.comments {
            let text = comment.strip_prefix("comment").unwrap_or(comment).trim();
            if let Some(rest) = text.strip_prefix("TextureFile") {
                let name = rest.trim().trim_matches('"');
                if !name.is_empty() && name.len() <= 512 {
                    return Some(name.to_string());
                }
            }
        }
        None
    }

    /// Scalar property names on vertex/face elements that ScanForge
    /// carries as DXF XDATA (everything except coordinates, color,
    /// alpha, UVs, and normals, which have their own handling).
    pub fn scalar_field_names(&self) -> Vec<String> {
        let mut names = Vec::new();
        for (i, el) in self.elements.iter().enumerate() {
            if i != self.vertex_element && Some(i) != self.face_element {
                continue;
            }
            for prop in &el.properties {
                if let Property::Scalar { name, .. } = prop {
                    if !is_reserved_property(name) && !names.contains(name) {
                        names.push(name.clone());
                    }
                }
            }
        }
        names
    }

    /// Names of input data DXF cannot carry, for the honest-limits
    /// note in the conversion report. Since ScanForge 1.0 this is
    /// short: face/vertex color, alpha, classification/material
    /// layers, scalar fields and IDs (XDATA), edges, UVs (XDATA +
    /// MATERIAL texture), and header metadata all convert. What
    /// remains: vertex normals (report-only; DXF derives shading
    /// normals) and non-geometry elements other than `edge`.
    pub fn data_dxf_cannot_carry(&self) -> Vec<String> {
        let mut dropped = Vec::new();
        let v = &self.elements[self.vertex_element];
        let names: Vec<&str> = v.properties.iter().map(|p| p.name()).collect();
        if names.iter().any(|n| matches!(*n, "nx" | "ny" | "nz")) {
            dropped.push(
                "vertex normals (DXF mesh/point entities have nowhere to store them;                  AutoCAD derives shading normals from the geometry)"
                    .into(),
            );
        }
        for (i, el) in self.elements.iter().enumerate() {
            if i != self.vertex_element && Some(i) != self.face_element && el.name != "edge" {
                dropped.push(format!(
                    "element \"{}\" ({} records; no DXF equivalent)",
                    el.name, el.count
                ));
            }
        }
        dropped
    }
}

/// Indices of the red/green/blue scalar properties, accepting both the
/// plain (`red`) and diffuse (`diffuse_red`) spellings.
fn color_indices(element: &Element) -> Option<(usize, usize, usize)> {
    let find = |plain: &str, diffuse: &str| {
        element
            .scalar_index(plain)
            .or_else(|| element.scalar_index(diffuse))
    };
    Some((
        find("red", "diffuse_red")?,
        find("green", "diffuse_green")?,
        find("blue", "diffuse_blue")?,
    ))
}

/// Property names with dedicated handling (not XDATA scalar fields).
pub fn is_reserved_property(name: &str) -> bool {
    matches!(
        name,
        "x" | "y"
            | "z"
            | "red"
            | "green"
            | "blue"
            | "diffuse_red"
            | "diffuse_green"
            | "diffuse_blue"
            | "alpha"
            | "diffuse_alpha"
            | "nx"
            | "ny"
            | "nz"
            | "u"
            | "v"
            | "s"
            | "t"
            | "texture_u"
            | "texture_v"
            | "vertex1"
            | "vertex2"
    )
}

/// Classification/material property names that become DXF layers.
pub fn is_layer_property(name: &str) -> bool {
    matches!(
        name,
        "classification" | "class" | "material" | "material_index" | "material_id"
    )
}

/// One vertex: position, optional true color/alpha/UV, and every
/// other scalar property (scalar fields, classification, IDs) kept
/// for XDATA/layer conversion.
#[derive(Debug, Clone, Default)]
pub struct Vertex {
    /// X coordinate (unscaled, as stored in the PLY).
    pub x: f64,
    /// Y coordinate.
    pub y: f64,
    /// Z coordinate.
    pub z: f64,
    /// True color if the PLY carries vertex colors.
    pub color: Option<[u8; 3]>,
    /// Alpha (opacity) 0-255 if the PLY carries it.
    pub alpha: Option<u8>,
    /// Texture coordinates if the PLY carries UVs.
    pub uv: Option<[f64; 2]>,
    /// Vertex normal (`nx`/`ny`/`nz`) if the PLY carries normals.
    /// DXF output cannot store these (report-only there), but the
    /// Stage B hub formats (OBJ/GLB/E57) carry them.
    pub normal: Option<[f64; 3]>,
    /// All other scalar properties, in header order.
    pub extras: Vec<(String, ScalarValue)>,
}

impl Vertex {
    /// Value of a classification/material property, for layer naming.
    pub fn layer_value(&self) -> Option<(String, ScalarValue)> {
        self.extras
            .iter()
            .find(|(n, _)| is_layer_property(n))
            .cloned()
    }
}

/// One face: vertex indices (0-based, as stored) plus optional face color.
#[derive(Debug, Clone, Default)]
pub struct Face {
    /// Vertex indices in winding order.
    pub indices: Vec<u32>,
    /// Face true color if the PLY carries per-face colors.
    pub color: Option<[u8; 3]>,
    /// Face alpha (opacity) 0-255 if present.
    pub alpha: Option<u8>,
    /// Per-corner texture coordinates (`texcoord` list), if present.
    pub texcoords: Vec<f64>,
    /// All other scalar properties, in header order.
    pub extras: Vec<(String, ScalarValue)>,
}

impl Face {
    /// Value of a classification/material property, for layer naming.
    pub fn layer_value(&self) -> Option<(String, ScalarValue)> {
        self.extras
            .iter()
            .find(|(n, _)| is_layer_property(n))
            .cloned()
    }
}

/// One `edge` element record: two vertex indices plus color/alpha/
/// scalar properties.
#[derive(Debug, Clone, Default)]
pub struct Edge {
    /// First vertex index.
    pub a: u32,
    /// Second vertex index.
    pub b: u32,
    /// True color if present.
    pub color: Option<[u8; 3]>,
    /// Alpha (opacity) 0-255 if present.
    pub alpha: Option<u8>,
    /// All other scalar properties, in header order.
    pub extras: Vec<(String, ScalarValue)>,
}

/// Buffered, offset-tracking byte source over any `Read + Seek` (a file
/// for desktop/CLI, an in-memory cursor for the web version).
///
/// The absolute-offset bookkeeping is what makes checkpoint/resume exact:
/// [`Source::tell`] always reports the offset of the next unread byte,
/// regardless of buffering.
pub struct Source<R: Read + Seek> {
    inner: R,
    buf: Vec<u8>,
    /// Index of the next unread byte in `buf`.
    pos: usize,
    /// Number of valid bytes in `buf`.
    len: usize,
    /// Absolute file offset of `buf[0]`.
    buf_abs: u64,
    /// Display name for error messages (usually the input path).
    label: String,
}

impl<R: Read + Seek> Source<R> {
    /// Wrap `inner`; `label` names the input in error messages.
    pub fn new(inner: R, label: impl Into<String>) -> Self {
        Source {
            inner,
            buf: vec![0u8; 256 * 1024],
            pos: 0,
            len: 0,
            buf_abs: 0,
            label: label.into(),
        }
    }

    /// Absolute offset of the next unread byte.
    pub fn tell(&self) -> u64 {
        self.buf_abs + self.pos as u64
    }

    /// Seek to an absolute offset, discarding the buffer.
    pub fn seek_abs(&mut self, offset: u64) -> Result<()> {
        self.inner
            .seek(SeekFrom::Start(offset))
            .map_err(|e| input_io_error(&self.label, &e))?;
        self.buf_abs = offset;
        self.pos = 0;
        self.len = 0;
        Ok(())
    }

    fn fill(&mut self) -> Result<usize> {
        if self.pos < self.len {
            return Ok(self.len - self.pos);
        }
        self.buf_abs += self.len as u64;
        self.pos = 0;
        self.len = self
            .inner
            .read(&mut self.buf)
            .map_err(|e| input_io_error(&self.label, &e))?;
        Ok(self.len)
    }

    /// Read exactly `out.len()` bytes. Returns `Ok(false)` on clean EOF
    /// before the first byte; a partial read is a truncation error
    /// described by the caller via `what` (element/record context).
    pub fn read_exact_or_eof(&mut self, out: &mut [u8]) -> Result<bool> {
        let mut filled = 0;
        while filled < out.len() {
            if self.pos >= self.len && self.fill()? == 0 {
                if filled == 0 {
                    return Ok(false);
                }
                // Partial record: caller turns this into a truncated-PLY
                // error with element context. Signal via a short read by
                // zero-filling the rest is wrong; instead report EOF and
                // let the caller compare counts. We encode partiality by
                // returning an InvalidPly here with offset detail.
                return Err(PlyError::new(
                    ErrorKind::TruncatedPly,
                    format!(
                        "{} ends mid-record at byte {} ({} of {} bytes present). The \
                         file is truncated — likely an incomplete export or download. \
                         Re-export or re-download it and try again; no output was \
                         finalized.",
                        self.label,
                        self.tell(),
                        filled,
                        out.len()
                    ),
                ));
            }
            let available = self.len - self.pos;
            let take = available.min(out.len() - filled);
            out[filled..filled + take].copy_from_slice(&self.buf[self.pos..self.pos + take]);
            self.pos += take;
            filled += take;
        }
        Ok(true)
    }

    /// Read one line (without the newline) into `out`. Returns false at
    /// clean EOF. Lines longer than the cap are an invalid-PLY error.
    pub fn read_line(&mut self, out: &mut Vec<u8>) -> Result<bool> {
        out.clear();
        loop {
            if self.pos >= self.len && self.fill()? == 0 {
                return Ok(!out.is_empty());
            }
            let slice = &self.buf[self.pos..self.len];
            match slice.iter().position(|&b| b == b'\n') {
                Some(i) => {
                    out.extend_from_slice(&slice[..i]);
                    self.pos += i + 1;
                    if out.last() == Some(&b'\r') {
                        out.pop();
                    }
                    return Ok(true);
                }
                None => {
                    out.extend_from_slice(slice);
                    self.pos = self.len;
                    if out.len() > MAX_LINE_BYTES {
                        return Err(PlyError::invalid_ply(format!(
                            "{} has a line longer than {} bytes near byte {}. That is \
                             not a plausible PLY record — the file is corrupt, or it is \
                             not a PLY file at all.",
                            self.label,
                            MAX_LINE_BYTES,
                            self.tell()
                        )));
                    }
                }
            }
        }
    }

    /// Skip `count` bytes forward (seek when the skip leaves the buffer).
    pub fn skip(&mut self, count: u64) -> Result<()> {
        let buffered = (self.len - self.pos) as u64;
        if count <= buffered {
            self.pos += count as usize;
            Ok(())
        } else {
            let target = self.tell() + count;
            self.seek_abs(target)
        }
    }
}

/// A scalar value read from a record, before interpretation.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum ScalarValue {
    /// Integer-typed property value.
    Int(i64),
    /// Float-typed property value.
    Float(f64),
}

impl ScalarValue {
    /// Numeric value as f64.
    pub fn as_f64(self) -> f64 {
        match self {
            ScalarValue::Int(i) => i as f64,
            ScalarValue::Float(f) => f,
        }
    }

    /// Numeric value truncated to i64.
    pub fn as_i64(self) -> i64 {
        match self {
            ScalarValue::Int(i) => i,
            ScalarValue::Float(f) => f as i64,
        }
    }

    /// Interpret as a color channel, honoring the stored type: floats are
    /// 0.0–1.0, bytes are 0–255, wider ints are scaled down.
    fn as_color_channel(self, ty: ScalarType) -> u8 {
        match ty {
            ScalarType::F32 | ScalarType::F64 => {
                (self.as_f64().clamp(0.0, 1.0) * 255.0).round() as u8
            }
            ScalarType::U16 | ScalarType::I32 | ScalarType::U32 => {
                (self.as_i64().clamp(0, 65535) / 257) as u8
            }
            _ => self.as_i64().clamp(0, 255) as u8,
        }
    }
}

/// Build the extras/alpha/UV/normal set from a record's scalar values.
/// `values[i]` corresponds to `element.properties[i]`; list properties
/// carry a placeholder and are skipped.
#[allow(clippy::type_complexity)]
fn record_extras(
    element: &Element,
    values: &[Option<ScalarValue>],
) -> (
    Option<u8>,
    Option<[f64; 2]>,
    Option<[f64; 3]>,
    Vec<(String, ScalarValue)>,
) {
    let mut alpha = None;
    let mut uv_u = None;
    let mut uv_v = None;
    let mut normal = [None, None, None];
    let mut extras = Vec::new();
    for (i, prop) in element.properties.iter().enumerate() {
        let Property::Scalar { ty, name } = prop else {
            continue;
        };
        let Some(value) = values.get(i).copied().flatten() else {
            continue;
        };
        match name.as_str() {
            "alpha" | "diffuse_alpha" => {
                alpha = Some(value.as_color_channel(*ty));
            }
            "u" | "s" | "texture_u" => uv_u = Some(value.as_f64()),
            "v" | "t" | "texture_v" => uv_v = Some(value.as_f64()),
            "nx" => normal[0] = Some(value.as_f64()),
            "ny" => normal[1] = Some(value.as_f64()),
            "nz" => normal[2] = Some(value.as_f64()),
            _ if is_reserved_property(name) => {}
            _ => extras.push((name.clone(), value)),
        }
    }
    let uv = match (uv_u, uv_v) {
        (Some(u), Some(v)) => Some([u, v]),
        _ => None,
    };
    let normal = match normal {
        [Some(x), Some(y), Some(z)] => Some([x, y, z]),
        _ => None,
    };
    (alpha, uv, normal, extras)
}

/// Streaming PLY reader. After [`PlyReader::open`], call
/// [`PlyReader::seek_element`] then read that element's records in chunks
/// with [`PlyReader::read_vertex_chunk`] / [`PlyReader::read_face_chunk`],
/// or skip whole elements with [`PlyReader::skip_element`].
pub struct PlyReader<R: Read + Seek> {
    src: Source<R>,
    /// Parsed header.
    pub header: Header,
    /// Element currently positioned for reading, and next record index.
    current_element: Option<usize>,
    current_index: u64,
    // Precomputed vertex property layout.
    v_x: usize,
    v_y: usize,
    v_z: usize,
    v_color: Option<(usize, usize, usize)>,
    // Precomputed face layout.
    f_list: Option<usize>,
    f_color: Option<(usize, usize, usize)>,
    /// Scratch buffers reused across records (no per-record allocation).
    line: Vec<u8>,
    record: Vec<u8>,
}

impl<R: Read + Seek> PlyReader<R> {
    /// Parse and validate the header. The reader is left positioned at
    /// the first record; use `seek_element` to jump between elements.
    pub fn open(mut src: Source<R>) -> Result<Self> {
        let label = src.label.clone();
        let mut line: Vec<u8> = Vec::new();
        let mut hash: u64 = 0xcbf2_9ce4_8422_2325; // FNV-1a offset basis
        let mut hash_line = |bytes: &[u8]| {
            for &b in bytes.iter().chain(std::iter::once(&b'\n')) {
                hash ^= b as u64;
                hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
            }
        };

        // Magic line.
        if !src.read_line(&mut line)? {
            return Err(PlyError::invalid_ply(format!(
                "{label} is empty. A PLY file starts with a text header whose first line \
                 is \"ply\"; this file has no content at all. Check that the export \
                 actually wrote data, then try again."
            )));
        }
        hash_line(&line);
        // Tolerate a UTF-8 BOM some Windows exporters emit.
        let first: &[u8] = if line.starts_with(&[0xEF, 0xBB, 0xBF]) {
            &line[3..]
        } else {
            &line
        };
        if first != b"ply" {
            return Err(PlyError::invalid_ply(format!(
                "{label} is not a PLY file: its first line is \"{}\" instead of \"ply\". \
                 If this file came from another format (OBJ, STL, LAS, ...), export it \
                 as PLY from the source program first.",
                String::from_utf8_lossy(&line[..line.len().min(60)])
            )));
        }

        let mut format: Option<PlyFormat> = None;
        let mut elements: Vec<Element> = Vec::new();
        let mut comments: Vec<String> = Vec::new();

        loop {
            if src.tell() > MAX_HEADER_BYTES {
                return Err(PlyError::invalid_ply(format!(
                    "{label} header exceeds {} bytes without reaching \"end_header\". \
                     The file is corrupt or is not really PLY.",
                    MAX_HEADER_BYTES
                )));
            }
            if !src.read_line(&mut line)? {
                return Err(PlyError::new(
                    ErrorKind::TruncatedPly,
                    format!(
                        "{label} ends inside its header (no \"end_header\" line). The \
                         file is truncated — likely an incomplete export or download. \
                         Re-export or re-download it and try again."
                    ),
                ));
            }
            hash_line(&line);
            let text = String::from_utf8_lossy(&line);
            let mut parts = text.split_whitespace();
            let keyword = parts.next().unwrap_or("");
            match keyword {
                "end_header" => break,
                "format" => {
                    let kind = parts.next().unwrap_or("");
                    let version = parts.next().unwrap_or("");
                    format = Some(match kind {
                        "ascii" => PlyFormat::Ascii,
                        "binary_little_endian" => PlyFormat::BinaryLittleEndian,
                        "binary_big_endian" => PlyFormat::BinaryBigEndian,
                        other => {
                            return Err(PlyError::new(
                                ErrorKind::UnsupportedPly,
                                format!(
                                    "{label} uses PLY format \"{other}\", which ScanForge \
                                     does not support. Supported formats are ascii, \
                                     binary_little_endian, and binary_big_endian. \
                                     Re-export the file in one of those formats."
                                ),
                            ))
                        }
                    });
                    if version != "1.0" {
                        return Err(PlyError::new(
                            ErrorKind::UnsupportedPly,
                            format!(
                                "{label} declares PLY version \"{version}\"; ScanForge \
                                 supports version 1.0 (the only version in real-world \
                                 use). Re-export as PLY 1.0 if your tool offers it."
                            ),
                        ));
                    }
                }
                "comment" | "obj_info" => {
                    if comments.len() < 64 {
                        comments.push(text.trim().to_string());
                    }
                }
                "element" => {
                    if elements.len() >= MAX_ELEMENTS {
                        return Err(PlyError::invalid_ply(format!(
                            "{label} declares more than {MAX_ELEMENTS} elements, which \
                             is not plausible for a PLY file. The header is corrupt."
                        )));
                    }
                    let name = parts.next().unwrap_or("").to_string();
                    let count_text = parts.next().unwrap_or("");
                    let count: u64 = count_text.parse().map_err(|_| {
                        PlyError::invalid_ply(format!(
                            "{label} header line \"{}\" has an unreadable element \
                             count \"{count_text}\". The header is corrupt.",
                            text.trim()
                        ))
                    })?;
                    if name.is_empty() || name.len() > 256 {
                        return Err(PlyError::invalid_ply(format!(
                            "{label} header has an element with a missing or absurdly \
                             long name. The header is corrupt."
                        )));
                    }
                    if count > MAX_ELEMENT_COUNT {
                        return Err(PlyError::invalid_ply(format!(
                            "{label} declares {count} \"{name}\" records, which cannot \
                             fit in any real file. The header is corrupt (or the file \
                             is not really PLY)."
                        )));
                    }
                    elements.push(Element {
                        name,
                        count,
                        properties: Vec::new(),
                    });
                }
                "property" => {
                    let Some(element) = elements.last_mut() else {
                        return Err(PlyError::invalid_ply(format!(
                            "{label} header declares a property before any element. \
                             The header is corrupt."
                        )));
                    };
                    if element.properties.len() >= MAX_PROPERTIES {
                        return Err(PlyError::invalid_ply(format!(
                            "{label} element \"{}\" declares more than {MAX_PROPERTIES} \
                             properties, which is not plausible. The header is corrupt.",
                            element.name
                        )));
                    }
                    let first = parts.next().unwrap_or("");
                    if first == "list" {
                        let count_ty = parts.next().and_then(ScalarType::parse);
                        let item_ty = parts.next().and_then(ScalarType::parse);
                        let name = parts.next().unwrap_or("").to_string();
                        match (count_ty, item_ty) {
                            (Some(c), Some(i)) if !name.is_empty() => {
                                element.properties.push(Property::List {
                                    count_ty: c,
                                    item_ty: i,
                                    name,
                                });
                            }
                            _ => {
                                return Err(PlyError::invalid_ply(format!(
                                    "{label} header line \"{}\" is not a valid list \
                                     property (expected: property list <count_type> \
                                     <item_type> <name>). The header is corrupt.",
                                    text.trim()
                                )))
                            }
                        }
                    } else {
                        let ty = ScalarType::parse(first);
                        let name = parts.next().unwrap_or("").to_string();
                        match ty {
                            Some(ty) if !name.is_empty() => {
                                element.properties.push(Property::Scalar { ty, name });
                            }
                            _ => {
                                return Err(PlyError::new(
                                    ErrorKind::UnsupportedPly,
                                    format!(
                                        "{label} header line \"{}\" uses property type \
                                         \"{first}\", which ScanForge does not support. \
                                         Supported types: char, uchar, short, ushort, \
                                         int, uint, float, double (and the sized \
                                         spellings int8..float64).",
                                        text.trim()
                                    ),
                                ))
                            }
                        }
                    }
                }
                "" => {} // tolerate blank header lines
                other => {
                    return Err(PlyError::invalid_ply(format!(
                        "{label} header contains an unrecognized line starting with \
                         \"{other}\". ScanForge cannot safely guess what it means, so it \
                         will not convert the file. The header may be corrupt, or the \
                         file may use a nonstandard PLY dialect."
                    )))
                }
            }
        }

        let format = format.ok_or_else(|| {
            PlyError::invalid_ply(format!(
                "{label} header has no \"format\" line, so ScanForge cannot tell whether \
                 the data is ASCII or binary. The header is corrupt."
            ))
        })?;

        // Locate and validate the vertex element.
        let vertex_element = elements
            .iter()
            .position(|e| e.name == "vertex")
            .ok_or_else(|| {
                PlyError::new(
                    ErrorKind::UnsupportedPly,
                    format!(
                        "{label} has no \"vertex\" element (found: {}). ScanForge converts \
                         vertex geometry — a mesh or point cloud — so there is nothing \
                         it can convert here.",
                        elements
                            .iter()
                            .map(|e| e.name.as_str())
                            .collect::<Vec<_>>()
                            .join(", ")
                    ),
                )
            })?;
        let v = &elements[vertex_element];
        let (v_x, v_y, v_z) = match (
            v.scalar_index("x"),
            v.scalar_index("y"),
            v.scalar_index("z"),
        ) {
            (Some(x), Some(y), Some(z)) => (x, y, z),
            _ => {
                return Err(PlyError::new(
                    ErrorKind::UnsupportedPly,
                    format!(
                        "{label} vertex element is missing x/y/z coordinate properties \
                         (found: {}). Without coordinates there is no geometry to \
                         convert.",
                        v.properties
                            .iter()
                            .map(|p| p.name())
                            .collect::<Vec<_>>()
                            .join(", ")
                    ),
                ))
            }
        };
        let v_color = color_indices(v);

        // Locate and validate the face element, if present.
        let face_element = elements.iter().position(|e| e.name == "face");
        let (f_list, f_color) = match face_element {
            Some(fi) => {
                let f = &elements[fi];
                let list = f.properties.iter().position(|p| {
                    matches!(p, Property::List { name, .. }
                        if name == "vertex_indices" || name == "vertex_index")
                });
                match list {
                    Some(li) => (Some(li), color_indices(f)),
                    None => {
                        return Err(PlyError::new(
                            ErrorKind::UnsupportedPly,
                            format!(
                                "{label} has a \"face\" element but no vertex_indices \
                                 list property (found: {}), so ScanForge cannot tell \
                                 which vertices form each face.",
                                f.properties
                                    .iter()
                                    .map(|p| p.name())
                                    .collect::<Vec<_>>()
                                    .join(", ")
                            ),
                        ))
                    }
                }
            }
            None => (None, None),
        };

        let header = Header {
            format,
            elements,
            comments,
            data_offset: src.tell(),
            header_hash: hash,
            vertex_element,
            face_element,
        };

        Ok(PlyReader {
            src,
            header,
            current_element: None,
            current_index: 0,
            v_x,
            v_y,
            v_z,
            v_color,
            f_list,
            f_color,
            line: Vec::new(),
            record: Vec::new(),
        })
    }

    /// Display label of the input (path or name) for error messages.
    pub fn label(&self) -> &str {
        &self.src.label
    }

    /// Absolute byte offset of the next unread byte (checkpoint state).
    pub fn tell(&self) -> u64 {
        self.src.tell()
    }

    /// Index of the next record to read in the current element.
    pub fn current_index(&self) -> u64 {
        self.current_index
    }

    /// Position the reader at record `start_index` of element
    /// `element_index`, skipping any preceding elements. Skipping is a
    /// seek for fixed-size binary elements and a scan otherwise; either
    /// way memory stays bounded.
    pub fn seek_element(&mut self, element_index: usize, start_index: u64) -> Result<()> {
        self.src.seek_abs(self.header.data_offset)?;
        for i in 0..element_index {
            self.skip_records(i, self.header.elements[i].count)?;
        }
        if start_index > 0 {
            self.skip_records(element_index, start_index)?;
        }
        self.current_element = Some(element_index);
        self.current_index = start_index;
        Ok(())
    }

    /// Position the reader at a known byte offset within an element
    /// (checkpoint resume: the offset was recorded by a previous run at a
    /// record boundary, so no scanning is needed).
    pub fn seek_raw(
        &mut self,
        element_index: usize,
        start_index: u64,
        byte_offset: u64,
    ) -> Result<()> {
        self.src.seek_abs(byte_offset)?;
        self.current_element = Some(element_index);
        self.current_index = start_index;
        Ok(())
    }

    /// Skip `count` records of an element without interpreting them.
    fn skip_records(&mut self, element_index: usize, count: u64) -> Result<()> {
        if count == 0 {
            return Ok(());
        }
        let element = &self.header.elements[element_index];
        match self.header.format {
            PlyFormat::Ascii => {
                // One record per line in ASCII PLY.
                let mut skipped = 0u64;
                while skipped < count {
                    if !self.read_ascii_line()? {
                        return Err(self.truncated(element_index, skipped, count));
                    }
                    skipped += 1;
                }
                Ok(())
            }
            _ => match element.fixed_record_size() {
                Some(size) => {
                    let bytes = count.checked_mul(size as u64).ok_or_else(|| {
                        PlyError::invalid_ply(format!(
                            "{} declares so many \"{}\" records that their size \
                             overflows. The header is corrupt.",
                            self.label(),
                            element.name
                        ))
                    })?;
                    self.src.skip(bytes)
                }
                None => {
                    // Variable-length records: walk the list counts.
                    for i in 0..count {
                        self.skip_one_record(element_index).map_err(|e| {
                            if e.kind == ErrorKind::TruncatedPly {
                                self.truncated(element_index, i, count)
                            } else {
                                e
                            }
                        })?;
                    }
                    Ok(())
                }
            },
        }
    }

    fn truncated(&self, element_index: usize, got: u64, _wanted: u64) -> PlyError {
        let element = &self.header.elements[element_index];
        PlyError::new(
            ErrorKind::TruncatedPly,
            format!(
                "{} is truncated: the header declares {} \"{}\" records but the file \
                 ends after {} (byte {}). The file is likely an incomplete export or \
                 download. Re-export or re-download it and try again; no output was \
                 finalized.",
                self.label(),
                element.count,
                element.name,
                got,
                self.src.tell()
            ),
        )
    }

    /// Read the next non-blank ASCII line into the scratch buffer.
    fn read_ascii_line(&mut self) -> Result<bool> {
        loop {
            if !self.src.read_line(&mut self.line)? {
                return Ok(false);
            }
            if self.line.iter().all(|b| b.is_ascii_whitespace()) {
                continue;
            }
            return Ok(true);
        }
    }

    /// Decode one scalar from binary bytes at `offset`.
    fn decode_scalar(&self, ty: ScalarType, bytes: &[u8]) -> ScalarValue {
        let be = self.header.format.big_endian();
        macro_rules! int {
            ($t:ty) => {{
                let mut buf = [0u8; std::mem::size_of::<$t>()];
                let n = buf.len();
                buf.copy_from_slice(&bytes[..n]);
                if be {
                    <$t>::from_be_bytes(buf) as i64
                } else {
                    <$t>::from_le_bytes(buf) as i64
                }
            }};
        }
        match ty {
            ScalarType::I8 => ScalarValue::Int(bytes[0] as i8 as i64),
            ScalarType::U8 => ScalarValue::Int(bytes[0] as i64),
            ScalarType::I16 => ScalarValue::Int(int!(i16)),
            ScalarType::U16 => ScalarValue::Int(int!(u16)),
            ScalarType::I32 => ScalarValue::Int(int!(i32)),
            ScalarType::U32 => ScalarValue::Int(int!(u32)),
            ScalarType::F32 => {
                let mut buf = [0u8; 4];
                buf.copy_from_slice(&bytes[..4]);
                ScalarValue::Float(if be {
                    f32::from_be_bytes(buf)
                } else {
                    f32::from_le_bytes(buf)
                } as f64)
            }
            ScalarType::F64 => {
                let mut buf = [0u8; 8];
                buf.copy_from_slice(&bytes[..8]);
                ScalarValue::Float(if be {
                    f64::from_be_bytes(buf)
                } else {
                    f64::from_le_bytes(buf)
                })
            }
        }
    }

    /// Parse one ASCII token as a scalar of the given type.
    fn parse_scalar(&self, ty: ScalarType, token: &str, context: &str) -> Result<ScalarValue> {
        if ty.is_float() {
            // PLY writers occasionally emit "nan"/"inf"; Rust parses those
            // spellings, and the converter rejects non-finite coordinates
            // with a clearer message than a parse failure would give.
            token.parse::<f64>().map(ScalarValue::Float).map_err(|_| {
                PlyError::invalid_ply(format!(
                    "{} {context} contains \"{token}\", which is not a number. The \
                     file is corrupt at byte {}.",
                    self.label(),
                    self.src.tell()
                ))
            })
        } else {
            // Accept "3.0" style integers some writers emit.
            if let Ok(i) = token.parse::<i64>() {
                Ok(ScalarValue::Int(i))
            } else if let Ok(f) = token.parse::<f64>() {
                Ok(ScalarValue::Int(f as i64))
            } else {
                Err(PlyError::invalid_ply(format!(
                    "{} {context} contains \"{token}\", which is not an integer. The \
                     file is corrupt at byte {}.",
                    self.label(),
                    self.src.tell()
                )))
            }
        }
    }

    /// Read one scalar value in the current encoding.
    fn read_scalar(&mut self, ty: ScalarType) -> Result<ScalarValue> {
        let mut buf = [0u8; 8];
        let size = ty.size();
        if !self.src.read_exact_or_eof(&mut buf[..size])? {
            return Err(PlyError::new(
                ErrorKind::TruncatedPly,
                format!(
                    "{} ends unexpectedly at byte {}. The file is truncated — likely \
                     an incomplete export or download.",
                    self.label(),
                    self.src.tell()
                ),
            ));
        }
        Ok(self.decode_scalar(ty, &buf[..size]))
    }

    /// Skip one record of a variable-length binary element.
    fn skip_one_record(&mut self, element_index: usize) -> Result<()> {
        let element = self.header.elements[element_index].clone();
        for prop in &element.properties {
            match prop {
                Property::Scalar { ty, .. } => {
                    self.src.skip(ty.size() as u64)?;
                }
                Property::List {
                    count_ty, item_ty, ..
                } => {
                    let count = self.read_scalar(*count_ty)?.as_i64();
                    if count < 0 || count as u64 > MAX_LIST_LEN {
                        return Err(PlyError::invalid_ply(format!(
                            "{} has a list length of {count} in element \"{}\" near \
                             byte {}, which is not plausible. The file is corrupt.",
                            self.label(),
                            element.name,
                            self.src.tell()
                        )));
                    }
                    self.src.skip(count as u64 * item_ty.size() as u64)?;
                }
            }
        }
        Ok(())
    }

    /// Read up to `max` vertices into `out` (cleared first), returning how
    /// many were read. Fewer than `max` means the element is exhausted.
    /// The reader must be positioned in the vertex element.
    pub fn read_vertex_chunk(&mut self, out: &mut Vec<Vertex>, max: usize) -> Result<usize> {
        out.clear();
        let total = self.header.vertex_count();
        let want = max.min((total - self.current_index.min(total)) as usize);
        if want == 0 {
            return Ok(0);
        }
        let element = &self.header.elements[self.header.vertex_element];
        // Fast path: binary, all-scalar properties -> bulk read + decode.
        if self.header.format.is_binary() {
            if let Some(record_size) = element.fixed_record_size() {
                return self.read_vertex_chunk_binary(out, want, record_size);
            }
        }
        for _ in 0..want {
            let vertex = self.read_one_vertex_generic()?;
            out.push(vertex);
            self.current_index += 1;
        }
        Ok(out.len())
    }

    fn read_vertex_chunk_binary(
        &mut self,
        out: &mut Vec<Vertex>,
        want: usize,
        record_size: usize,
    ) -> Result<usize> {
        let element = self.header.elements[self.header.vertex_element].clone();
        // Byte offset of each property within the record.
        let mut offsets = Vec::with_capacity(element.properties.len());
        let mut offset = 0usize;
        for prop in &element.properties {
            offsets.push(offset);
            if let Property::Scalar { ty, .. } = prop {
                offset += ty.size();
            }
        }
        self.record.resize(want * record_size, 0);
        let start_index = self.current_index;
        if !self.src.read_exact_or_eof(&mut self.record)? {
            return Err(self.truncated(
                self.header.vertex_element,
                start_index,
                self.header.vertex_count(),
            ));
        }
        let get = |reader: &Self, record: &[u8], prop: usize| -> ScalarValue {
            let ty = element.scalar_type(prop);
            reader.decode_scalar(ty, &record[offsets[prop]..])
        };
        for i in 0..want {
            let record = &self.record[i * record_size..(i + 1) * record_size];
            let color = self.v_color.map(|(r, g, b)| {
                [
                    get(self, record, r).as_color_channel(element.scalar_type(r)),
                    get(self, record, g).as_color_channel(element.scalar_type(g)),
                    get(self, record, b).as_color_channel(element.scalar_type(b)),
                ]
            });
            let values: Vec<Option<ScalarValue>> = (0..element.properties.len())
                .map(|pi| Some(get(self, record, pi)))
                .collect();
            let (alpha, uv, normal, extras) = record_extras(&element, &values);
            out.push(Vertex {
                x: get(self, record, self.v_x).as_f64(),
                y: get(self, record, self.v_y).as_f64(),
                z: get(self, record, self.v_z).as_f64(),
                color,
                alpha,
                uv,
                normal,
                extras,
            });
        }
        self.current_index += want as u64;
        Ok(want)
    }

    fn read_one_vertex_generic(&mut self) -> Result<Vertex> {
        let element = self.header.elements[self.header.vertex_element].clone();
        let index = self.current_index;
        let mut values: Vec<ScalarValue> = Vec::with_capacity(element.properties.len());
        match self.header.format {
            PlyFormat::Ascii => {
                if !self.read_ascii_line()? {
                    return Err(self.truncated(
                        self.header.vertex_element,
                        index,
                        self.header.vertex_count(),
                    ));
                }
                let text = String::from_utf8_lossy(&self.line).into_owned();
                let tokens: Vec<&str> = text.split_whitespace().collect();
                let mut t = 0usize;
                for prop in &element.properties {
                    match prop {
                        Property::Scalar { ty, name } => {
                            let token = tokens.get(t).ok_or_else(|| {
                                PlyError::invalid_ply(format!(
                                    "{} vertex {index} has too few values (expected \
                                     {} properties including \"{name}\", found {}). The \
                                     file is corrupt at byte {}.",
                                    self.label(),
                                    element.properties.len(),
                                    tokens.len(),
                                    self.src.tell()
                                ))
                            })?;
                            values.push(self.parse_scalar(
                                *ty,
                                token,
                                &format!("vertex {index} property \"{name}\""),
                            )?);
                            t += 1;
                        }
                        Property::List {
                            count_ty,
                            item_ty: _,
                            name,
                        } => {
                            // Rare on vertices; skip the list values.
                            let token = tokens.get(t).ok_or_else(|| {
                                PlyError::invalid_ply(format!(
                                    "{} vertex {index} is missing list property \
                                     \"{name}\". The file is corrupt.",
                                    self.label()
                                ))
                            })?;
                            let count = self
                                .parse_scalar(*count_ty, token, "vertex list count")?
                                .as_i64();
                            if count < 0 || count as u64 > MAX_LIST_LEN {
                                return Err(PlyError::invalid_ply(format!(
                                    "{} vertex {index} list \"{name}\" claims {count} \
                                     items, which is not plausible. The file is corrupt.",
                                    self.label()
                                )));
                            }
                            t += 1 + count as usize;
                            values.push(ScalarValue::Int(0));
                        }
                    }
                }
            }
            _ => {
                for prop in &element.properties {
                    match prop {
                        Property::Scalar { ty, .. } => {
                            values.push(self.read_scalar(*ty).map_err(|e| {
                                if e.kind == ErrorKind::TruncatedPly {
                                    self.truncated(
                                        self.header.vertex_element,
                                        index,
                                        self.header.vertex_count(),
                                    )
                                } else {
                                    e
                                }
                            })?);
                        }
                        Property::List {
                            count_ty, item_ty, ..
                        } => {
                            let count = self.read_scalar(*count_ty)?.as_i64();
                            if count < 0 || count as u64 > MAX_LIST_LEN {
                                return Err(PlyError::invalid_ply(format!(
                                    "{} vertex {index} has an implausible list length \
                                     {count}. The file is corrupt.",
                                    self.label()
                                )));
                            }
                            self.src.skip(count as u64 * item_ty.size() as u64)?;
                            values.push(ScalarValue::Int(0));
                        }
                    }
                }
            }
        }
        let color = self.v_color.map(|(r, g, b)| {
            [
                values[r].as_color_channel(element.scalar_type(r)),
                values[g].as_color_channel(element.scalar_type(g)),
                values[b].as_color_channel(element.scalar_type(b)),
            ]
        });
        let opt_values: Vec<Option<ScalarValue>> = values.iter().map(|v| Some(*v)).collect();
        let (alpha, uv, normal, extras) = record_extras(&element, &opt_values);
        Ok(Vertex {
            x: values[self.v_x].as_f64(),
            y: values[self.v_y].as_f64(),
            z: values[self.v_z].as_f64(),
            color,
            alpha,
            uv,
            normal,
            extras,
        })
    }

    /// Read up to `max` faces into `out` (reusing allocations), returning
    /// how many were read. The reader must be positioned in the face
    /// element. Face indices are validated against the vertex count.
    pub fn read_face_chunk(&mut self, out: &mut Vec<Face>, max: usize) -> Result<usize> {
        let total = self.header.face_count();
        let want = max.min((total - self.current_index.min(total)) as usize);
        // Grow the reuse pool as needed; entries are overwritten below.
        while out.len() < want {
            out.push(Face::default());
        }
        for slot in out.iter_mut().take(want) {
            *slot = self.read_one_face()?;
            self.current_index += 1;
        }
        out.truncate(want);
        Ok(want)
    }

    fn read_one_face(&mut self) -> Result<Face> {
        let face_element = self.header.face_element.ok_or_else(|| {
            PlyError::internal("read_one_face called on a point cloud (no face element)")
        })?;
        let element = self.header.elements[face_element].clone();
        let index = self.current_index;
        let vertex_count = self.header.vertex_count();
        let mut indices: Vec<u32> = Vec::new();
        let mut texcoords: Vec<f64> = Vec::new();
        let mut color_values: Vec<Option<ScalarValue>> = vec![None; element.properties.len()];

        match self.header.format {
            PlyFormat::Ascii => {
                if !self.read_ascii_line()? {
                    return Err(self.truncated(face_element, index, self.header.face_count()));
                }
                let text = String::from_utf8_lossy(&self.line).into_owned();
                let tokens: Vec<&str> = text.split_whitespace().collect();
                let mut t = 0usize;
                for (pi, prop) in element.properties.iter().enumerate() {
                    match prop {
                        Property::Scalar { ty, name } => {
                            let token = tokens.get(t).ok_or_else(|| {
                                PlyError::invalid_ply(format!(
                                    "{} face {index} has too few values (missing \
                                     \"{name}\"). The file is corrupt at byte {}.",
                                    self.label(),
                                    self.src.tell()
                                ))
                            })?;
                            color_values[pi] = Some(self.parse_scalar(
                                *ty,
                                token,
                                &format!("face {index} property \"{name}\""),
                            )?);
                            t += 1;
                        }
                        Property::List {
                            count_ty,
                            item_ty,
                            name,
                        } => {
                            let token = tokens.get(t).ok_or_else(|| {
                                PlyError::invalid_ply(format!(
                                    "{} face {index} is missing its \"{name}\" list. \
                                     The file is corrupt.",
                                    self.label()
                                ))
                            })?;
                            let count = self
                                .parse_scalar(*count_ty, token, "face list count")?
                                .as_i64();
                            t += 1;
                            if name == "texcoord" || name == "texture_coords" {
                                if count < 0 || count as u64 > MAX_LIST_LEN {
                                    return Err(PlyError::invalid_ply(format!(
                                        "{} face {index} texcoord list claims {count} items, which is not plausible. The file is corrupt.",
                                        self.label()
                                    )));
                                }
                                for _ in 0..count {
                                    let token = tokens.get(t).ok_or_else(|| {
                                        PlyError::invalid_ply(format!(
                                            "{} face {index} texcoord list ends early. The file is corrupt.",
                                            self.label()
                                        ))
                                    })?;
                                    texcoords.push(
                                        self.parse_scalar(
                                            *item_ty,
                                            token,
                                            &format!("face {index} texcoord"),
                                        )?
                                        .as_f64(),
                                    );
                                    t += 1;
                                }
                                continue;
                            }
                            let items = self.read_ascii_list_items(
                                &tokens, &mut t, count, *item_ty, index, name,
                            )?;
                            if Some(pi) == self.f_list {
                                indices = items;
                            } else if name == "texcoord" || name == "texture_coords" {
                                texcoords = items.iter().map(|v| *v as f64).collect();
                            }
                        }
                    }
                }
            }
            _ => {
                for (pi, prop) in element.properties.iter().enumerate() {
                    match prop {
                        Property::Scalar { ty, .. } => {
                            color_values[pi] = Some(self.read_scalar(*ty).map_err(|e| {
                                if e.kind == ErrorKind::TruncatedPly {
                                    self.truncated(face_element, index, self.header.face_count())
                                } else {
                                    e
                                }
                            })?);
                        }
                        Property::List {
                            count_ty,
                            item_ty,
                            name,
                        } => {
                            let count = self.read_scalar(*count_ty)?.as_i64();
                            if count < 0 || count as u64 > MAX_LIST_LEN {
                                return Err(PlyError::invalid_ply(format!(
                                    "{} face {index} list \"{name}\" claims {count} \
                                     items, which is not plausible. The file is corrupt \
                                     at byte {}.",
                                    self.label(),
                                    self.src.tell()
                                )));
                            }
                            if Some(pi) == self.f_list {
                                indices.reserve(count as usize);
                                for _ in 0..count {
                                    let v = self.read_scalar(*item_ty)?.as_i64();
                                    indices.push(self.validate_face_index(
                                        v,
                                        index,
                                        vertex_count,
                                    )?);
                                }
                            } else if name == "texcoord" || name == "texture_coords" {
                                for _ in 0..count {
                                    texcoords.push(self.read_scalar(*item_ty)?.as_f64());
                                }
                            } else {
                                self.src.skip(count as u64 * item_ty.size() as u64)?;
                            }
                        }
                    }
                }
            }
        }

        if indices.len() < 3 {
            return Err(PlyError::invalid_ply(format!(
                "{} face {index} has only {} vertex indices; a face needs at least 3. \
                 The file is corrupt, or it contains degenerate faces the exporter \
                 should have removed.",
                self.label(),
                indices.len()
            )));
        }
        let color = self.f_color.and_then(|(r, g, b)| {
            Some([
                color_values[r]?.as_color_channel(element.scalar_type(r)),
                color_values[g]?.as_color_channel(element.scalar_type(g)),
                color_values[b]?.as_color_channel(element.scalar_type(b)),
            ])
        });
        let (alpha, _uv, _normal, extras) = record_extras(&element, &color_values);
        Ok(Face {
            indices,
            color,
            alpha,
            texcoords,
            extras,
        })
    }

    fn read_ascii_list_items(
        &self,
        tokens: &[&str],
        t: &mut usize,
        count: i64,
        item_ty: ScalarType,
        face_index: u64,
        name: &str,
    ) -> Result<Vec<u32>> {
        if count < 0 || count as u64 > MAX_LIST_LEN {
            return Err(PlyError::invalid_ply(format!(
                "{} face {face_index} list \"{name}\" claims {count} items, which is \
                 not plausible. The file is corrupt.",
                self.label()
            )));
        }
        let mut items = Vec::with_capacity(count as usize);
        for _ in 0..count {
            let token = tokens.get(*t).ok_or_else(|| {
                PlyError::invalid_ply(format!(
                    "{} face {face_index} declares {count} indices but the line ends \
                     early. The file is corrupt at byte {}.",
                    self.label(),
                    self.src.tell()
                ))
            })?;
            let v = self
                .parse_scalar(item_ty, token, &format!("face {face_index} index"))?
                .as_i64();
            items.push(self.validate_face_index(v, face_index, self.header.vertex_count())?);
            *t += 1;
        }
        Ok(items)
    }

    /// Read up to `max` edge records. Reader must be positioned in
    /// the edge element (see [`Header::edge_element`]).
    pub fn read_edge_chunk(&mut self, out: &mut Vec<Edge>, max: usize) -> Result<usize> {
        out.clear();
        let Some(edge_element) = self.header.edge_element() else {
            return Ok(0);
        };
        let total = self.header.elements[edge_element].count;
        let want = max.min((total - self.current_index.min(total)) as usize);
        for _ in 0..want {
            let edge = self.read_one_edge(edge_element)?;
            out.push(edge);
            self.current_index += 1;
        }
        Ok(out.len())
    }

    fn read_one_edge(&mut self, edge_element: usize) -> Result<Edge> {
        let element = self.header.elements[edge_element].clone();
        let index = self.current_index;
        let vertex_count = self.header.vertex_count();
        let mut values: Vec<Option<ScalarValue>> = vec![None; element.properties.len()];
        match self.header.format {
            PlyFormat::Ascii => {
                if !self.read_ascii_line()? {
                    return Err(self.truncated(
                        edge_element,
                        index,
                        self.header.elements[edge_element].count,
                    ));
                }
                let text = String::from_utf8_lossy(&self.line).into_owned();
                let tokens: Vec<&str> = text.split_whitespace().collect();
                let mut t = 0usize;
                for (pi, prop) in element.properties.iter().enumerate() {
                    match prop {
                        Property::Scalar { ty, name } => {
                            let token = tokens.get(t).ok_or_else(|| {
                                PlyError::invalid_ply(format!(
                                    "{} edge {index} has too few values (missing \"{name}\"). The file is corrupt.",
                                    self.label()
                                ))
                            })?;
                            values[pi] = Some(self.parse_scalar(
                                *ty,
                                token,
                                &format!("edge {index} property \"{name}\""),
                            )?);
                            t += 1;
                        }
                        Property::List { count_ty, name, .. } => {
                            let token = tokens.get(t).ok_or_else(|| {
                                PlyError::invalid_ply(format!(
                                    "{} edge {index} is missing its \"{name}\" list. The file is corrupt.",
                                    self.label()
                                ))
                            })?;
                            let count = self
                                .parse_scalar(*count_ty, token, "edge list count")?
                                .as_i64();
                            if count < 0 || count as u64 > MAX_LIST_LEN {
                                return Err(PlyError::invalid_ply(format!(
                                    "{} edge {index} list \"{name}\" claims {count} items, which is not plausible. The file is corrupt.",
                                    self.label()
                                )));
                            }
                            t += 1 + count as usize;
                        }
                    }
                }
            }
            _ => {
                for (pi, prop) in element.properties.iter().enumerate() {
                    match prop {
                        Property::Scalar { ty, .. } => {
                            values[pi] = Some(self.read_scalar(*ty)?);
                        }
                        Property::List {
                            count_ty,
                            item_ty,
                            name,
                        } => {
                            let count = self.read_scalar(*count_ty)?.as_i64();
                            if count < 0 || count as u64 > MAX_LIST_LEN {
                                return Err(PlyError::invalid_ply(format!(
                                    "{} edge {index} list \"{name}\" claims {count} items, which is not plausible. The file is corrupt.",
                                    self.label()
                                )));
                            }
                            self.src.skip(count as u64 * item_ty.size() as u64)?;
                        }
                    }
                }
            }
        }
        let get_index = |name: &str| -> Result<u32> {
            let pi = element.scalar_index(name).ok_or_else(|| {
                PlyError::new(
                    ErrorKind::UnsupportedPly,
                    format!(
                        "{} edge element has no \"{name}\" property, so ScanForge cannot tell which vertices its edges join.",
                        self.label()
                    ),
                )
            })?;
            let v = values[pi].map(|v| v.as_i64()).unwrap_or(-1);
            self.validate_face_index(v, index, vertex_count)
        };
        let a = get_index("vertex1")?;
        let b = get_index("vertex2")?;
        let color = color_indices(&element).and_then(|(r, g, bl)| {
            Some([
                values[r]?.as_color_channel(element.scalar_type(r)),
                values[g]?.as_color_channel(element.scalar_type(g)),
                values[bl]?.as_color_channel(element.scalar_type(bl)),
            ])
        });
        let (alpha, _uv, _normal, extras) = record_extras(&element, &values);
        Ok(Edge {
            a,
            b,
            color,
            alpha,
            extras,
        })
    }

    fn validate_face_index(&self, value: i64, face_index: u64, vertex_count: u64) -> Result<u32> {
        if value < 0 || value as u64 >= vertex_count {
            return Err(PlyError::invalid_ply(format!(
                "{} face {face_index} references vertex {value}, but the file declares \
                 only {vertex_count} vertices (valid indices 0..{}). The file is \
                 corrupt — its faces and vertices do not belong to the same export.",
                self.label(),
                vertex_count.saturating_sub(1)
            )));
        }
        Ok(value as u32)
    }
}
