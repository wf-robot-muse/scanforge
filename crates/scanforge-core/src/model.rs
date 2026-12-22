//! In-memory scene model for the Stage B conversion hub.
//!
//! The legacy PLY -> DXF path streams with bounded memory and never
//! builds a scene. The hub formats (OBJ, GLB, E57, LAS) need random
//! access — grouping faces by material, building GLB accessors,
//! packetizing E57 bytestreams — so they convert through this
//! in-memory [`Scene`]. That is a deliberate, reported trade: hub
//! conversions hold the model in RAM (roughly 100+ bytes per vertex
//! plus faces), while a DXF-only conversion of a PLY file still
//! streams and resumes exactly as before.
//!
//! Every field the source formats can carry has a home here:
//! position, RGBA color, normal, UV, classification, intensity, GPS
//! time, and arbitrary named scalar fields per vertex; indices, RGBA
//! color, material, classification, per-corner texcoords, and scalar
//! fields per face; materials with diffuse color and texture
//! reference; texture image bytes; CRS string; comments; declared
//! units; and light/camera counts (counted for metadata — ScanForge
//! does not carry actual lights/cameras through conversion, and the
//! report says so when they were present).

use std::borrow::Cow;
use std::io::{Cursor, Read, Seek};
use std::path::Path;

use crate::error::{input_io_error, ErrorKind, PlyError, Result};
use crate::ply::{PlyReader, ScalarValue, Source};
use crate::units::Unit;

/// Sanity cap on scene vertices. Readers also validate declared
/// counts against the actual input size before allocating, so this
/// only stops overflow/hostile-count arithmetic.
pub const MAX_SCENE_VERTICES: usize = 250_000_000;
/// Sanity cap on scene faces.
pub const MAX_SCENE_FACES: usize = 500_000_000;
/// Cap on preserved comment lines (each also length-capped).
pub const MAX_COMMENTS: usize = 1_000;
/// Cap on one preserved comment's length in characters.
pub const MAX_COMMENT_CHARS: usize = 8_192;

/// One vertex/point with everything the hub formats can carry.
#[derive(Debug, Clone, Default)]
pub struct SceneVertex {
    /// Position (source units until the hub scales the scene).
    pub pos: [f64; 3],
    /// RGBA color, if present (alpha 255 = opaque).
    pub color: Option<[u8; 4]>,
    /// Normal vector, if present (not guaranteed unit length).
    pub normal: Option<[f64; 3]>,
    /// Texture coordinates, if present.
    pub uv: Option<[f64; 2]>,
    /// Classification value (LAS/E57/PLY classification), if present.
    pub classification: Option<i64>,
    /// Intensity, if present (source scale preserved as-is).
    pub intensity: Option<f64>,
    /// GPS time, if present (source epoch/scale preserved as-is).
    pub gps_time: Option<f64>,
    /// Other named scalar fields, in source order.
    pub scalars: Vec<(String, f64)>,
}

/// One face (polygon; writers that need triangles fan-triangulate).
#[derive(Debug, Clone, Default)]
pub struct SceneFace {
    /// Vertex indices in winding order (0-based).
    pub indices: Vec<u32>,
    /// RGBA face color, if present.
    pub color: Option<[u8; 4]>,
    /// Material name, if assigned.
    pub material: Option<String>,
    /// Classification value, if present.
    pub classification: Option<i64>,
    /// Per-corner texture coordinates (same length as `indices`
    /// when present, e.g. PLY `texcoord` lists).
    pub texcoords: Vec<[f64; 2]>,
    /// Other named scalar fields, in source order.
    pub scalars: Vec<(String, f64)>,
}

/// A named material: diffuse RGBA (0.0-1.0) and texture reference.
#[derive(Debug, Clone, Default)]
pub struct Material {
    /// Material name (unique within the scene).
    pub name: String,
    /// Diffuse color RGBA 0.0-1.0, if declared.
    pub diffuse: Option<[f64; 4]>,
    /// Texture image file name (basename only), if declared.
    pub texture: Option<String>,
}

/// Texture image bytes carried with the scene (embedded in GLB,
/// sidecar file for OBJ/DXF packages).
#[derive(Debug, Clone)]
pub struct Texture {
    /// File name (basename only, e.g. `texture.png`).
    pub name: String,
    /// Raw image bytes (PNG/JPEG as supplied; never transcoded).
    pub bytes: Vec<u8>,
}

/// A whole model in memory: the hub's interchange representation.
#[derive(Debug, Clone, Default)]
pub struct Scene {
    /// Source format label (`PLY`, `OBJ`, `GLB`, `E57`, `LAS`).
    pub source_format: String,
    /// Vertices/points.
    pub vertices: Vec<SceneVertex>,
    /// Faces (empty for a point cloud).
    pub faces: Vec<SceneFace>,
    /// Materials referenced by faces.
    pub materials: Vec<Material>,
    /// Texture images with bytes available.
    pub textures: Vec<Texture>,
    /// Texture file name declared by the source, even when the image
    /// bytes were not available (referenced-but-missing texture).
    pub texture_name: Option<String>,
    /// MTL file name declared by an OBJ source, if any.
    pub mtl_name: Option<String>,
    /// Coordinate reference system string (`EPSG:32616`, WKT, ...).
    pub crs: Option<String>,
    /// Header comments preserved from the source.
    pub comments: Vec<String>,
    /// Units explicitly declared by the source, if any. Never
    /// guessed from coordinate magnitude.
    pub declared_units: Option<Unit>,
    /// Light count in the source (metadata only; not converted).
    pub lights: usize,
    /// Camera/image count in the source (metadata only).
    pub cameras: usize,
    /// Source field/property names, for metadata inventory.
    pub fields: Vec<String>,
    /// Reader notes: unsupported/dropped source data, honestly named.
    pub notes: Vec<String>,
}

impl Scene {
    /// True when the scene has faces (mesh), false for point cloud.
    pub fn is_mesh(&self) -> bool {
        !self.faces.is_empty()
    }

    /// Axis-aligned bounds `(min, max)`, or `None` when empty.
    pub fn bounds(&self) -> Option<([f64; 3], [f64; 3])> {
        let mut iter = self.vertices.iter();
        let first = iter.next()?;
        let mut min = first.pos;
        let mut max = first.pos;
        for v in iter {
            for axis in 0..3 {
                min[axis] = min[axis].min(v.pos[axis]);
                max[axis] = max[axis].max(v.pos[axis]);
            }
        }
        Some((min, max))
    }

    /// Bounds dimensions `[dx, dy, dz]`, or `None` when empty.
    pub fn dims(&self) -> Option<[f64; 3]> {
        self.bounds()
            .map(|(min, max)| [max[0] - min[0], max[1] - min[1], max[2] - min[2]])
    }

    /// True when any vertex carries color.
    pub fn has_vertex_color(&self) -> bool {
        self.vertices.iter().any(|v| v.color.is_some())
    }

    /// True when any face carries color.
    pub fn has_face_color(&self) -> bool {
        self.faces.iter().any(|f| f.color.is_some())
    }

    /// True when any vertex/face color has alpha below opaque, or a
    /// material diffuse alpha below 1.
    pub fn has_alpha(&self) -> bool {
        self.vertices
            .iter()
            .any(|v| v.color.map(|c| c[3] < 255).unwrap_or(false))
            || self
                .faces
                .iter()
                .any(|f| f.color.map(|c| c[3] < 255).unwrap_or(false))
            || self
                .materials
                .iter()
                .any(|m| m.diffuse.map(|d| d[3] < 1.0).unwrap_or(false))
    }

    /// True when any vertex carries a normal.
    pub fn has_normals(&self) -> bool {
        self.vertices.iter().any(|v| v.normal.is_some())
    }

    /// True when any vertex carries UVs or any face has texcoords.
    pub fn has_uv(&self) -> bool {
        self.vertices.iter().any(|v| v.uv.is_some())
            || self.faces.iter().any(|f| !f.texcoords.is_empty())
    }

    /// True when any vertex/face carries classification.
    pub fn has_classification(&self) -> bool {
        self.vertices.iter().any(|v| v.classification.is_some())
            || self.faces.iter().any(|f| f.classification.is_some())
    }

    /// Distinct classification values, sorted.
    pub fn classification_values(&self) -> Vec<i64> {
        let mut values: Vec<i64> = self
            .vertices
            .iter()
            .filter_map(|v| v.classification)
            .chain(self.faces.iter().filter_map(|f| f.classification))
            .collect();
        values.sort_unstable();
        values.dedup();
        values
    }

    /// True when any vertex carries GPS time.
    pub fn has_gps(&self) -> bool {
        self.vertices.iter().any(|v| v.gps_time.is_some())
    }

    /// True when any vertex carries intensity.
    pub fn has_intensity(&self) -> bool {
        self.vertices.iter().any(|v| v.intensity.is_some())
    }

    /// Texture file names referenced (declared name, material
    /// textures, and textures with bytes), deduplicated.
    pub fn texture_files(&self) -> Vec<String> {
        let mut names: Vec<String> = Vec::new();
        let mut push = |name: &str| {
            let base = basename(name);
            if !base.is_empty() && !names.contains(&base) {
                names.push(base);
            }
        };
        if let Some(name) = &self.texture_name {
            push(name);
        }
        for material in &self.materials {
            if let Some(texture) = &material.texture {
                push(texture);
            }
        }
        for texture in &self.textures {
            push(&texture.name);
        }
        names
    }

    /// Scale all positions by `factor` (units conversion). Normals,
    /// classification, intensity, GPS time, and the CRS string are
    /// unchanged — the hub reports the CRS/scale interaction rather
    /// than silently rewriting georeferencing.
    pub fn scale_in_place(&mut self, factor: f64) {
        if factor == 1.0 {
            return;
        }
        for v in &mut self.vertices {
            v.pos = [v.pos[0] * factor, v.pos[1] * factor, v.pos[2] * factor];
        }
    }

    /// Scene in true meters for formats whose coordinates are
    /// meters by specification (E57, glTF/GLB), plus a report note
    /// when anything had to happen. When the declared units are a
    /// known non-meter unit, a scaled clone is returned (declared
    /// units become meters; stale `units: ...` declaration comments
    /// are dropped so they cannot contradict the scaled geometry).
    /// When units are unknown, the scene is returned unchanged
    /// with a warning note — readers of those formats will assume
    /// meters, and ScanForge does not guess. `format_label` names
    /// the format in the note (`E57`, `GLB`).
    pub fn meters_cow(&self, format_label: &str) -> (Cow<'_, Scene>, Option<String>) {
        match self.declared_units {
            Some(Unit::Meter) => (Cow::Borrowed(self), None),
            Some(unit) => {
                let factor = unit.meters();
                let mut scaled = self.clone();
                scaled.scale_in_place(factor);
                scaled.declared_units = Some(Unit::Meter);
                scaled.comments.retain(|comment| {
                    crate::units::declared_units_from_comments(std::slice::from_ref(comment))
                        .is_none()
                });
                let crs_note = if scaled.crs.is_some() {
                    "; the CRS string was retained unchanged, so verify its linear \
                     unit is meters before relying on absolute positions"
                } else {
                    ""
                };
                (
                    Cow::Owned(scaled),
                    Some(format!(
                        "{format_label} coordinates scaled from {} to true meters \
                         (x{}) because {format_label} stores meters by \
                         specification{crs_note}",
                        unit.name(),
                        fmt_f64(factor)
                    )),
                )
            }
            None => (
                Cow::Borrowed(self),
                Some(format!(
                    "warning: units were not declared, so {format_label} \
                     coordinates were written unchanged; {format_label} readers \
                     assume meters — declare the source units to scale correctly"
                )),
            ),
        }
    }

    /// Validate structural invariants every writer relies on:
    /// non-empty, finite positions, in-bounds face indices, caps.
    pub fn validate(&self, label: &str) -> Result<()> {
        if self.vertices.is_empty() {
            return Err(PlyError::invalid_input(format!(
                "{label} contains no vertices/points. There is no geometry to \
                 convert — the export that produced this file was empty."
            )));
        }
        if self.vertices.len() > MAX_SCENE_VERTICES || self.faces.len() > MAX_SCENE_FACES {
            return Err(PlyError::unsupported_input(format!(
                "{label} declares {} vertices and {} faces, beyond ScanForge's \
                 in-memory hub limit ({} vertices). Convert it as DXF only \
                 (streaming) or reduce it in the source application first.",
                self.vertices.len(),
                self.faces.len(),
                MAX_SCENE_VERTICES
            )));
        }
        for (i, v) in self.vertices.iter().enumerate() {
            if !v.pos.iter().all(|c| c.is_finite()) {
                return Err(PlyError::invalid_input(format!(
                    "{label} vertex {i} has a non-finite coordinate ({}, {}, {}). \
                     The file is corrupt; re-export it from the source application.",
                    v.pos[0], v.pos[1], v.pos[2]
                )));
            }
        }
        let count = self.vertices.len() as u64;
        for (i, face) in self.faces.iter().enumerate() {
            if face.indices.len() < 3 {
                return Err(PlyError::invalid_input(format!(
                    "{label} face {i} has {} vertices; a face needs at least 3. \
                     The file is corrupt; re-export it from the source application.",
                    face.indices.len()
                )));
            }
            for &index in &face.indices {
                if index as u64 >= count {
                    return Err(PlyError::invalid_input(format!(
                        "{label} face {i} references vertex {index}, but the file \
                         has only {count} vertices. The file is corrupt; re-export \
                         it from the source application."
                    )));
                }
            }
        }
        Ok(())
    }

    /// Load a PLY file into a scene (hub path; the DXF-only path
    /// streams instead and never calls this).
    pub fn from_ply_file(path: &Path) -> Result<Scene> {
        let file = std::fs::File::open(path)
            .map_err(|e| input_io_error(&format!("\"{}\"", path.display()), &e))?;
        let reader = PlyReader::open(Source::new(file, format!("\"{}\"", path.display())))?;
        scene_from_ply_reader(reader)
    }

    /// Load PLY bytes into a scene.
    pub fn from_ply_bytes(bytes: &[u8], label: &str) -> Result<Scene> {
        let reader = PlyReader::open(Source::new(Cursor::new(bytes), format!("\"{label}\"")))?;
        scene_from_ply_reader(reader)
    }

    /// Serialize as ASCII PLY. Used to feed the proven PLY -> DXF
    /// engine for non-PLY inputs, so DXF color/layers/XDATA/texture
    /// behavior is identical whatever the source format was. Every
    /// scene field PLY can express is written: color, alpha,
    /// normals, UVs, classification, intensity, GPS time, scalar
    /// fields, face color/alpha/classification/scalars/texcoords,
    /// comments, declared units, and the texture declaration.
    pub fn to_ply_bytes(&self) -> Vec<u8> {
        let has_color = self.has_vertex_color();
        let has_alpha = self
            .vertices
            .iter()
            .any(|v| v.color.map(|c| c[3] < 255).unwrap_or(false));
        let has_normal = self.has_normals();
        let has_uv = self.vertices.iter().any(|v| v.uv.is_some());
        let has_class = self.vertices.iter().any(|v| v.classification.is_some());
        let has_intensity = self.has_intensity();
        let has_gps = self.has_gps();
        let vertex_scalars = scalar_union(self.vertices.iter().map(|v| &v.scalars));
        let face_color = self.has_face_color();
        let face_alpha = self
            .faces
            .iter()
            .any(|f| f.color.map(|c| c[3] < 255).unwrap_or(false));
        let face_class = self.faces.iter().any(|f| f.classification.is_some());
        let face_texcoord = self
            .faces
            .iter()
            .any(|f| f.texcoords.len() == f.indices.len() && !f.texcoords.is_empty());
        let face_scalars = scalar_union(self.faces.iter().map(|f| &f.scalars));

        let mut out = String::new();
        out += "ply\nformat ascii 1.0\n";
        for comment in self.comments.iter().take(MAX_COMMENTS) {
            out += &format!("comment {}\n", clean_comment(comment));
        }
        if let Some(unit) = self.declared_units {
            if crate::units::declared_units_from_comments(&self.comments) != Some(unit) {
                out += &format!("comment units: {}\n", unit.name());
            }
        }
        if let Some(texture) = &self.texture_name {
            out += &format!("comment TextureFile {}\n", basename(texture));
        }
        if let Some(crs) = &self.crs {
            out += &format!("comment crs: {}\n", clean_comment(crs));
        }
        out += &format!("element vertex {}\n", self.vertices.len());
        out += "property double x\nproperty double y\nproperty double z\n";
        if has_color {
            out += "property uchar red\nproperty uchar green\nproperty uchar blue\n";
        }
        if has_alpha {
            out += "property uchar alpha\n";
        }
        if has_normal {
            out += "property double nx\nproperty double ny\nproperty double nz\n";
        }
        if has_uv {
            out += "property double u\nproperty double v\n";
        }
        if has_class {
            out += "property int classification\n";
        }
        if has_intensity {
            out += "property double intensity\n";
        }
        if has_gps {
            out += "property double gps_time\n";
        }
        for name in &vertex_scalars {
            out += &format!("property double {}\n", ply_property_name(name));
        }
        if !self.faces.is_empty() {
            out += &format!("element face {}\n", self.faces.len());
            out += "property list uchar int vertex_indices\n";
            if face_color {
                out += "property uchar red\nproperty uchar green\nproperty uchar blue\n";
            }
            if face_alpha {
                out += "property uchar alpha\n";
            }
            if face_class {
                out += "property int classification\n";
            }
            for name in &face_scalars {
                out += &format!("property double {}\n", ply_property_name(name));
            }
            if face_texcoord {
                out += "property list uchar double texcoord\n";
            }
        }
        out += "end_header\n";
        for v in &self.vertices {
            out += &format!(
                "{} {} {}",
                fmt_f64(v.pos[0]),
                fmt_f64(v.pos[1]),
                fmt_f64(v.pos[2])
            );
            if has_color {
                let c = v.color.unwrap_or([255, 255, 255, 255]);
                out += &format!(" {} {} {}", c[0], c[1], c[2]);
            }
            if has_alpha {
                out += &format!(" {}", v.color.map(|c| c[3]).unwrap_or(255));
            }
            if has_normal {
                let n = v.normal.unwrap_or([0.0, 0.0, 0.0]);
                out += &format!(" {} {} {}", fmt_f64(n[0]), fmt_f64(n[1]), fmt_f64(n[2]));
            }
            if has_uv {
                let uv = v.uv.unwrap_or([0.0, 0.0]);
                out += &format!(" {} {}", fmt_f64(uv[0]), fmt_f64(uv[1]));
            }
            if has_class {
                out += &format!(" {}", v.classification.unwrap_or(0));
            }
            if has_intensity {
                out += &format!(" {}", fmt_f64(v.intensity.unwrap_or(0.0)));
            }
            if has_gps {
                out += &format!(" {}", fmt_f64(v.gps_time.unwrap_or(0.0)));
            }
            for name in &vertex_scalars {
                out += &format!(" {}", fmt_f64(scalar_value(&v.scalars, name)));
            }
            out += "\n";
        }
        for face in &self.faces {
            out += &format!("{}", face.indices.len());
            for index in &face.indices {
                out += &format!(" {index}");
            }
            if face_color {
                let c = face.color.unwrap_or([255, 255, 255, 255]);
                out += &format!(" {} {} {}", c[0], c[1], c[2]);
            }
            if face_alpha {
                out += &format!(" {}", face.color.map(|c| c[3]).unwrap_or(255));
            }
            if face_class {
                out += &format!(" {}", face.classification.unwrap_or(0));
            }
            for name in &face_scalars {
                out += &format!(" {}", fmt_f64(scalar_value(&face.scalars, name)));
            }
            if face_texcoord {
                let coords: Vec<[f64; 2]> = if face.texcoords.len() == face.indices.len() {
                    face.texcoords.clone()
                } else {
                    face.indices
                        .iter()
                        .map(|&i| {
                            self.vertices
                                .get(i as usize)
                                .and_then(|v| v.uv)
                                .unwrap_or([0.0, 0.0])
                        })
                        .collect()
                };
                out += &format!(" {}", coords.len() * 2);
                for uv in coords {
                    out += &format!(" {} {}", fmt_f64(uv[0]), fmt_f64(uv[1]));
                }
            }
            out += "\n";
        }
        out.into_bytes()
    }
}

fn scene_from_ply_reader<R: Read + Seek>(mut reader: PlyReader<R>) -> Result<Scene> {
    let header = reader.header.clone();
    if header.vertex_count() > MAX_SCENE_VERTICES as u64
        || header.face_count() > MAX_SCENE_FACES as u64
    {
        return Err(PlyError::new(
            ErrorKind::UnsupportedInput,
            format!(
                "{} declares {} vertices and {} faces, beyond ScanForge's in-memory \
                 hub limit. Convert it as DXF only (streaming, resumable) or reduce \
                 it in the source application first.",
                reader.label(),
                header.vertex_count(),
                header.face_count()
            ),
        ));
    }
    let mut fields: Vec<String> = Vec::new();
    for element in &header.elements {
        for prop in &element.properties {
            let name = format!("{}.{}", element.name, prop.name());
            if !fields.contains(&name) {
                fields.push(name);
            }
        }
    }
    let mut scene = Scene {
        source_format: "PLY".to_string(),
        comments: cap_comments(&header.comments),
        declared_units: header.declared_units(),
        texture_name: header.texture_file().map(|t| basename(&t)),
        fields,
        ..Scene::default()
    };
    scene.crs = crs_from_comments(&scene.comments);
    for (i, element) in header.elements.iter().enumerate() {
        if i != header.vertex_element && Some(i) != header.face_element {
            scene.notes.push(format!(
                "PLY element \"{}\" ({} records) has no hub equivalent and was not carried",
                element.name, element.count
            ));
        }
    }

    const CHUNK: usize = 8192;
    reader.seek_element(header.vertex_element, 0)?;
    let mut chunk = Vec::new();
    loop {
        let read = reader.read_vertex_chunk(&mut chunk, CHUNK)?;
        if read == 0 {
            break;
        }
        for vertex in &chunk {
            let mut out = SceneVertex {
                pos: [vertex.x, vertex.y, vertex.z],
                color: vertex
                    .color
                    .map(|c| [c[0], c[1], c[2], vertex.alpha.unwrap_or(255)]),
                normal: vertex.normal,
                uv: vertex.uv,
                ..SceneVertex::default()
            };
            if out.color.is_none() {
                if let Some(alpha) = vertex.alpha {
                    out.color = Some([255, 255, 255, alpha]);
                }
            }
            split_extras(&vertex.extras, &mut out.classification, &mut out.scalars);
            for (name, value) in &vertex.extras {
                match name.as_str() {
                    "intensity" => out.intensity = Some(value.as_f64()),
                    "gps_time" | "gpstime" | "gpsTime" => out.gps_time = Some(value.as_f64()),
                    _ => {}
                }
            }
            out.scalars.retain(|(name, _)| {
                !matches!(
                    name.as_str(),
                    "intensity" | "gps_time" | "gpstime" | "gpsTime"
                )
            });
            scene.vertices.push(out);
        }
    }
    if let Some(face_element) = header.face_element {
        reader.seek_element(face_element, 0)?;
        let mut faces = Vec::new();
        loop {
            let read = reader.read_face_chunk(&mut faces, CHUNK)?;
            if read == 0 {
                break;
            }
            for face in &faces {
                let mut out = SceneFace {
                    indices: face.indices.clone(),
                    color: face
                        .color
                        .map(|c| [c[0], c[1], c[2], face.alpha.unwrap_or(255)]),
                    ..SceneFace::default()
                };
                if out.color.is_none() {
                    if let Some(alpha) = face.alpha {
                        out.color = Some([255, 255, 255, alpha]);
                    }
                }
                if face.texcoords.len() == face.indices.len() * 2 {
                    out.texcoords = face
                        .texcoords
                        .chunks(2)
                        .filter(|pair| pair.len() == 2)
                        .map(|pair| [pair[0], pair[1]])
                        .collect();
                }
                split_extras(&face.extras, &mut out.classification, &mut out.scalars);
                scene.faces.push(out);
            }
        }
    }
    scene.validate(reader.label())?;
    Ok(scene)
}

/// Split PLY extras into classification + remaining scalar fields.
/// Material-index properties stay scalar fields (they become DXF
/// layers/XDATA through the generated-PLY route, and OBJ groups).
fn split_extras(
    extras: &[(String, ScalarValue)],
    classification: &mut Option<i64>,
    scalars: &mut Vec<(String, f64)>,
) {
    for (name, value) in extras {
        match name.as_str() {
            "classification" | "class" => *classification = Some(value.as_i64()),
            _ => scalars.push((name.clone(), value.as_f64())),
        }
    }
}

/// Union of scalar field names across records, source order,
/// excluding names with dedicated scene handling.
pub fn scalar_union<'a>(records: impl Iterator<Item = &'a Vec<(String, f64)>>) -> Vec<String> {
    let mut names: Vec<String> = Vec::new();
    for scalars in records {
        for (name, _) in scalars {
            if is_dedicated_scalar(name) {
                continue;
            }
            if !names.contains(name) {
                names.push(name.clone());
            }
        }
    }
    names
}

/// Scalar names that have a dedicated scene field (never duplicated
/// into the generic scalar list by writers).
pub fn is_dedicated_scalar(name: &str) -> bool {
    matches!(
        name,
        "classification"
            | "class"
            | "intensity"
            | "gps_time"
            | "gpstime"
            | "gpsTime"
            | "x"
            | "y"
            | "z"
            | "red"
            | "green"
            | "blue"
            | "alpha"
            | "nx"
            | "ny"
            | "nz"
            | "u"
            | "v"
    )
}

/// Value of scalar `name` in a record (0.0 when absent).
pub fn scalar_value(scalars: &[(String, f64)], name: &str) -> f64 {
    scalars
        .iter()
        .find(|(n, _)| n == name)
        .map(|(_, v)| *v)
        .unwrap_or(0.0)
}

/// Basename of an untrusted file reference: directory components are
/// always stripped so a texture/MTL name can never escape the input
/// or job folder. Also strips quotes and control characters.
pub fn basename(name: &str) -> String {
    let trimmed = name.trim().trim_matches('"').trim_matches('\'');
    let base = trimmed.rsplit(['/', '\\']).next().unwrap_or(trimmed);
    base.chars()
        .filter(|c| !c.is_control())
        .take(255)
        .collect::<String>()
        .trim()
        .to_string()
}

/// Cap comment count/length and strip newlines.
pub fn cap_comments(comments: &[String]) -> Vec<String> {
    comments
        .iter()
        .take(MAX_COMMENTS)
        .map(|c| clean_comment(c))
        .filter(|c| !c.is_empty())
        .collect()
}

/// One-line, length-capped comment text.
pub fn clean_comment(text: &str) -> String {
    text.chars()
        .map(|c| if c == '\n' || c == '\r' { ' ' } else { c })
        .take(MAX_COMMENT_CHARS)
        .collect::<String>()
        .trim()
        .to_string()
}

/// CRS declared in comments (`crs: EPSG:32616`, `coordinate system:
/// ...`), if any. ScanForge's own writers emit `crs: ...`.
pub fn crs_from_comments(comments: &[String]) -> Option<String> {
    for comment in comments {
        let lower = comment.to_ascii_lowercase();
        for key in ["crs:", "crs =", "coordinate system:", "coordinatesystem:"] {
            if let Some(pos) = lower.find(key) {
                let value = comment[pos + key.len()..].trim();
                if !value.is_empty() {
                    return Some(value.chars().take(4096).collect());
                }
            }
        }
    }
    None
}

/// Shortest round-trip decimal, `-0` normalized (same contract as
/// the DXF coordinate formatter).
pub fn fmt_f64(value: f64) -> String {
    if value == 0.0 {
        "0".to_string()
    } else if value.is_finite() {
        format!("{value}")
    } else {
        "0".to_string()
    }
}

/// PLY-safe property name from an arbitrary scalar field name.
pub fn ply_property_name(name: &str) -> String {
    let clean: String = name
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '_' {
                c
            } else {
                '_'
            }
        })
        .take(128)
        .collect();
    if clean.is_empty()
        || clean
            .chars()
            .next()
            .map(|c| c.is_ascii_digit())
            .unwrap_or(false)
    {
        format!("field_{clean}")
    } else {
        clean
    }
}

/// EPSG code from a CRS string like `EPSG:32616` (also
/// `urn:ogc:def:crs:EPSG::32616`), if it is exactly that form.
pub fn epsg_code(crs: &str) -> Option<u32> {
    let trimmed = crs.trim();
    let lower = trimmed.to_ascii_lowercase();
    let digits = if let Some(rest) = lower.strip_prefix("epsg:") {
        rest.trim()
    } else {
        let pos = lower.rfind("epsg::")?;
        lower[pos + 6..].trim()
    };
    if digits.is_empty() || !digits.chars().all(|c| c.is_ascii_digit()) {
        return None;
    }
    digits.parse().ok()
}
