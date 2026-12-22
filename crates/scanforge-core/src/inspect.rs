//! Item #4 metadata: compact one-line + full-detail inventory for
//! every hub input format (PLY/OBJ/E57/LAS/LAZ/GLB).
//!
//! [`Metadata::describe`] is the one line front-ends show in file
//! lists, e.g. `mesh · 1,204,553 vertices · 2,401,208 faces ·
//! 12.0 × 8.0 × 5.8 m · units: meters · vertex color · normals ·
//! UV + texture · classification · GPS EPSG:32616 · no lighting`.
//! Absent lighting/texture/GPS are stated where relevant, per
//! Wade's locked scope. [`Metadata::detail_lines`] is the full
//! inventory the CLI `inspect` command and the job report print.
//!
//! Dispatch is by extension, with magic-byte fallback (PLY/GLB/
//! LAS/E57 signatures) when the extension is missing or unknown.
//! PLY inspection streams vertices/faces in chunks for bounds and
//! classification values without building a scene; the other
//! formats load through their readers (the hub is in-memory for
//! them anyway). LAZ inspection streams LASzip decompression
//! point-by-point (bounded memory).

use std::collections::HashSet;
use std::io::{Cursor, Read, Seek};
use std::path::Path;

use crate::convert::thousands;
use crate::error::{input_io_error, PlyError, Result};
use crate::model::{basename, cap_comments, crs_from_comments, Scene};
use crate::ply::{PlyReader, Source};
use crate::units::Unit;

/// Input format recognized by the hub.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InputFormat {
    /// PLY mesh/point cloud.
    Ply,
    /// Wavefront OBJ (+MTL sidecar).
    Obj,
    /// ASTM E57 point cloud.
    E57,
    /// ASPRS LAS point cloud.
    Las,
    /// LASzip-compressed LAS (streaming decompression).
    Laz,
    /// Binary glTF.
    Glb,
}

impl InputFormat {
    /// Display label (`PLY`, `OBJ`, ...).
    pub fn label(self) -> &'static str {
        match self {
            InputFormat::Ply => "PLY",
            InputFormat::Obj => "OBJ",
            InputFormat::E57 => "E57",
            InputFormat::Las => "LAS",
            InputFormat::Laz => "LAZ",
            InputFormat::Glb => "GLB",
        }
    }

    /// Format from a file name/label extension, if recognized.
    pub fn from_label(label: &str) -> Option<InputFormat> {
        let lower = label.to_ascii_lowercase();
        let extension = lower.rsplit('.').next()?;
        match extension {
            "ply" => Some(InputFormat::Ply),
            "obj" => Some(InputFormat::Obj),
            "e57" => Some(InputFormat::E57),
            "las" => Some(InputFormat::Las),
            "laz" => Some(InputFormat::Laz),
            "glb" => Some(InputFormat::Glb),
            _ => None,
        }
    }

    /// Format from magic bytes, if recognized.
    pub fn from_magic(bytes: &[u8]) -> Option<InputFormat> {
        if bytes.starts_with(b"ply\n") || bytes.starts_with(b"ply\r") {
            Some(InputFormat::Ply)
        } else if bytes.starts_with(b"glTF") {
            Some(InputFormat::Glb)
        } else if bytes.starts_with(b"LASF") {
            Some(InputFormat::Las)
        } else if bytes.starts_with(b"ASTM-E57") {
            Some(InputFormat::E57)
        } else {
            None
        }
    }

    /// Extension first, magic fallback.
    pub fn detect(label: &str, bytes: &[u8]) -> Option<InputFormat> {
        InputFormat::from_label(label).or_else(|| InputFormat::from_magic(bytes))
    }
}

/// Full metadata inventory for one input file.
#[derive(Debug, Clone, Default)]
pub struct Metadata {
    /// Format label (`PLY`, `OBJ`, `E57`, `LAS`, `GLB`).
    pub format: String,
    /// True for mesh, false for point cloud.
    pub is_mesh: bool,
    /// Vertex/point count.
    pub vertex_count: u64,
    /// Face count (0 for point clouds).
    pub face_count: u64,
    /// Bounds dimensions `[dx, dy, dz]` in source units.
    pub dims: Option<[f64; 3]>,
    /// Axis-aligned bounds `(min, max)`.
    pub bounds: Option<([f64; 3], [f64; 3])>,
    /// Units explicitly declared by the file, if any.
    pub declared_units: Option<Unit>,
    /// Vertices carry color.
    pub has_vertex_color: bool,
    /// Faces carry color.
    pub has_face_color: bool,
    /// Alpha below opaque somewhere.
    pub has_alpha: bool,
    /// Vertices carry normals.
    pub has_normals: bool,
    /// Texture coordinates present.
    pub has_uv: bool,
    /// Texture image file names referenced.
    pub texture_files: Vec<String>,
    /// Distinct classification value count, when classification
    /// data is present.
    pub classification_values: Option<usize>,
    /// Source field/property names.
    pub fields: Vec<String>,
    /// Coordinate reference system string, if declared.
    pub crs: Option<String>,
    /// GPS time present.
    pub gps: bool,
    /// Lighting present in the source.
    pub lighting: bool,
    /// Light count.
    pub lights: usize,
    /// Camera/image count.
    pub cameras: usize,
    /// Material count.
    pub material_count: usize,
    /// Header comments preserved.
    pub comments: Vec<String>,
    /// Reader notes (unsupported/dropped source data).
    pub notes: Vec<String>,
}

impl Metadata {
    /// Build metadata from a loaded scene.
    pub fn from_scene(scene: &Scene) -> Metadata {
        let classification = scene.classification_values();
        Metadata {
            format: scene.source_format.clone(),
            is_mesh: scene.is_mesh(),
            vertex_count: scene.vertices.len() as u64,
            face_count: scene.faces.len() as u64,
            dims: scene.dims(),
            bounds: scene.bounds(),
            declared_units: scene.declared_units,
            has_vertex_color: scene.has_vertex_color(),
            has_face_color: scene.has_face_color(),
            has_alpha: scene.has_alpha(),
            has_normals: scene.has_normals(),
            has_uv: scene.has_uv(),
            texture_files: scene.texture_files(),
            classification_values: if classification.is_empty() {
                None
            } else {
                Some(classification.len())
            },
            fields: scene.fields.clone(),
            crs: scene.crs.clone(),
            gps: scene.has_gps(),
            lighting: scene.lights > 0,
            lights: scene.lights,
            cameras: scene.cameras,
            material_count: scene.materials.len(),
            comments: scene.comments.clone(),
            notes: scene.notes.clone(),
        }
    }

    /// Compact one-line description (middle-dot separated).
    pub fn describe(&self) -> String {
        let mut parts: Vec<String> = Vec::new();
        parts.push(if self.is_mesh {
            "mesh".to_string()
        } else {
            "point cloud".to_string()
        });
        parts.push(format!("{} vertices", thousands(self.vertex_count)));
        if self.is_mesh {
            parts.push(format!("{} faces", thousands(self.face_count)));
        }
        if let Some(dims) = self.dims {
            let unit = self
                .declared_units
                .map(|u| format!(" {}", u.symbol()))
                .unwrap_or_default();
            parts.push(format!(
                "{:.1} × {:.1} × {:.1}{unit}",
                dims[0], dims[1], dims[2]
            ));
        }
        match self.declared_units {
            Some(unit) => parts.push(format!("units: {}", unit.name())),
            None => parts.push("units: not declared".to_string()),
        }
        if self.has_vertex_color && self.has_face_color {
            parts.push("vertex + face color".to_string());
        } else if self.has_vertex_color {
            parts.push("vertex color".to_string());
        } else if self.has_face_color {
            parts.push("face color".to_string());
        }
        if self.has_alpha {
            parts.push("alpha".to_string());
        }
        if self.has_normals {
            parts.push("normals".to_string());
        }
        match (self.has_uv, self.texture_files.is_empty()) {
            (true, false) => parts.push("UV + texture".to_string()),
            (true, true) => parts.push("UV, no texture".to_string()),
            (false, false) => parts.push(format!("texture {}", self.texture_files.join(", "))),
            (false, true) => parts.push("no texture".to_string()),
        }
        if let Some(values) = self.classification_values {
            if values == 1 {
                parts.push("classification (1 value)".to_string());
            } else {
                parts.push(format!("classification ({values} values)"));
            }
        }
        match (&self.crs, self.gps) {
            (Some(crs), true) => parts.push(format!("GPS {}", short_crs(crs))),
            (Some(crs), false) => parts.push(format!("CRS {}", short_crs(crs))),
            (None, true) => parts.push("GPS".to_string()),
            (None, false) => parts.push("no GPS".to_string()),
        }
        if self.lighting {
            parts.push(format!("lighting ({} lights)", self.lights));
        } else {
            parts.push("no lighting".to_string());
        }
        if self.cameras > 0 {
            parts.push(format!("{} cameras", self.cameras));
        }
        parts.join(" · ")
    }

    /// Full inventory, one fact per line.
    pub fn detail_lines(&self) -> Vec<String> {
        let mut lines = Vec::new();
        lines.push(format!("Format: {}", self.format));
        lines.push(format!(
            "Geometry: {}",
            if self.is_mesh { "mesh" } else { "point cloud" }
        ));
        lines.push(format!("Vertices: {}", thousands(self.vertex_count)));
        lines.push(format!("Faces: {}", thousands(self.face_count)));
        if let Some((min, max)) = self.bounds {
            lines.push(format!(
                "Bounds: ({}, {}, {}) to ({}, {}, {})",
                fmt_dim(min[0]),
                fmt_dim(min[1]),
                fmt_dim(min[2]),
                fmt_dim(max[0]),
                fmt_dim(max[1]),
                fmt_dim(max[2])
            ));
        }
        if let Some(dims) = self.dims {
            let unit = self
                .declared_units
                .map(|u| format!(" {}", u.symbol()))
                .unwrap_or_default();
            lines.push(format!(
                "Dimensions: {} × {} × {}{unit}",
                fmt_dim(dims[0]),
                fmt_dim(dims[1]),
                fmt_dim(dims[2])
            ));
        }
        lines.push(format!(
            "Declared units: {}",
            self.declared_units
                .map(|u| u.name().to_string())
                .unwrap_or_else(|| "not declared in file".to_string())
        ));
        lines.push(format!("Vertex color: {}", yes_no(self.has_vertex_color)));
        lines.push(format!("Face color: {}", yes_no(self.has_face_color)));
        lines.push(format!("Alpha: {}", yes_no(self.has_alpha)));
        lines.push(format!("Normals: {}", yes_no(self.has_normals)));
        lines.push(format!("UV coordinates: {}", yes_no(self.has_uv)));
        lines.push(format!(
            "Texture files: {}",
            if self.texture_files.is_empty() {
                "none".to_string()
            } else {
                self.texture_files.join(", ")
            }
        ));
        lines.push(format!("Materials: {}", self.material_count));
        lines.push(format!(
            "Classification: {}",
            self.classification_values
                .map(|n| format!("{n} distinct value(s)"))
                .unwrap_or_else(|| "none".to_string())
        ));
        lines.push(format!(
            "Fields: {}",
            if self.fields.is_empty() {
                "none recorded".to_string()
            } else {
                self.fields.join(", ")
            }
        ));
        lines.push(format!(
            "CRS: {}",
            self.crs.as_deref().unwrap_or("none declared")
        ));
        lines.push(format!("GPS time: {}", yes_no(self.gps)));
        lines.push(format!(
            "Lighting: {}",
            if self.lighting {
                format!(
                    "{} light(s) in source (not carried through conversion)",
                    self.lights
                )
            } else {
                "none in source".to_string()
            }
        ));
        lines.push(format!("Cameras/images: {}", self.cameras));
        if !self.comments.is_empty() {
            lines.push("Comments:".to_string());
            for comment in &self.comments {
                lines.push(format!("  {comment}"));
            }
        }
        if !self.notes.is_empty() {
            lines.push("Notes:".to_string());
            for note in &self.notes {
                lines.push(format!("  {note}"));
            }
        }
        lines
    }
}

fn yes_no(value: bool) -> &'static str {
    if value {
        "yes"
    } else {
        "no"
    }
}

fn fmt_dim(value: f64) -> String {
    if value == 0.0 {
        "0".to_string()
    } else if value.abs() >= 0.01 && value.abs() < 1_000_000.0 {
        let text = format!("{value:.3}");
        text.trim_end_matches('0').trim_end_matches('.').to_string()
    } else {
        format!("{value:.6e}")
    }
}

fn short_crs(crs: &str) -> String {
    let trimmed = crs.trim();
    if trimmed.len() <= 40 {
        trimmed.to_string()
    } else {
        format!("{}…", &trimmed[..trimmed.floor_char_boundary(40)])
    }
}

/// Inspect any hub input file (dispatch by extension/magic).
pub fn inspect_any_file(path: &Path) -> Result<Metadata> {
    let label = path.display().to_string();
    // Extension dispatch first so PLY inspection can stream and OBJ
    // can find its MTL/texture sidecars.
    match InputFormat::from_label(&label) {
        Some(InputFormat::Ply) => return inspect_ply_file(path),
        Some(InputFormat::Obj) => {
            let scene = crate::obj::read_obj_file_light(path)?;
            return Ok(Metadata::from_scene(&scene));
        }
        Some(InputFormat::Las) | Some(InputFormat::Laz) => {
            let file = std::fs::File::open(path).map_err(|e| input_io_error(&label, &e))?;
            let scene = crate::las::read_las_reader(std::io::BufReader::new(file), &label)?;
            return Ok(Metadata::from_scene(&scene));
        }
        _ => {}
    }
    let bytes = crate::obj::read_capped_file(path, &label)?;
    inspect_any_bytes(&bytes, &label)
}

/// Inspect any hub input from bytes (web path). OBJ MTL/texture
/// sidecars are unavailable from bytes alone and are noted.
pub fn inspect_any_bytes(bytes: &[u8], label: &str) -> Result<Metadata> {
    let format = InputFormat::detect(label, bytes).ok_or_else(|| unknown_format(label))?;
    match format {
        InputFormat::Ply => inspect_ply_bytes(bytes, label),
        InputFormat::Laz => {
            let scene = crate::las::read_las(bytes, label)?;
            Ok(Metadata::from_scene(&scene))
        }
        InputFormat::Obj => {
            let scene = crate::obj::read_obj(bytes, label, None)?;
            Ok(Metadata::from_scene(&scene))
        }
        InputFormat::Glb => {
            let scene = crate::glb::read_glb(bytes, label)?;
            Ok(Metadata::from_scene(&scene))
        }
        InputFormat::Las => {
            let scene = crate::las::read_las(bytes, label)?;
            Ok(Metadata::from_scene(&scene))
        }
        InputFormat::E57 => {
            let scene = crate::e57::read_e57(bytes, label)?;
            Ok(Metadata::from_scene(&scene))
        }
    }
}

/// Load any hub input file into a scene (hub conversion path).
pub fn load_scene_file(path: &Path) -> Result<Scene> {
    let label = path.display().to_string();
    match InputFormat::from_label(&label) {
        Some(InputFormat::Ply) => return Scene::from_ply_file(path),
        Some(InputFormat::Obj) => return crate::obj::read_obj_file(path),
        Some(InputFormat::Las) | Some(InputFormat::Laz) => {
            let file = std::fs::File::open(path).map_err(|e| input_io_error(&label, &e))?;
            return crate::las::read_las_reader(std::io::BufReader::new(file), &label);
        }
        _ => {}
    }
    let bytes = crate::obj::read_capped_file(path, &label)?;
    load_scene_bytes(&bytes, &label)
}

/// Load any hub input from bytes into a scene.
pub fn load_scene_bytes(bytes: &[u8], label: &str) -> Result<Scene> {
    let format = InputFormat::detect(label, bytes).ok_or_else(|| unknown_format(label))?;
    match format {
        InputFormat::Ply => Scene::from_ply_bytes(bytes, label),
        InputFormat::Obj => crate::obj::read_obj(bytes, label, None),
        InputFormat::Glb => crate::glb::read_glb(bytes, label),
        InputFormat::Las => crate::las::read_las(bytes, label),
        InputFormat::E57 => crate::e57::read_e57(bytes, label),
        InputFormat::Laz => crate::las::read_las(bytes, label),
    }
}

fn unknown_format(label: &str) -> PlyError {
    PlyError::unsupported_input(format!(
        "{label} is not a format ScanForge converts. Supported inputs: PLY \
         (.ply), OBJ+MTL (.obj), E57 (.e57), LAS (.las), LAZ (.laz), and \
         GLB (.glb) — export one of those from Metashape, Geomagic, Blender, \
         or ZBrush."
    ))
}

fn inspect_ply_file(path: &Path) -> Result<Metadata> {
    let file = std::fs::File::open(path)
        .map_err(|e| input_io_error(&format!("\"{}\"", path.display()), &e))?;
    let reader = PlyReader::open(Source::new(file, format!("\"{}\"", path.display())))?;
    inspect_ply_reader(reader)
}

fn inspect_ply_bytes(bytes: &[u8], label: &str) -> Result<Metadata> {
    let reader = PlyReader::open(Source::new(Cursor::new(bytes), format!("\"{label}\"")))?;
    inspect_ply_reader(reader)
}

/// Streaming PLY metadata: header facts plus a chunked vertex/face
/// scan for bounds, classification values, GPS, and alpha. Memory
/// stays bounded (distinct classification values capped).
fn inspect_ply_reader<R: Read + Seek>(mut reader: PlyReader<R>) -> Result<Metadata> {
    let header = reader.header.clone();
    let mut fields: Vec<String> = Vec::new();
    for element in &header.elements {
        for prop in &element.properties {
            let name = format!("{}.{}", element.name, prop.name());
            if !fields.contains(&name) {
                fields.push(name);
            }
        }
    }
    let comments = cap_comments(&header.comments);
    let mut metadata = Metadata {
        format: "PLY".to_string(),
        is_mesh: header.is_mesh(),
        vertex_count: header.vertex_count(),
        face_count: header.face_count(),
        declared_units: header.declared_units(),
        has_vertex_color: header.has_vertex_color(),
        has_face_color: header.has_face_color(),
        has_alpha: header.has_alpha(),
        has_normals: header.has_normals(),
        has_uv: header.has_uv(),
        texture_files: header
            .texture_file()
            .map(|t| vec![basename(&t)])
            .unwrap_or_default(),
        fields,
        crs: crs_from_comments(&comments),
        comments,
        ..Metadata::default()
    };

    const CHUNK: usize = 8192;
    let mut bounds: Option<([f64; 3], [f64; 3])> = None;
    let mut classification: HashSet<i64> = HashSet::new();
    let mut classification_capped = false;
    reader.seek_element(header.vertex_element, 0)?;
    let mut chunk = Vec::new();
    loop {
        let read = reader.read_vertex_chunk(&mut chunk, CHUNK)?;
        if read == 0 {
            break;
        }
        for vertex in &chunk {
            let pos = [vertex.x, vertex.y, vertex.z];
            match &mut bounds {
                None => bounds = Some((pos, pos)),
                Some((min, max)) => {
                    for axis in 0..3 {
                        min[axis] = min[axis].min(pos[axis]);
                        max[axis] = max[axis].max(pos[axis]);
                    }
                }
            }
            for (name, value) in &vertex.extras {
                match name.as_str() {
                    "classification" | "class" => {
                        if classification.len() < 100_000 {
                            classification.insert(value.as_i64());
                        } else {
                            classification_capped = true;
                        }
                    }
                    "gps_time" | "gpstime" | "gpsTime" => metadata.gps = true,
                    _ => {}
                }
            }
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
                for (name, value) in &face.extras {
                    if matches!(name.as_str(), "classification" | "class")
                        && classification.len() < 100_000
                    {
                        classification.insert(value.as_i64());
                    }
                }
            }
        }
    }
    metadata.bounds = bounds;
    metadata.dims = bounds.map(|(min, max)| [max[0] - min[0], max[1] - min[1], max[2] - min[2]]);
    if !classification.is_empty() {
        metadata.classification_values = Some(classification.len());
        if classification_capped {
            metadata.notes.push(
                "classification value count was capped during inspection \
                 (more than 100,000 distinct values)"
                    .into(),
            );
        }
    }
    Ok(metadata)
}
