//! glTF 2.0 binary (GLB) read/write (hand-written, zero
//! dependencies, including the capped JSON parser).
//!
//! Writer: coordinates scaled to true meters when the declared
//! units are a known non-meter unit (glTF is meters by
//! specification; unknown units warn and pass through), positions
//! (f32 — the report names the precision limit
//! when coordinates are large), normals, UVs, `COLOR_0`, u32
//! indices, one primitive per material group, PBR
//! `baseColorFactor` + embedded `baseColorTexture` (PNG/JPEG bytes
//! as supplied, never transcoded), points mode (0) for point
//! clouds, custom attributes `_CLASSIFICATION` / `_INTENSITY` /
//! `_GPS_TIME` when present, and `extras.scanforge` metadata
//! (CRS, units, classification values, comments). Scalar fields
//! beyond those have no glTF home and go to the hub sidecar/report.
//!
//! Reader: JSON chunk (capped size/depth/node count) + BIN chunk,
//! accessors/bufferViews (including interleaved stride and
//! normalized integers), POSITION/NORMAL/TEXCOORD_0/COLOR_0/
//! indices and the custom attributes above, material base color
//! and embedded texture extraction, node transforms (TRS/matrix)
//! applied to geometry, triangle strip/fan conversion, points
//! mode, and light/camera counts (`KHR_lights_punctual`, `cameras`)
//! for metadata. External buffers/images and sparse accessors are
//! named errors, not silent skips.

use std::collections::HashMap;

use crate::error::{PlyError, Result};
use crate::model::{
    basename, cap_comments, clean_comment, crs_from_comments, Material, Scene, SceneFace,
    SceneVertex, Texture, MAX_SCENE_FACES, MAX_SCENE_VERTICES,
};
use crate::obj::effective_materials;
use crate::units::Unit;

const MAX_JSON_BYTES: usize = 64 << 20;
const MAX_JSON_DEPTH: usize = 64;
const MAX_JSON_NODES: usize = 4_000_000;

// ---------------------------------------------------------------------------
// Minimal JSON value + parser (capped, no recursion beyond depth cap)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq)]
enum Json {
    Null,
    Bool(bool),
    Num(f64),
    Str(String),
    Arr(Vec<Json>),
    Obj(Vec<(String, Json)>),
}

impl Json {
    fn get(&self, key: &str) -> Option<&Json> {
        match self {
            Json::Obj(pairs) => pairs.iter().find(|(k, _)| k == key).map(|(_, v)| v),
            _ => None,
        }
    }
    fn as_arr(&self) -> Option<&[Json]> {
        match self {
            Json::Arr(items) => Some(items),
            _ => None,
        }
    }
    fn as_str(&self) -> Option<&str> {
        match self {
            Json::Str(text) => Some(text),
            _ => None,
        }
    }
    fn as_f64(&self) -> Option<f64> {
        match self {
            Json::Num(value) => Some(*value),
            _ => None,
        }
    }
    fn as_usize(&self) -> Option<usize> {
        self.as_f64().and_then(|v| {
            if v >= 0.0 && v <= usize::MAX as f64 && v.fract() == 0.0 {
                Some(v as usize)
            } else {
                None
            }
        })
    }
    fn as_bool(&self) -> Option<bool> {
        match self {
            Json::Bool(value) => Some(*value),
            _ => None,
        }
    }
}

struct JsonParser<'a> {
    bytes: &'a [u8],
    pos: usize,
    nodes: usize,
    label: &'a str,
}

impl<'a> JsonParser<'a> {
    fn error(&self, why: &str) -> PlyError {
        PlyError::invalid_input(format!(
            "{} GLB JSON is malformed at byte {}: {why}. The file is corrupt; \
             re-export it from the source application.",
            self.label, self.pos
        ))
    }
    fn skip_ws(&mut self) {
        while self.pos < self.bytes.len()
            && matches!(self.bytes[self.pos], b' ' | b'\t' | b'\n' | b'\r')
        {
            self.pos += 1;
        }
    }
    fn peek(&mut self) -> Result<u8> {
        self.skip_ws();
        self.bytes
            .get(self.pos)
            .copied()
            .ok_or_else(|| self.error("unexpected end of JSON"))
    }
    fn parse(&mut self) -> Result<Json> {
        let value = self.value(0)?;
        self.skip_ws();
        if self.pos != self.bytes.len() {
            return Err(self.error("trailing data after the JSON value"));
        }
        Ok(value)
    }
    fn value(&mut self, depth: usize) -> Result<Json> {
        if depth > MAX_JSON_DEPTH {
            return Err(self.error("nesting deeper than the safety limit"));
        }
        self.nodes += 1;
        if self.nodes > MAX_JSON_NODES {
            return Err(self.error("more JSON values than the safety limit"));
        }
        match self.peek()? {
            b'{' => {
                self.pos += 1;
                let mut pairs = Vec::new();
                if self.peek()? == b'}' {
                    self.pos += 1;
                    return Ok(Json::Obj(pairs));
                }
                loop {
                    let key = match self.value(depth + 1)? {
                        Json::Str(text) => text,
                        _ => return Err(self.error("object key is not a string")),
                    };
                    if self.peek()? != b':' {
                        return Err(self.error("expected ':' in object"));
                    }
                    self.pos += 1;
                    let value = self.value(depth + 1)?;
                    pairs.push((key, value));
                    match self.peek()? {
                        b',' => self.pos += 1,
                        b'}' => {
                            self.pos += 1;
                            return Ok(Json::Obj(pairs));
                        }
                        _ => return Err(self.error("expected ',' or '}' in object")),
                    }
                }
            }
            b'[' => {
                self.pos += 1;
                let mut items = Vec::new();
                if self.peek()? == b']' {
                    self.pos += 1;
                    return Ok(Json::Arr(items));
                }
                loop {
                    items.push(self.value(depth + 1)?);
                    match self.peek()? {
                        b',' => self.pos += 1,
                        b']' => {
                            self.pos += 1;
                            return Ok(Json::Arr(items));
                        }
                        _ => return Err(self.error("expected ',' or ']' in array")),
                    }
                }
            }
            b'"' => Ok(Json::Str(self.string()?)),
            b't' => self.literal("true", Json::Bool(true)),
            b'f' => self.literal("false", Json::Bool(false)),
            b'n' => self.literal("null", Json::Null),
            _ => self.number(),
        }
    }
    fn literal(&mut self, text: &str, value: Json) -> Result<Json> {
        if self.bytes[self.pos..].starts_with(text.as_bytes()) {
            self.pos += text.len();
            Ok(value)
        } else {
            Err(self.error("invalid literal"))
        }
    }
    fn number(&mut self) -> Result<Json> {
        let start = self.pos;
        while self.pos < self.bytes.len()
            && matches!(
                self.bytes[self.pos],
                b'0'..=b'9' | b'-' | b'+' | b'.' | b'e' | b'E'
            )
        {
            self.pos += 1;
        }
        let text = std::str::from_utf8(&self.bytes[start..self.pos])
            .map_err(|_| self.error("invalid number"))?;
        text.parse::<f64>()
            .map(Json::Num)
            .map_err(|_| self.error("invalid number"))
    }
    fn string(&mut self) -> Result<String> {
        // Caller peeked the opening quote.
        self.pos += 1;
        let mut out = String::new();
        loop {
            let byte = *self
                .bytes
                .get(self.pos)
                .ok_or_else(|| self.error("unterminated string"))?;
            self.pos += 1;
            match byte {
                b'"' => return Ok(out),
                b'\\' => {
                    let esc = *self
                        .bytes
                        .get(self.pos)
                        .ok_or_else(|| self.error("unterminated escape"))?;
                    self.pos += 1;
                    match esc {
                        b'"' => out.push('"'),
                        b'\\' => out.push('\\'),
                        b'/' => out.push('/'),
                        b'b' => out.push('\u{0008}'),
                        b'f' => out.push('\u{000C}'),
                        b'n' => out.push('\n'),
                        b'r' => out.push('\r'),
                        b't' => out.push('\t'),
                        b'u' => {
                            let first = self.hex4()?;
                            if (0xD800..0xDC00).contains(&first) {
                                // Surrogate pair.
                                if self.bytes[self.pos..].starts_with(b"\\u") {
                                    self.pos += 2;
                                    let second = self.hex4()?;
                                    let code = 0x10000
                                        + ((first - 0xD800) << 10)
                                        + second.saturating_sub(0xDC00);
                                    out.push(char::from_u32(code).unwrap_or('\u{FFFD}'));
                                } else {
                                    out.push('\u{FFFD}');
                                }
                            } else {
                                out.push(char::from_u32(first).unwrap_or('\u{FFFD}'));
                            }
                        }
                        _ => return Err(self.error("invalid string escape")),
                    }
                }
                _ => {
                    // Copy the full UTF-8 sequence.
                    let start = self.pos - 1;
                    let width = utf8_width(byte);
                    let end = (start + width).min(self.bytes.len());
                    match std::str::from_utf8(&self.bytes[start..end]) {
                        Ok(text) => {
                            out.push_str(text);
                            self.pos = end;
                        }
                        Err(_) => return Err(self.error("invalid UTF-8 in string")),
                    }
                }
            }
            if out.len() > (1 << 20) {
                return Err(self.error("string longer than the safety limit"));
            }
        }
    }
    fn hex4(&mut self) -> Result<u32> {
        if self.pos + 4 > self.bytes.len() {
            return Err(self.error("truncated \\u escape"));
        }
        let text = std::str::from_utf8(&self.bytes[self.pos..self.pos + 4])
            .map_err(|_| self.error("invalid \\u escape"))?;
        let value = u32::from_str_radix(text, 16).map_err(|_| self.error("invalid \\u escape"))?;
        self.pos += 4;
        Ok(value)
    }
}

fn utf8_width(first: u8) -> usize {
    if first < 0x80 {
        1
    } else if first >> 5 == 0b110 {
        2
    } else if first >> 4 == 0b1110 {
        3
    } else {
        4
    }
}

/// JSON string escaping for the writer.
pub fn json_escape(text: &str) -> String {
    let mut out = String::with_capacity(text.len() + 2);
    for ch in text.chars() {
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
    out
}

fn json_num(value: f64) -> String {
    if value.is_finite() {
        format!("{value}")
    } else {
        "0".to_string()
    }
}

// ---------------------------------------------------------------------------
// Writer
// ---------------------------------------------------------------------------

/// Serialize a scene as GLB. Coordinates are scaled to true
/// meters when the declared units are a known non-meter unit
/// (glTF is meters by specification). Returns bytes plus
/// honest-limit notes.
pub fn write_glb(scene: &Scene) -> (Vec<u8>, Vec<String>) {
    let (scene, scale_note) = scene.meters_cow("GLB");
    let (bytes, mut notes) = write_glb_meters(&scene);
    if let Some(note) = scale_note {
        notes.insert(0, note);
    }
    (bytes, notes)
}

fn write_glb_meters(scene: &Scene) -> (Vec<u8>, Vec<String>) {
    let mut notes = Vec::new();
    let materials = effective_materials(scene);
    let vertex_count = scene.vertices.len();
    let has_normal = scene.has_normals();
    let has_uv = scene.vertices.iter().any(|v| v.uv.is_some());
    let has_color = scene.has_vertex_color();
    let color_alpha = scene
        .vertices
        .iter()
        .any(|v| v.color.map(|c| c[3] < 255).unwrap_or(false));
    let has_class = scene.vertices.iter().any(|v| v.classification.is_some());
    let has_intensity = scene.has_intensity();
    let has_gps = scene.has_gps();

    let max_abs = scene
        .vertices
        .iter()
        .flat_map(|v| v.pos)
        .fold(0.0f64, |acc, c| acc.max(c.abs()));
    if max_abs > 1000.0 {
        notes.push(format!(
            "GLB positions are 32-bit float; at coordinate magnitude {max_abs:.0} \
             the representable step is about {:.4} units, so fine detail may \
             shift slightly (DXF/E57/LAS outputs keep full precision)",
            max_abs * f32::EPSILON as f64
        ));
    }
    if has_gps {
        notes.push(
            "GPS time is stored in GLB as a 32-bit float custom attribute \
             (_GPS_TIME); sub-second precision may be lost at large epochs"
                .into(),
        );
    }

    // Binary buffer assembly with bufferView/accessor bookkeeping.
    let mut bin: Vec<u8> = Vec::new();
    let mut views: Vec<String> = Vec::new();
    let mut accessors: Vec<String> = Vec::new();
    let mut add_view = |bin: &mut Vec<u8>, data: &[u8], target: Option<u32>| -> usize {
        while !bin.len().is_multiple_of(4) {
            bin.push(0);
        }
        let offset = bin.len();
        bin.extend_from_slice(data);
        let index = views.len();
        let target_text = target
            .map(|t| format!(r#","target":{t}"#))
            .unwrap_or_default();
        views.push(format!(
            r#"{{"buffer":0,"byteOffset":{offset},"byteLength":{}{target_text}}}"#,
            data.len()
        ));
        index
    };

    // POSITION (f32 vec3, min/max required by spec).
    let mut positions = Vec::with_capacity(vertex_count * 12);
    let (min, max) = scene.bounds().unwrap_or(([0.0; 3], [0.0; 3]));
    for v in &scene.vertices {
        for coordinate in v.pos {
            positions.extend_from_slice(&(coordinate as f32).to_le_bytes());
        }
    }
    let position_view = add_view(&mut bin, &positions, Some(34962));
    let position_accessor = accessors.len();
    accessors.push(format!(
        r#"{{"bufferView":{position_view},"componentType":5126,"count":{vertex_count},"type":"VEC3","min":[{},{},{}],"max":[{},{},{}]}}"#,
        json_num(min[0] as f32 as f64),
        json_num(min[1] as f32 as f64),
        json_num(min[2] as f32 as f64),
        json_num(max[0] as f32 as f64),
        json_num(max[1] as f32 as f64),
        json_num(max[2] as f32 as f64)
    ));

    let mut attributes: Vec<(String, usize)> = vec![("POSITION".to_string(), position_accessor)];

    if has_normal {
        let mut data = Vec::with_capacity(vertex_count * 12);
        for v in &scene.vertices {
            let n = normalize(v.normal.unwrap_or([0.0, 0.0, 1.0]));
            for component in n {
                data.extend_from_slice(&(component as f32).to_le_bytes());
            }
        }
        let view = add_view(&mut bin, &data, Some(34962));
        attributes.push(("NORMAL".into(), accessors.len()));
        accessors.push(format!(
            r#"{{"bufferView":{view},"componentType":5126,"count":{vertex_count},"type":"VEC3"}}"#
        ));
    }
    if has_uv {
        let mut data = Vec::with_capacity(vertex_count * 8);
        for v in &scene.vertices {
            let uv = v.uv.unwrap_or([0.0, 0.0]);
            data.extend_from_slice(&(uv[0] as f32).to_le_bytes());
            data.extend_from_slice(&(uv[1] as f32).to_le_bytes());
        }
        let view = add_view(&mut bin, &data, Some(34962));
        attributes.push(("TEXCOORD_0".into(), accessors.len()));
        accessors.push(format!(
            r#"{{"bufferView":{view},"componentType":5126,"count":{vertex_count},"type":"VEC2"}}"#
        ));
    }
    if has_color {
        let channels = if color_alpha { 4 } else { 3 };
        let mut data = Vec::with_capacity(vertex_count * channels);
        for v in &scene.vertices {
            let c = v.color.unwrap_or([255, 255, 255, 255]);
            data.extend_from_slice(&c[..channels]);
        }
        let view = add_view(&mut bin, &data, Some(34962));
        attributes.push(("COLOR_0".into(), accessors.len()));
        accessors.push(format!(
            r#"{{"bufferView":{view},"componentType":5121,"count":{vertex_count},"type":"{}","normalized":true}}"#,
            if color_alpha { "VEC4" } else { "VEC3" }
        ));
    }
    for (name, present, extract) in [
        ("_CLASSIFICATION", has_class, 0usize),
        ("_INTENSITY", has_intensity, 1usize),
        ("_GPS_TIME", has_gps, 2usize),
    ] {
        if !present {
            continue;
        }
        let mut data = Vec::with_capacity(vertex_count * 4);
        for v in &scene.vertices {
            let value = match extract {
                0 => v.classification.unwrap_or(0) as f32,
                1 => v.intensity.unwrap_or(0.0) as f32,
                _ => v.gps_time.unwrap_or(0.0) as f32,
            };
            data.extend_from_slice(&value.to_le_bytes());
        }
        let view = add_view(&mut bin, &data, Some(34962));
        attributes.push((name.into(), accessors.len()));
        accessors.push(format!(
            r#"{{"bufferView":{view},"componentType":5126,"count":{vertex_count},"type":"SCALAR"}}"#
        ));
    }

    // Texture images (only PNG/JPEG can embed in glTF).
    let mut images: Vec<String> = Vec::new();
    let mut textures_json: Vec<String> = Vec::new();
    let mut texture_index_by_name: HashMap<String, usize> = HashMap::new();
    for texture in &scene.textures {
        let mime = if texture.bytes.starts_with(&[0x89, b'P', b'N', b'G']) {
            Some("image/png")
        } else if texture.bytes.starts_with(&[0xFF, 0xD8]) {
            Some("image/jpeg")
        } else {
            None
        };
        let Some(mime) = mime else {
            notes.push(format!(
                "texture image {} is not PNG/JPEG, so it cannot embed in GLB; it \
                 is written as a sidecar file instead",
                texture.name
            ));
            continue;
        };
        let view = add_view(&mut bin, &texture.bytes, None);
        let image_index = images.len();
        images.push(format!(
            r#"{{"bufferView":{view},"mimeType":"{mime}","name":"{}"}}"#,
            json_escape(&basename(&texture.name))
        ));
        texture_index_by_name.insert(basename(&texture.name), textures_json.len());
        textures_json.push(format!(r#"{{"source":{image_index}}}"#));
    }

    // Materials JSON (at least one).
    let write_materials: Vec<Material> = if materials.is_empty() {
        vec![Material {
            name: "ScanForge".to_string(),
            diffuse: Some([1.0, 1.0, 1.0, 1.0]),
            texture: None,
        }]
    } else {
        materials.clone()
    };
    let mut materials_json: Vec<String> = Vec::new();
    for material in &write_materials {
        let diffuse = material.diffuse.unwrap_or([1.0, 1.0, 1.0, 1.0]);
        let texture_part = material
            .texture
            .as_ref()
            .and_then(|name| texture_index_by_name.get(&basename(name)))
            .map(|index| format!(r#","baseColorTexture":{{"index":{index}}}"#))
            .unwrap_or_default();
        let alpha_mode = if diffuse[3] < 1.0 || color_alpha {
            r#","alphaMode":"BLEND""#
        } else {
            ""
        };
        materials_json.push(format!(
            r#"{{"name":"{}","pbrMetallicRoughness":{{"baseColorFactor":[{},{},{},{}]{texture_part},"metallicFactor":0,"roughnessFactor":1}}{alpha_mode},"doubleSided":true}}"#,
            json_escape(&material.name),
            json_num(diffuse[0]),
            json_num(diffuse[1]),
            json_num(diffuse[2]),
            json_num(diffuse[3])
        ));
    }

    // Primitives: points, or one per material group.
    let attributes_json = attributes
        .iter()
        .map(|(name, index)| format!(r#""{name}":{index}"#))
        .collect::<Vec<_>>()
        .join(",");
    let mut primitives: Vec<String> = Vec::new();
    if scene.faces.is_empty() {
        primitives.push(format!(
            r#"{{"attributes":{{{attributes_json}}},"material":0,"mode":0}}"#
        ));
    } else {
        let mut groups: Vec<(usize, Vec<u32>)> = Vec::new();
        for face in &scene.faces {
            let material_index = face
                .material
                .as_ref()
                .and_then(|name| write_materials.iter().position(|m| &m.name == name))
                .or_else(|| {
                    write_materials
                        .iter()
                        .position(|m| m.name == "ScanForgeTexture")
                })
                .unwrap_or(0);
            let entry = match groups
                .iter_mut()
                .find(|(index, _)| *index == material_index)
            {
                Some(entry) => entry,
                None => {
                    groups.push((material_index, Vec::new()));
                    groups.last_mut().expect("just pushed")
                }
            };
            // Fan triangulation.
            for corner in 1..face.indices.len().saturating_sub(1) {
                entry.1.push(face.indices[0]);
                entry.1.push(face.indices[corner]);
                entry.1.push(face.indices[corner + 1]);
            }
        }
        for (material_index, indices) in groups {
            let mut data = Vec::with_capacity(indices.len() * 4);
            for index in &indices {
                data.extend_from_slice(&index.to_le_bytes());
            }
            let view = add_view(&mut bin, &data, Some(34963));
            let accessor = accessors.len();
            accessors.push(format!(
                r#"{{"bufferView":{view},"componentType":5125,"count":{},"type":"SCALAR"}}"#,
                indices.len()
            ));
            primitives.push(format!(
                r#"{{"attributes":{{{attributes_json}}},"indices":{accessor},"material":{material_index},"mode":4}}"#
            ));
        }
    }

    while !bin.len().is_multiple_of(4) {
        bin.push(0);
    }
    let classification_values = scene
        .classification_values()
        .iter()
        .map(|v| v.to_string())
        .collect::<Vec<_>>()
        .join(",");
    let comments_json = scene
        .comments
        .iter()
        .take(100)
        .map(|c| format!(r#""{}""#, json_escape(&clean_comment(c))))
        .collect::<Vec<_>>()
        .join(",");
    let extras = format!(
        r#"{{"scanforge":{{"crs":{},"units":{},"classificationValues":[{classification_values}],"comments":[{comments_json}],"sourceFormat":"{}"}}}}"#,
        scene
            .crs
            .as_ref()
            .map(|c| format!(r#""{}""#, json_escape(c)))
            .unwrap_or_else(|| "null".to_string()),
        scene
            .declared_units
            .map(|u| format!(r#""{}""#, u.name()))
            .unwrap_or_else(|| "null".to_string()),
        json_escape(&scene.source_format)
    );
    let images_part = if images.is_empty() {
        String::new()
    } else {
        format!(
            r#","images":[{}],"textures":[{}]"#,
            images.join(","),
            textures_json.join(",")
        )
    };
    let json = format!(
        r#"{{"asset":{{"version":"2.0","generator":"ScanForge {}"}},"scene":0,"scenes":[{{"nodes":[0],"extras":{extras}}}],"nodes":[{{"mesh":0,"name":"ScanForge"}}],"meshes":[{{"primitives":[{}]}}],"materials":[{}],"accessors":[{}],"bufferViews":[{}],"buffers":[{{"byteLength":{}}}]{images_part},"extras":{extras}}}"#,
        crate::VERSION,
        primitives.join(","),
        materials_json.join(","),
        accessors.join(","),
        views.join(","),
        bin.len()
    );
    let mut json_bytes = json.into_bytes();
    while json_bytes.len() % 4 != 0 {
        json_bytes.push(b' ');
    }
    let total = 12 + 8 + json_bytes.len() + 8 + bin.len();
    let mut out = Vec::with_capacity(total);
    out.extend_from_slice(b"glTF");
    out.extend_from_slice(&2u32.to_le_bytes());
    out.extend_from_slice(&(total as u32).to_le_bytes());
    out.extend_from_slice(&(json_bytes.len() as u32).to_le_bytes());
    out.extend_from_slice(b"JSON");
    out.extend_from_slice(&json_bytes);
    out.extend_from_slice(&(bin.len() as u32).to_le_bytes());
    out.extend_from_slice(b"BIN\0");
    out.extend_from_slice(&bin);
    (out, notes)
}

fn normalize(n: [f64; 3]) -> [f64; 3] {
    let length = (n[0] * n[0] + n[1] * n[1] + n[2] * n[2]).sqrt();
    if length > 0.0 && length.is_finite() {
        [n[0] / length, n[1] / length, n[2] / length]
    } else {
        [0.0, 0.0, 1.0]
    }
}

// ---------------------------------------------------------------------------
// Reader
// ---------------------------------------------------------------------------

/// Read GLB bytes into a scene.
pub fn read_glb(bytes: &[u8], label: &str) -> Result<Scene> {
    if bytes.len() < 20 || &bytes[0..4] != b"glTF" {
        return Err(PlyError::invalid_input(format!(
            "{label} does not start with the GLB signature \"glTF\". It is not a \
             binary glTF file (a text .gltf needs its buffers; export GLB from \
             the source application)."
        )));
    }
    let version = u32_at(bytes, 4);
    if version != 2 {
        return Err(PlyError::unsupported_input(format!(
            "{label} is glTF version {version}; ScanForge reads glTF 2.0 GLB. \
             Re-export as glTF 2.0 binary from the source application."
        )));
    }
    let declared_length = u32_at(bytes, 8) as usize;
    if declared_length > bytes.len() {
        return Err(PlyError::truncated_input(format!(
            "{label} declares {declared_length} bytes but the file is {} bytes. \
             The file is truncated.",
            bytes.len()
        )));
    }
    let mut json_bytes: Option<&[u8]> = None;
    let mut bin: &[u8] = &[];
    let mut cursor = 12usize;
    while cursor + 8 <= declared_length.min(bytes.len()) {
        let chunk_length = u32_at(bytes, cursor) as usize;
        let chunk_type = &bytes[cursor + 4..cursor + 8];
        let data_start = cursor + 8;
        let data_end = data_start.checked_add(chunk_length).ok_or_else(|| {
            PlyError::invalid_input(format!("{label} GLB chunk length overflows."))
        })?;
        if data_end > bytes.len() {
            return Err(PlyError::truncated_input(format!(
                "{label} GLB chunk at {cursor} needs {chunk_length} bytes but the \
                 file ends early. The file is truncated."
            )));
        }
        match chunk_type {
            b"JSON" => json_bytes = Some(&bytes[data_start..data_end]),
            b"BIN\0" => bin = &bytes[data_start..data_end],
            _ => {}
        }
        cursor = data_end;
    }
    let json_bytes = json_bytes.ok_or_else(|| {
        PlyError::invalid_input(format!(
            "{label} GLB has no JSON chunk. The file is corrupt."
        ))
    })?;
    if json_bytes.len() > MAX_JSON_BYTES {
        return Err(PlyError::unsupported_input(format!(
            "{label} GLB JSON is {} bytes, beyond ScanForge's safety limit.",
            json_bytes.len()
        )));
    }
    let mut parser = JsonParser {
        bytes: json_bytes,
        pos: 0,
        nodes: 0,
        label,
    };
    let root = parser.parse()?;

    let mut scene = Scene {
        source_format: "GLB".to_string(),
        // glTF coordinates are meters by specification unless our
        // extras say otherwise.
        declared_units: Some(Unit::Meter),
        ..Scene::default()
    };
    if let Some(extras) = root
        .get("extras")
        .and_then(|e| e.get("scanforge"))
        .or_else(|| {
            root.get("scenes")
                .and_then(|s| s.as_arr())
                .and_then(|s| s.first())
                .and_then(|s| s.get("extras"))
                .and_then(|e| e.get("scanforge"))
        })
    {
        if let Some(crs) = extras.get("crs").and_then(|v| v.as_str()) {
            scene.crs = Some(crs.chars().take(4096).collect());
        }
        if let Some(units) = extras.get("units").and_then(|v| v.as_str()) {
            if let Ok(unit) = Unit::parse(units) {
                scene.declared_units = Some(unit);
            }
        }
        if let Some(comments) = extras.get("comments").and_then(|v| v.as_arr()) {
            scene.comments = cap_comments(
                &comments
                    .iter()
                    .filter_map(|c| c.as_str().map(|s| s.to_string()))
                    .collect::<Vec<_>>(),
            );
        }
    }
    if scene.crs.is_none() {
        scene.crs = crs_from_comments(&scene.comments);
    }
    scene.cameras = root
        .get("cameras")
        .and_then(|c| c.as_arr())
        .map(|c| c.len())
        .unwrap_or(0);
    scene.lights = root
        .get("extensions")
        .and_then(|e| e.get("KHR_lights_punctual"))
        .and_then(|e| e.get("lights"))
        .and_then(|l| l.as_arr())
        .map(|l| l.len())
        .unwrap_or(0);
    if scene.lights > 0 {
        scene.notes.push(format!(
            "GLB contains {} light(s); ScanForge counts lights for metadata but \
             does not carry them through conversion",
            scene.lights
        ));
    }
    if scene.cameras > 0 {
        scene.notes.push(format!(
            "GLB contains {} camera(s); ScanForge counts cameras for metadata but \
             does not carry them through conversion",
            scene.cameras
        ));
    }

    // Buffers: only the embedded BIN buffer is supported.
    if let Some(buffers) = root.get("buffers").and_then(|b| b.as_arr()) {
        for (i, buffer) in buffers.iter().enumerate() {
            if buffer.get("uri").is_some() {
                return Err(PlyError::unsupported_input(format!(
                    "{label} GLB buffer {i} is an external file reference; \
                     ScanForge reads self-contained GLB only. Re-export as a \
                     single .glb with embedded buffers."
                )));
            }
        }
    }

    // Materials + embedded textures.
    let images = root.get("images").and_then(|i| i.as_arr()).unwrap_or(&[]);
    let textures = root.get("textures").and_then(|t| t.as_arr()).unwrap_or(&[]);
    let mut image_texture_name: HashMap<usize, String> = HashMap::new();
    for (i, image) in images.iter().enumerate() {
        if image.get("uri").is_some() {
            scene.notes.push(format!(
                "GLB image {i} is an external reference and was not read; export \
                 a self-contained GLB to carry textures"
            ));
            continue;
        }
        let Some(view_index) = image.get("bufferView").and_then(|v| v.as_usize()) else {
            continue;
        };
        let data = buffer_view_bytes(&root, bin, view_index, label)?;
        let mime = image.get("mimeType").and_then(|m| m.as_str()).unwrap_or("");
        let extension = if mime.contains("jpeg") || mime.contains("jpg") {
            "jpg"
        } else {
            "png"
        };
        let name = image
            .get("name")
            .and_then(|n| n.as_str())
            .map(basename)
            .filter(|n| n.contains('.'))
            .unwrap_or_else(|| format!("texture_{i}.{extension}"));
        image_texture_name.insert(i, name.clone());
        scene.textures.push(Texture {
            name,
            bytes: data.to_vec(),
        });
    }
    if let Some(materials) = root.get("materials").and_then(|m| m.as_arr()) {
        for (i, material) in materials.iter().enumerate() {
            let name = material
                .get("name")
                .and_then(|n| n.as_str())
                .map(|n| clean_comment(n).chars().take(255).collect::<String>())
                .filter(|n| !n.is_empty())
                .unwrap_or_else(|| format!("material_{i}"));
            let pbr = material.get("pbrMetallicRoughness");
            let diffuse = pbr
                .and_then(|p| p.get("baseColorFactor"))
                .and_then(|f| f.as_arr())
                .and_then(|values| {
                    if values.len() >= 3 {
                        Some([
                            values[0].as_f64().unwrap_or(1.0),
                            values[1].as_f64().unwrap_or(1.0),
                            values[2].as_f64().unwrap_or(1.0),
                            values.get(3).and_then(|v| v.as_f64()).unwrap_or(1.0),
                        ])
                    } else {
                        None
                    }
                });
            let texture = pbr
                .and_then(|p| p.get("baseColorTexture"))
                .and_then(|t| t.get("index"))
                .and_then(|v| v.as_usize())
                .and_then(|texture_index| textures.get(texture_index))
                .and_then(|texture| texture.get("source"))
                .and_then(|v| v.as_usize())
                .and_then(|image_index| image_texture_name.get(&image_index).cloned());
            scene.materials.push(Material {
                name,
                diffuse,
                texture,
            });
        }
    }
    scene.texture_name = scene
        .materials
        .iter()
        .find_map(|m| m.texture.clone())
        .or_else(|| scene.textures.first().map(|t| t.name.clone()));

    // Meshes with node transforms.
    let meshes = root.get("meshes").and_then(|m| m.as_arr()).unwrap_or(&[]);
    let nodes = root.get("nodes").and_then(|n| n.as_arr()).unwrap_or(&[]);
    let mut placements: Vec<(usize, [f64; 16])> = Vec::new(); // (mesh, matrix)
    if nodes.is_empty() {
        for i in 0..meshes.len() {
            placements.push((i, identity()));
        }
    } else {
        let scene_roots: Vec<usize> = root
            .get("scenes")
            .and_then(|s| s.as_arr())
            .and_then(|s| {
                let index = root.get("scene").and_then(|v| v.as_usize()).unwrap_or(0);
                s.get(index)
            })
            .and_then(|s| s.get("nodes"))
            .and_then(|n| n.as_arr())
            .map(|list| list.iter().filter_map(|v| v.as_usize()).collect())
            .unwrap_or_else(|| (0..nodes.len()).collect());
        let mut visited = vec![false; nodes.len()];
        for root_node in scene_roots {
            walk_node(
                nodes,
                root_node,
                identity(),
                &mut visited,
                &mut placements,
                0,
            );
        }
        // Meshes not referenced by any node still convert.
        for i in 0..meshes.len() {
            if !placements.iter().any(|(mesh, _)| *mesh == i) {
                placements.push((i, identity()));
            }
        }
    }

    let mut fields: Vec<String> = Vec::new();
    for (mesh_index, matrix) in placements {
        let Some(mesh) = meshes.get(mesh_index) else {
            continue;
        };
        let Some(primitives) = mesh.get("primitives").and_then(|p| p.as_arr()) else {
            continue;
        };
        for primitive in primitives {
            read_primitive(
                &root,
                bin,
                primitive,
                &matrix,
                label,
                &mut scene,
                &mut fields,
            )?;
        }
    }
    scene.fields = fields;
    scene.validate(label)?;
    Ok(scene)
}

fn walk_node(
    nodes: &[Json],
    index: usize,
    parent: [f64; 16],
    visited: &mut [bool],
    placements: &mut Vec<(usize, [f64; 16])>,
    depth: usize,
) {
    if depth > 256 || index >= nodes.len() || visited[index] {
        return;
    }
    visited[index] = true;
    let node = &nodes[index];
    let local = node_matrix(node);
    let world = multiply(&parent, &local);
    if let Some(mesh) = node.get("mesh").and_then(|m| m.as_usize()) {
        placements.push((mesh, world));
    }
    if let Some(children) = node.get("children").and_then(|c| c.as_arr()) {
        for child in children {
            if let Some(child) = child.as_usize() {
                walk_node(nodes, child, world, visited, placements, depth + 1);
            }
        }
    }
}

fn identity() -> [f64; 16] {
    let mut m = [0.0; 16];
    m[0] = 1.0;
    m[5] = 1.0;
    m[10] = 1.0;
    m[15] = 1.0;
    m
}

/// Column-major 4x4 multiply (glTF convention).
fn multiply(a: &[f64; 16], b: &[f64; 16]) -> [f64; 16] {
    let mut out = [0.0; 16];
    for col in 0..4 {
        for row in 0..4 {
            let mut sum = 0.0;
            for k in 0..4 {
                sum += a[k * 4 + row] * b[col * 4 + k];
            }
            out[col * 4 + row] = sum;
        }
    }
    out
}

fn node_matrix(node: &Json) -> [f64; 16] {
    if let Some(matrix) = node.get("matrix").and_then(|m| m.as_arr()) {
        if matrix.len() == 16 {
            let mut out = [0.0; 16];
            for (i, value) in matrix.iter().enumerate() {
                out[i] = value.as_f64().unwrap_or(0.0);
            }
            return out;
        }
    }
    let translation = vec3(node.get("translation"), [0.0, 0.0, 0.0]);
    let scale = vec3(node.get("scale"), [1.0, 1.0, 1.0]);
    let rotation = node
        .get("rotation")
        .and_then(|r| r.as_arr())
        .map(|values| {
            [
                values.first().and_then(|v| v.as_f64()).unwrap_or(0.0),
                values.get(1).and_then(|v| v.as_f64()).unwrap_or(0.0),
                values.get(2).and_then(|v| v.as_f64()).unwrap_or(0.0),
                values.get(3).and_then(|v| v.as_f64()).unwrap_or(1.0),
            ]
        })
        .unwrap_or([0.0, 0.0, 0.0, 1.0]);
    let (x, y, z, w) = (rotation[0], rotation[1], rotation[2], rotation[3]);
    let mut m = identity();
    m[0] = (1.0 - 2.0 * (y * y + z * z)) * scale[0];
    m[1] = 2.0 * (x * y + z * w) * scale[0];
    m[2] = 2.0 * (x * z - y * w) * scale[0];
    m[4] = 2.0 * (x * y - z * w) * scale[1];
    m[5] = (1.0 - 2.0 * (x * x + z * z)) * scale[1];
    m[6] = 2.0 * (y * z + x * w) * scale[1];
    m[8] = 2.0 * (x * z + y * w) * scale[2];
    m[9] = 2.0 * (y * z - x * w) * scale[2];
    m[10] = (1.0 - 2.0 * (x * x + y * y)) * scale[2];
    m[12] = translation[0];
    m[13] = translation[1];
    m[14] = translation[2];
    m
}

fn vec3(value: Option<&Json>, fallback: [f64; 3]) -> [f64; 3] {
    value
        .and_then(|v| v.as_arr())
        .map(|values| {
            [
                values
                    .first()
                    .and_then(|v| v.as_f64())
                    .unwrap_or(fallback[0]),
                values
                    .get(1)
                    .and_then(|v| v.as_f64())
                    .unwrap_or(fallback[1]),
                values
                    .get(2)
                    .and_then(|v| v.as_f64())
                    .unwrap_or(fallback[2]),
            ]
        })
        .unwrap_or(fallback)
}

fn transform_point(m: &[f64; 16], p: [f64; 3]) -> [f64; 3] {
    [
        m[0] * p[0] + m[4] * p[1] + m[8] * p[2] + m[12],
        m[1] * p[0] + m[5] * p[1] + m[9] * p[2] + m[13],
        m[2] * p[0] + m[6] * p[1] + m[10] * p[2] + m[14],
    ]
}

fn transform_normal(m: &[f64; 16], n: [f64; 3]) -> [f64; 3] {
    // Rotation/scale part only; normalized by writers that need it.
    normalize([
        m[0] * n[0] + m[4] * n[1] + m[8] * n[2],
        m[1] * n[0] + m[5] * n[1] + m[9] * n[2],
        m[2] * n[0] + m[6] * n[1] + m[10] * n[2],
    ])
}

fn buffer_view_bytes<'a>(
    root: &Json,
    bin: &'a [u8],
    view_index: usize,
    label: &str,
) -> Result<&'a [u8]> {
    let view = root
        .get("bufferViews")
        .and_then(|v| v.as_arr())
        .and_then(|views| views.get(view_index))
        .ok_or_else(|| {
            PlyError::invalid_input(format!(
                "{label} GLB references missing bufferView {view_index}. The file \
                 is corrupt."
            ))
        })?;
    let buffer = view.get("buffer").and_then(|v| v.as_usize()).unwrap_or(0);
    if buffer != 0 {
        return Err(PlyError::unsupported_input(format!(
            "{label} GLB uses buffer {buffer}; ScanForge reads the embedded BIN \
             buffer only. Re-export as a single self-contained GLB."
        )));
    }
    let offset = view
        .get("byteOffset")
        .and_then(|v| v.as_usize())
        .unwrap_or(0);
    let length = view
        .get("byteLength")
        .and_then(|v| v.as_usize())
        .ok_or_else(|| {
            PlyError::invalid_input(format!(
                "{label} GLB bufferView {view_index} has no byteLength. The file \
                 is corrupt."
            ))
        })?;
    let end = offset.checked_add(length).ok_or_else(|| {
        PlyError::invalid_input(format!("{label} GLB bufferView {view_index} overflows."))
    })?;
    if end > bin.len() {
        return Err(PlyError::truncated_input(format!(
            "{label} GLB bufferView {view_index} needs bytes {offset}..{end} but \
             the BIN chunk is {} bytes. The file is truncated.",
            bin.len()
        )));
    }
    Ok(&bin[offset..end])
}

/// Decode one accessor into per-record component vectors.
fn read_accessor(
    root: &Json,
    bin: &[u8],
    accessor_index: usize,
    label: &str,
) -> Result<Vec<Vec<f64>>> {
    let accessor = root
        .get("accessors")
        .and_then(|a| a.as_arr())
        .and_then(|list| list.get(accessor_index))
        .ok_or_else(|| {
            PlyError::invalid_input(format!(
                "{label} GLB references missing accessor {accessor_index}. The \
                 file is corrupt."
            ))
        })?;
    if accessor.get("sparse").is_some() {
        return Err(PlyError::unsupported_input(format!(
            "{label} GLB accessor {accessor_index} is sparse; ScanForge does not \
             read sparse accessors. Re-export without sparse accessors from the \
             source application."
        )));
    }
    let component_type = accessor
        .get("componentType")
        .and_then(|v| v.as_usize())
        .unwrap_or(0);
    let component_size = match component_type {
        5120 | 5121 => 1,
        5122 | 5123 => 2,
        5125 | 5126 => 4,
        _ => {
            return Err(PlyError::unsupported_input(format!(
                "{label} GLB accessor {accessor_index} has componentType \
                 {component_type}; ScanForge reads the standard glTF component \
                 types."
            )))
        }
    };
    let components = match accessor.get("type").and_then(|v| v.as_str()) {
        Some("SCALAR") => 1,
        Some("VEC2") => 2,
        Some("VEC3") => 3,
        Some("VEC4") => 4,
        other => {
            return Err(PlyError::unsupported_input(format!(
                "{label} GLB accessor {accessor_index} has type {other:?}; \
                 ScanForge reads SCALAR/VEC2/VEC3/VEC4 attributes."
            )))
        }
    };
    let count = accessor
        .get("count")
        .and_then(|v| v.as_usize())
        .unwrap_or(0);
    if count > MAX_SCENE_VERTICES.max(MAX_SCENE_FACES) {
        return Err(PlyError::unsupported_input(format!(
            "{label} GLB accessor {accessor_index} declares {count} records, \
             beyond ScanForge's in-memory hub limit."
        )));
    }
    let normalized = accessor
        .get("normalized")
        .and_then(|v| v.as_bool())
        .unwrap_or(false);
    let Some(view_index) = accessor.get("bufferView").and_then(|v| v.as_usize()) else {
        // Zero-filled accessor (allowed by spec).
        return Ok(vec![vec![0.0; components]; count]);
    };
    let view = root
        .get("bufferViews")
        .and_then(|v| v.as_arr())
        .and_then(|views| views.get(view_index))
        .ok_or_else(|| {
            PlyError::invalid_input(format!(
                "{label} GLB references missing bufferView {view_index}."
            ))
        })?;
    let stride = view
        .get("byteStride")
        .and_then(|v| v.as_usize())
        .unwrap_or(component_size * components);
    if stride < component_size * components {
        return Err(PlyError::invalid_input(format!(
            "{label} GLB bufferView {view_index} byteStride {stride} is smaller \
             than one record. The file is corrupt."
        )));
    }
    let data = buffer_view_bytes(root, bin, view_index, label)?;
    let accessor_offset = accessor
        .get("byteOffset")
        .and_then(|v| v.as_usize())
        .unwrap_or(0);
    let needed = if count == 0 {
        0
    } else {
        accessor_offset + (count - 1) * stride + component_size * components
    };
    if needed > data.len() {
        return Err(PlyError::truncated_input(format!(
            "{label} GLB accessor {accessor_index} needs {needed} bytes but its \
             bufferView holds {}. The file is truncated or corrupt.",
            data.len()
        )));
    }
    let mut out = Vec::with_capacity(count);
    for i in 0..count {
        let base = accessor_offset + i * stride;
        let mut record = Vec::with_capacity(components);
        for c in 0..components {
            let at = base + c * component_size;
            let value = match component_type {
                5120 => {
                    let raw = data[at] as i8 as f64;
                    if normalized {
                        (raw / 127.0).max(-1.0)
                    } else {
                        raw
                    }
                }
                5121 => {
                    let raw = data[at] as f64;
                    if normalized {
                        raw / 255.0
                    } else {
                        raw
                    }
                }
                5122 => {
                    let raw = i16::from_le_bytes([data[at], data[at + 1]]) as f64;
                    if normalized {
                        (raw / 32767.0).max(-1.0)
                    } else {
                        raw
                    }
                }
                5123 => {
                    let raw = u16::from_le_bytes([data[at], data[at + 1]]) as f64;
                    if normalized {
                        raw / 65535.0
                    } else {
                        raw
                    }
                }
                5125 => u32_at(data, at) as f64,
                5126 => {
                    f32::from_le_bytes([data[at], data[at + 1], data[at + 2], data[at + 3]]) as f64
                }
                _ => unreachable!("component type checked"),
            };
            record.push(value);
        }
        out.push(record);
    }
    Ok(out)
}

fn read_primitive(
    root: &Json,
    bin: &[u8],
    primitive: &Json,
    matrix: &[f64; 16],
    label: &str,
    scene: &mut Scene,
    fields: &mut Vec<String>,
) -> Result<()> {
    let attributes = primitive.get("attributes");
    let attribute = |name: &str| -> Option<usize> {
        attributes
            .and_then(|a| a.get(name))
            .and_then(|v| v.as_usize())
    };
    let Some(position_index) = attribute("POSITION") else {
        scene
            .notes
            .push("a GLB primitive without POSITION was skipped".into());
        return Ok(());
    };
    for name in [
        "POSITION",
        "NORMAL",
        "TEXCOORD_0",
        "COLOR_0",
        "_CLASSIFICATION",
        "_INTENSITY",
        "_GPS_TIME",
    ] {
        if attribute(name).is_some() && !fields.iter().any(|f| f == name) {
            fields.push(name.to_string());
        }
    }
    let positions = read_accessor(root, bin, position_index, label)?;
    if scene.vertices.len() + positions.len() > MAX_SCENE_VERTICES {
        return Err(PlyError::unsupported_input(format!(
            "{label} GLB exceeds ScanForge's in-memory hub vertex limit."
        )));
    }
    let normals = match attribute("NORMAL") {
        Some(index) => Some(read_accessor(root, bin, index, label)?),
        None => None,
    };
    let uvs = match attribute("TEXCOORD_0") {
        Some(index) => Some(read_accessor(root, bin, index, label)?),
        None => None,
    };
    let colors = match attribute("COLOR_0") {
        Some(index) => Some(read_accessor(root, bin, index, label)?),
        None => None,
    };
    let classification = match attribute("_CLASSIFICATION") {
        Some(index) => Some(read_accessor(root, bin, index, label)?),
        None => None,
    };
    let intensity = match attribute("_INTENSITY") {
        Some(index) => Some(read_accessor(root, bin, index, label)?),
        None => None,
    };
    let gps = match attribute("_GPS_TIME") {
        Some(index) => Some(read_accessor(root, bin, index, label)?),
        None => None,
    };
    let base = scene.vertices.len() as u32;
    for (i, position) in positions.iter().enumerate() {
        let pos = transform_point(
            matrix,
            [
                position.first().copied().unwrap_or(0.0),
                position.get(1).copied().unwrap_or(0.0),
                position.get(2).copied().unwrap_or(0.0),
            ],
        );
        let color = colors.as_ref().and_then(|list| list.get(i)).map(|c| {
            let channel = |value: f64| (value.clamp(0.0, 1.0) * 255.0).round() as u8;
            [
                channel(c.first().copied().unwrap_or(1.0)),
                channel(c.get(1).copied().unwrap_or(1.0)),
                channel(c.get(2).copied().unwrap_or(1.0)),
                channel(c.get(3).copied().unwrap_or(1.0)),
            ]
        });
        scene.vertices.push(SceneVertex {
            pos,
            color,
            normal: normals.as_ref().and_then(|list| list.get(i)).map(|n| {
                transform_normal(
                    matrix,
                    [
                        n.first().copied().unwrap_or(0.0),
                        n.get(1).copied().unwrap_or(0.0),
                        n.get(2).copied().unwrap_or(0.0),
                    ],
                )
            }),
            uv: uvs.as_ref().and_then(|list| list.get(i)).map(|uv| {
                [
                    uv.first().copied().unwrap_or(0.0),
                    uv.get(1).copied().unwrap_or(0.0),
                ]
            }),
            classification: classification
                .as_ref()
                .and_then(|list| list.get(i))
                .and_then(|v| v.first())
                .map(|v| v.round() as i64),
            intensity: intensity
                .as_ref()
                .and_then(|list| list.get(i))
                .and_then(|v| v.first().copied()),
            gps_time: gps
                .as_ref()
                .and_then(|list| list.get(i))
                .and_then(|v| v.first().copied()),
            ..SceneVertex::default()
        });
    }

    let mode = primitive
        .get("mode")
        .and_then(|v| v.as_usize())
        .unwrap_or(4);
    if mode == 0 {
        return Ok(()); // points
    }
    let indices: Vec<u32> = match primitive.get("indices").and_then(|v| v.as_usize()) {
        Some(index) => read_accessor(root, bin, index, label)?
            .iter()
            .map(|record| record.first().copied().unwrap_or(0.0) as u32)
            .collect(),
        None => (0..positions.len() as u32).collect(),
    };
    for &index in &indices {
        if index as usize >= positions.len() {
            return Err(PlyError::invalid_input(format!(
                "{label} GLB primitive index {index} exceeds its {} positions. \
                 The file is corrupt.",
                positions.len()
            )));
        }
    }
    let material = primitive
        .get("material")
        .and_then(|v| v.as_usize())
        .and_then(|index| scene.materials.get(index))
        .map(|m| m.name.clone());
    let mut triangles: Vec<[u32; 3]> = Vec::new();
    match mode {
        4 => {
            for tri in indices.chunks(3) {
                if tri.len() == 3 {
                    triangles.push([tri[0], tri[1], tri[2]]);
                }
            }
        }
        5 => {
            // Triangle strip with alternating winding.
            for i in 0..indices.len().saturating_sub(2) {
                if i % 2 == 0 {
                    triangles.push([indices[i], indices[i + 1], indices[i + 2]]);
                } else {
                    triangles.push([indices[i + 1], indices[i], indices[i + 2]]);
                }
            }
        }
        6 => {
            for i in 1..indices.len().saturating_sub(1) {
                triangles.push([indices[0], indices[i], indices[i + 1]]);
            }
        }
        1..=3 => {
            scene.notes.push(format!(
                "GLB line primitive (mode {mode}) is not carried by ScanForge"
            ));
            return Ok(());
        }
        other => {
            return Err(PlyError::unsupported_input(format!(
                "{label} GLB primitive mode {other} is not a standard glTF mode."
            )))
        }
    }
    if scene.faces.len() + triangles.len() > MAX_SCENE_FACES {
        return Err(PlyError::unsupported_input(format!(
            "{label} GLB exceeds ScanForge's in-memory hub face limit."
        )));
    }
    for tri in triangles {
        scene.faces.push(SceneFace {
            indices: vec![base + tri[0], base + tri[1], base + tri[2]],
            material: material.clone(),
            ..SceneFace::default()
        });
    }
    Ok(())
}

fn u32_at(bytes: &[u8], at: usize) -> u32 {
    u32::from_le_bytes([bytes[at], bytes[at + 1], bytes[at + 2], bytes[at + 3]])
}
