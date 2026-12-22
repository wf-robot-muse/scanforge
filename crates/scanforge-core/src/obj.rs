//! Wavefront OBJ + MTL read/write (hand-written, zero dependencies).
//!
//! Reader: `v` (including the MeshLab/ZBrush vertex-color extension
//! `v x y z r g b [a]`), `vt`, `vn`, `f` in all `v`, `v/vt`, `v//vn`,
//! `v/vt/vn` forms with negative relative indices and polygon
//! faces (kept as polygons; triangle-only writers fan-triangulate),
//! `p` point elements, `mtllib`/`usemtl`, `o`/`g` groups (used as
//! face material when no `usemtl` is active), and `#` comments
//! (units/CRS declarations recognized). MTL: `newmtl`, `Kd`, `d`,
//! `Tr`, `map_Kd`.
//!
//! OBJ indexes position/UV/normal independently per face corner;
//! the scene model has one UV/normal per vertex, so mesh corners
//! are deduplicated by `(v, vt, vn)` triple — the standard
//! seam-preserving expansion. Vertex colors ride along.
//!
//! Writer: positions with vertex colors (kept in the `v` lines),
//! `vt`/`vn` when present, faces grouped by material with
//! `usemtl`, a `.mtl` with `Kd`/`d`/`map_Kd`, and `p` elements
//! for point clouds. Faces with no material of their own get
//! synthesized MTL materials from their face/vertex colors
//! (uniform-color faces exact; at most 256 synthesized materials,
//! colors quantized when distinct face colors exceed the cap and
//! the quantization reported), because many OBJ importers ignore
//! vertex colors but honor MTL. Existing materials and textures
//! are preserved untouched. OBJ has no
//! classification/intensity/GPS/scalar fields and no face color —
//! the hub writes those to an attributes sidecar CSV and names the
//! limit in the report.

use std::collections::{HashMap, HashSet};
use std::path::Path;

use crate::error::{input_io_error, PlyError, Result};
use crate::model::{
    basename, cap_comments, clean_comment, crs_from_comments, fmt_f64, Material, Scene, SceneFace,
    SceneVertex, Texture, MAX_SCENE_FACES, MAX_SCENE_VERTICES,
};

const MAX_LINE_BYTES: usize = 1 << 20;
const MAX_MATERIALS: usize = 100_000;
const MAX_FACE_CORNERS: usize = 1_000_000;
/// Cap on a sidecar file (MTL/texture) read beside an OBJ input.
pub const MAX_SIDECAR_BYTES: u64 = 1 << 30;

/// Read OBJ bytes into a scene. `mtl_bytes` is the MTL library
/// content when the caller could supply it (file inputs); without
/// it, `usemtl` names still become materials and the missing MTL is
/// noted (the web/bytes path cannot fetch sidecars).
pub fn read_obj(bytes: &[u8], label: &str, mtl_bytes: Option<&[u8]>) -> Result<Scene> {
    let text = String::from_utf8_lossy(bytes);
    let mut positions: Vec<[f64; 3]> = Vec::new();
    let mut colors: Vec<Option<[u8; 4]>> = Vec::new();
    let mut uvs: Vec<[f64; 2]> = Vec::new();
    let mut normals: Vec<[f64; 3]> = Vec::new();
    // Raw faces before corner expansion: (corners, material).
    type RawCorner = (u32, Option<u32>, Option<u32>);
    let mut raw_faces: Vec<(Vec<RawCorner>, Option<String>)> = Vec::new();
    let mut comments: Vec<String> = Vec::new();
    let mut mtllib: Option<String> = None;
    let mut current_material: Option<String> = None;
    let mut current_group: Option<String> = None;
    let mut saw_points = false;
    let mut notes: Vec<String> = Vec::new();
    let mut fields: Vec<String> = Vec::new();
    let note_field = |name: &str, fields: &mut Vec<String>| {
        if !fields.iter().any(|f| f == name) {
            fields.push(name.to_string());
        }
    };

    for (line_no, raw_line) in text.lines().enumerate() {
        if raw_line.len() > MAX_LINE_BYTES {
            return Err(PlyError::invalid_input(format!(
                "{label} line {} is {} bytes, beyond the {}-byte line limit. The \
                 file is corrupt or is not really an OBJ file.",
                line_no + 1,
                raw_line.len(),
                MAX_LINE_BYTES
            )));
        }
        let line = raw_line.trim();
        if line.is_empty() {
            continue;
        }
        if let Some(comment) = line.strip_prefix('#') {
            if comments.len() < crate::model::MAX_COMMENTS {
                comments.push(clean_comment(comment));
            }
            continue;
        }
        let mut parts = line.splitn(2, char::is_whitespace);
        let keyword = parts.next().unwrap_or("");
        let rest = parts.next().unwrap_or("").trim();
        match keyword {
            "v" => {
                note_field("v", &mut fields);
                if positions.len() >= MAX_SCENE_VERTICES {
                    return Err(too_many(label, "vertices"));
                }
                let values = parse_floats(rest, label, line_no, "v")?;
                if values.len() < 3 {
                    return Err(bad_line(label, line_no, "v needs x y z"));
                }
                let pos = [values[0], values[1], values[2]];
                if !pos.iter().all(|c| c.is_finite()) {
                    return Err(bad_line(label, line_no, "v has a non-finite coordinate"));
                }
                positions.push(pos);
                // MeshLab/ZBrush vertex colors: v x y z r g b [a].
                // A lone 4th value is the homogeneous w and is ignored.
                let color = if values.len() >= 6 {
                    let channel = |value: f64| -> u8 {
                        if value > 1.0 {
                            value.clamp(0.0, 255.0).round() as u8
                        } else {
                            (value.clamp(0.0, 1.0) * 255.0).round() as u8
                        }
                    };
                    Some([
                        channel(values[3]),
                        channel(values[4]),
                        channel(values[5]),
                        if values.len() >= 7 {
                            channel(values[6])
                        } else {
                            255
                        },
                    ])
                } else {
                    None
                };
                colors.push(color);
            }
            "vt" => {
                note_field("vt", &mut fields);
                let values = parse_floats(rest, label, line_no, "vt")?;
                if values.len() < 2 {
                    return Err(bad_line(label, line_no, "vt needs u v"));
                }
                uvs.push([values[0], values[1]]);
            }
            "vn" => {
                note_field("vn", &mut fields);
                let values = parse_floats(rest, label, line_no, "vn")?;
                if values.len() < 3 {
                    return Err(bad_line(label, line_no, "vn needs x y z"));
                }
                normals.push([values[0], values[1], values[2]]);
            }
            "f" => {
                note_field("f", &mut fields);
                if raw_faces.len() >= MAX_SCENE_FACES {
                    return Err(too_many(label, "faces"));
                }
                let tokens: Vec<&str> = rest.split_whitespace().collect();
                if tokens.len() < 3 {
                    return Err(bad_line(label, line_no, "f needs at least 3 corners"));
                }
                if tokens.len() > MAX_FACE_CORNERS {
                    return Err(bad_line(label, line_no, "f has implausibly many corners"));
                }
                let mut corners = Vec::with_capacity(tokens.len());
                for token in tokens {
                    corners.push(parse_corner(
                        token,
                        positions.len(),
                        uvs.len(),
                        normals.len(),
                        label,
                        line_no,
                    )?);
                }
                let material = current_material.clone().or_else(|| current_group.clone());
                raw_faces.push((corners, material));
            }
            "p" => {
                note_field("p", &mut fields);
                saw_points = true;
                // Validate references; the vertices themselves are
                // the point cloud.
                for token in rest.split_whitespace() {
                    parse_corner(
                        token,
                        positions.len(),
                        uvs.len(),
                        normals.len(),
                        label,
                        line_no,
                    )?;
                }
            }
            "mtllib" => {
                if mtllib.is_none() {
                    mtllib = Some(basename(rest));
                }
            }
            "usemtl" => {
                let name = rest.trim();
                current_material = if name.is_empty() || name == "null" {
                    None
                } else {
                    Some(cap_name(name))
                };
            }
            "o" | "g" => {
                let name = rest.split_whitespace().next().unwrap_or("").trim();
                current_group = if name.is_empty() || name == "default" {
                    None
                } else {
                    Some(cap_name(name))
                };
            }
            "s" | "l" | "curv" | "surf" | "vp" | "cstype" | "deg" | "bmat" | "step" => {
                // Smoothing groups, lines, free-form geometry: not
                // carried. Named once in the notes.
                let note = format!("OBJ \"{keyword}\" records are not carried by ScanForge");
                if !notes.contains(&note) {
                    notes.push(note);
                }
            }
            _ => {
                let note = format!("OBJ \"{keyword}\" records are not recognized and were skipped");
                if keyword.len() <= 32 && !notes.contains(&note) && notes.len() < 32 {
                    notes.push(note);
                }
            }
        }
    }

    if positions.is_empty() {
        return Err(PlyError::invalid_input(format!(
            "{label} contains no \"v\" vertices. There is no geometry to convert — \
             check that this is really an OBJ export and not an MTL or empty file."
        )));
    }
    let _ = saw_points;

    let mut scene = Scene {
        source_format: "OBJ".to_string(),
        comments: cap_comments(&comments),
        mtl_name: mtllib.clone(),
        fields,
        notes,
        ..Scene::default()
    };
    scene.declared_units = crate::units::declared_units_from_comments(&scene.comments);
    scene.crs = crs_from_comments(&scene.comments);

    // Materials from the MTL library, when supplied.
    if let Some(mtl) = mtl_bytes {
        scene.materials = parse_mtl(mtl, label)?;
    } else if let Some(name) = &mtllib {
        scene.notes.push(format!(
            "material library {name} was referenced but not available (only the OBJ \
             file was provided); material colors/textures from it could not be read"
        ));
    }

    if raw_faces.is_empty() {
        // Point cloud: vertices as-is (UV/normal lists, if any, are
        // per-vertex in order when counts match).
        for (i, pos) in positions.iter().enumerate() {
            scene.vertices.push(SceneVertex {
                pos: *pos,
                color: colors[i],
                normal: normals.get(i).copied(),
                uv: uvs.get(i).copied(),
                ..SceneVertex::default()
            });
        }
    } else {
        // Corner expansion with (v, vt, vn) deduplication.
        let mut index_of: HashMap<(u32, Option<u32>, Option<u32>), u32> = HashMap::new();
        for (corners, material) in raw_faces {
            let mut indices = Vec::with_capacity(corners.len());
            for (v, vt, vn) in corners {
                let key = (v, vt, vn);
                let index = match index_of.get(&key) {
                    Some(&index) => index,
                    None => {
                        if scene.vertices.len() >= MAX_SCENE_VERTICES {
                            return Err(too_many(label, "vertices after corner expansion"));
                        }
                        let index = scene.vertices.len() as u32;
                        scene.vertices.push(SceneVertex {
                            pos: positions[v as usize],
                            color: colors[v as usize],
                            normal: vn.map(|n| normals[n as usize]),
                            uv: vt.map(|t| uvs[t as usize]),
                            ..SceneVertex::default()
                        });
                        index_of.insert(key, index);
                        index
                    }
                };
                indices.push(index);
            }
            if let Some(name) = &material {
                ensure_material(&mut scene.materials, name);
            }
            scene.faces.push(SceneFace {
                indices,
                material,
                ..SceneFace::default()
            });
        }
    }

    // Declared texture: first material texture, for sidecar handling.
    scene.texture_name = scene
        .materials
        .iter()
        .find_map(|m| m.texture.clone())
        .map(|t| basename(&t));
    scene.validate(label)?;
    Ok(scene)
}

/// Read an OBJ file plus its MTL library and texture images from
/// beside it (basenames only — references never escape the input
/// folder). Missing sidecars are notes, not failures.
pub fn read_obj_file(path: &Path) -> Result<Scene> {
    read_obj_file_inner(path, true)
}

/// Like [`read_obj_file`] but without loading texture image bytes
/// (inspect path).
pub fn read_obj_file_light(path: &Path) -> Result<Scene> {
    read_obj_file_inner(path, false)
}

fn read_obj_file_inner(path: &Path, load_textures: bool) -> Result<Scene> {
    let label = path.display().to_string();
    let bytes = read_capped_file(path, &label)?;
    // Find mtllib first so the MTL can be supplied to the parser.
    let mtllib = scan_mtllib(&bytes);
    let parent = path.parent().map(|p| p.to_path_buf()).unwrap_or_default();
    let mut mtl_bytes = None;
    if let Some(name) = &mtllib {
        let mtl_path = parent.join(name);
        if mtl_path.is_file() {
            mtl_bytes = Some(read_capped_file(
                &mtl_path,
                &mtl_path.display().to_string(),
            )?);
        }
    }
    let mut scene = read_obj(&bytes, &label, mtl_bytes.as_deref())?;
    if mtllib.is_some() && mtl_bytes.is_none() {
        // read_obj already noted the unavailable MTL.
    }
    if load_textures {
        for name in scene.texture_files() {
            let texture_path = parent.join(&name);
            if texture_path.is_file() {
                match read_capped_file(&texture_path, &texture_path.display().to_string()) {
                    Ok(data) => scene.textures.push(Texture {
                        name: name.clone(),
                        bytes: data,
                    }),
                    Err(e) => scene
                        .notes
                        .push(format!("texture image {name} could not be read ({e})")),
                }
            } else {
                scene.notes.push(format!(
                    "texture image {name} was referenced but not found beside the input"
                ));
            }
        }
    }
    Ok(scene)
}

fn scan_mtllib(bytes: &[u8]) -> Option<String> {
    let text = String::from_utf8_lossy(bytes);
    for line in text.lines().take(100_000) {
        let line = line.trim();
        if let Some(rest) = line.strip_prefix("mtllib") {
            if rest.starts_with(char::is_whitespace) {
                let name = basename(rest.trim());
                if !name.is_empty() {
                    return Some(name);
                }
            }
        }
    }
    None
}

/// Read a whole file with a size cap (sidecars and hub inputs are
/// in-memory by design; the cap stops hostile allocations).
pub fn read_capped_file(path: &Path, label: &str) -> Result<Vec<u8>> {
    let metadata =
        std::fs::metadata(path).map_err(|e| input_io_error(&format!("\"{label}\""), &e))?;
    if metadata.len() > MAX_SIDECAR_BYTES {
        return Err(PlyError::unsupported_input(format!(
            "\"{label}\" is {} bytes, beyond ScanForge's {}-byte in-memory hub \
             limit. Reduce it in the source application or convert DXF only \
             (streaming) where that path applies.",
            metadata.len(),
            MAX_SIDECAR_BYTES
        )));
    }
    std::fs::read(path).map_err(|e| input_io_error(&format!("\"{label}\""), &e))
}

/// Parse MTL bytes into materials (`newmtl`, `Kd`, `d`/`Tr`,
/// `map_Kd`). Unknown statements are ignored (MTL is full of
/// renderer-specific extensions).
pub fn parse_mtl(bytes: &[u8], label: &str) -> Result<Vec<Material>> {
    let text = String::from_utf8_lossy(bytes);
    let mut materials: Vec<Material> = Vec::new();
    for (line_no, raw_line) in text.lines().enumerate() {
        if raw_line.len() > MAX_LINE_BYTES {
            return Err(PlyError::invalid_input(format!(
                "{label} MTL line {} exceeds the line-length limit; the material \
                 library is corrupt.",
                line_no + 1
            )));
        }
        let line = raw_line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let mut parts = line.splitn(2, char::is_whitespace);
        let keyword = parts.next().unwrap_or("");
        let rest = parts.next().unwrap_or("").trim();
        match keyword {
            "newmtl" => {
                if materials.len() >= MAX_MATERIALS {
                    return Err(too_many(label, "materials"));
                }
                materials.push(Material {
                    name: cap_name(rest),
                    ..Material::default()
                });
            }
            "Kd" => {
                if let Some(material) = materials.last_mut() {
                    let values = parse_floats(rest, label, line_no, "Kd")?;
                    if values.len() >= 3 {
                        let alpha = material.diffuse.map(|d| d[3]).unwrap_or(1.0);
                        material.diffuse = Some([
                            values[0].clamp(0.0, 1.0),
                            values[1].clamp(0.0, 1.0),
                            values[2].clamp(0.0, 1.0),
                            alpha,
                        ]);
                    }
                }
            }
            "d" => {
                if let Some(material) = materials.last_mut() {
                    if let Ok(alpha) = rest.parse::<f64>() {
                        let mut diffuse = material.diffuse.unwrap_or([1.0, 1.0, 1.0, 1.0]);
                        diffuse[3] = alpha.clamp(0.0, 1.0);
                        material.diffuse = Some(diffuse);
                    }
                }
            }
            "Tr" => {
                if let Some(material) = materials.last_mut() {
                    if let Ok(transparency) = rest.parse::<f64>() {
                        let mut diffuse = material.diffuse.unwrap_or([1.0, 1.0, 1.0, 1.0]);
                        diffuse[3] = (1.0 - transparency).clamp(0.0, 1.0);
                        material.diffuse = Some(diffuse);
                    }
                }
            }
            "map_Kd" => {
                if let Some(material) = materials.last_mut() {
                    // Options precede the file name; the name is the
                    // last token (paths with spaces are not portable
                    // OBJ and are treated as their last component).
                    if let Some(name) = rest.split_whitespace().last() {
                        material.texture = Some(basename(name));
                    }
                }
            }
            _ => {}
        }
    }
    Ok(materials)
}

/// OBJ output bundle: the `.obj` text, the `.mtl` text when
/// materials/texture exist, and the texture names referenced.
#[derive(Debug, Clone)]
pub struct ObjOutput {
    /// OBJ file bytes.
    pub obj: Vec<u8>,
    /// MTL file bytes, when a material library is needed.
    pub mtl: Option<Vec<u8>>,
    /// MTL file name (`<base>.mtl`), when present.
    pub mtl_name: Option<String>,
    /// Texture file names the MTL references (sidecars to write).
    pub texture_names: Vec<String>,
    /// Honest-limit/outcome notes for the hub report (synthesized
    /// material count and any color quantization).
    pub notes: Vec<String>,
}

/// Cap on synthesized vertex-color materials in one MTL.
pub const MAX_SYNTHESIZED_MATERIALS: usize = 256;

/// Serialize a scene as OBJ (+MTL). `base_name` names the MTL file.
/// The scene's declared units/CRS/comments are emitted as header
/// comments so a round trip preserves them.
pub fn write_obj(scene: &Scene, base_name: &str) -> ObjOutput {
    let (materials, face_materials, notes) = materials_with_synthesized(scene);
    let mtl_name = if materials.is_empty() {
        None
    } else {
        Some(format!("{}.mtl", basename(base_name)))
    };
    let has_color = scene.has_vertex_color();
    let has_uv = scene.vertices.iter().any(|v| v.uv.is_some());
    let has_normal = scene.has_normals();

    let mut out = String::new();
    out += &format!("# ScanForge {} OBJ export\n", crate::VERSION);
    if let Some(unit) = scene.declared_units {
        out += &format!("# units: {}\n", unit.name());
    }
    if let Some(crs) = &scene.crs {
        out += &format!("# crs: {}\n", clean_comment(crs));
    }
    for comment in scene.comments.iter().take(100) {
        out += &format!("# {}\n", clean_comment(comment));
    }
    if let Some(name) = &mtl_name {
        out += &format!("mtllib {name}\n");
    }
    for v in &scene.vertices {
        out += &format!(
            "v {} {} {}",
            fmt_f64(v.pos[0]),
            fmt_f64(v.pos[1]),
            fmt_f64(v.pos[2])
        );
        if has_color {
            let c = v.color.unwrap_or([255, 255, 255, 255]);
            out += &format!(
                " {} {} {}",
                fmt_channel(c[0]),
                fmt_channel(c[1]),
                fmt_channel(c[2])
            );
            if c[3] < 255 {
                out += &format!(" {}", fmt_channel(c[3]));
            }
        }
        out += "\n";
    }
    if has_uv {
        for v in &scene.vertices {
            let uv = v.uv.unwrap_or([0.0, 0.0]);
            out += &format!("vt {} {}\n", fmt_f64(uv[0]), fmt_f64(uv[1]));
        }
    }
    if has_normal {
        for v in &scene.vertices {
            let n = v.normal.unwrap_or([0.0, 0.0, 0.0]);
            out += &format!("vn {} {} {}\n", fmt_f64(n[0]), fmt_f64(n[1]), fmt_f64(n[2]));
        }
    }
    if scene.faces.is_empty() {
        // Point cloud: p elements in chunks.
        for chunk in (0..scene.vertices.len()).collect::<Vec<_>>().chunks(1000) {
            out += "p";
            for i in chunk {
                out += &format!(" {}", i + 1);
            }
            out += "\n";
        }
    } else {
        // Faces grouped by material, first-appearance order.
        let mut groups: Vec<(Option<String>, Vec<&SceneFace>)> = Vec::new();
        for (face, key) in scene.faces.iter().zip(face_materials.iter()) {
            let key = key.clone();
            match groups.iter_mut().find(|(name, _)| *name == key) {
                Some((_, faces)) => faces.push(face),
                None => groups.push((key, vec![face])),
            }
        }
        for (material, faces) in groups {
            if let Some(name) = &material {
                out += &format!("usemtl {}\n", obj_name(name));
            }
            for face in faces {
                out += "f";
                for &index in &face.indices {
                    let i = index + 1;
                    match (has_uv, has_normal) {
                        (true, true) => out += &format!(" {i}/{i}/{i}"),
                        (true, false) => out += &format!(" {i}/{i}"),
                        (false, true) => out += &format!(" {i}//{i}"),
                        (false, false) => out += &format!(" {i}"),
                    }
                }
                out += "\n";
            }
        }
    }

    let mtl = if materials.is_empty() {
        None
    } else {
        let mut text = format!("# ScanForge {} material library\n", crate::VERSION);
        for material in &materials {
            text += &format!("\nnewmtl {}\n", obj_name(&material.name));
            let diffuse = material.diffuse.unwrap_or([1.0, 1.0, 1.0, 1.0]);
            text += &format!(
                "Kd {} {} {}\n",
                fmt_f64(diffuse[0]),
                fmt_f64(diffuse[1]),
                fmt_f64(diffuse[2])
            );
            if diffuse[3] < 1.0 {
                text += &format!("d {}\n", fmt_f64(diffuse[3]));
            }
            text += "illum 2\n";
            if let Some(texture) = &material.texture {
                text += &format!("map_Kd {}\n", basename(texture));
            }
        }
        Some(text.into_bytes())
    };
    let texture_names = materials
        .iter()
        .filter_map(|m| m.texture.as_ref().map(|t| basename(t)))
        .collect();
    ObjOutput {
        obj: out.into_bytes(),
        mtl,
        mtl_name,
        texture_names,
        notes,
    }
}

/// Materials to write plus the material name assigned to each face
/// (parallel to `scene.faces`) plus report notes. Starts from
/// [`effective_materials`] (existing MTL/texture preserved); faces
/// left without a material — no `usemtl` of their own and no
/// texture fallback — get synthesized materials from their face
/// color, or the average of their vertex colors (exact for
/// uniform-color faces). At most [`MAX_SYNTHESIZED_MATERIALS`]
/// materials are synthesized: when distinct face colors exceed
/// the cap, colors are quantized to the finest per-channel bit
/// depth whose distinct count fits, and the note says so.
fn materials_with_synthesized(scene: &Scene) -> (Vec<Material>, Vec<Option<String>>, Vec<String>) {
    let mut materials = effective_materials(scene);
    let mut assignments: Vec<Option<String>> = scene
        .faces
        .iter()
        .map(|face| face_material_name(face, &materials))
        .collect();
    let mut notes = Vec::new();

    // Face colors needing a synthesized material.
    let mut face_colors: Vec<Option<[u8; 4]>> = vec![None; scene.faces.len()];
    for (i, face) in scene.faces.iter().enumerate() {
        if assignments[i].is_some() {
            continue;
        }
        face_colors[i] = face.color.or_else(|| {
            let mut sum = [0u64; 4];
            let mut colored = 0u64;
            for &index in &face.indices {
                if let Some(color) = scene.vertices.get(index as usize).and_then(|v| v.color) {
                    for channel in 0..4 {
                        sum[channel] += color[channel] as u64;
                    }
                    colored += 1;
                }
            }
            let average = |total: u64| {
                total
                    .checked_add(colored / 2)
                    .and_then(|rounded| rounded.checked_div(colored))
                    .unwrap_or(0) as u8
            };
            (colored > 0).then(|| {
                [
                    average(sum[0]),
                    average(sum[1]),
                    average(sum[2]),
                    average(sum[3]),
                ]
            })
        });
    }
    let distinct: HashSet<[u8; 4]> = face_colors.iter().flatten().copied().collect();
    if distinct.is_empty() {
        return (materials, assignments, notes);
    }

    // Exact colors when they fit the cap; otherwise quantize each
    // channel to `bits` bits (finest depth that fits; 2 bits is
    // 64 combinations, always within the cap).
    let quantize = |color: [u8; 4], bits: u32| -> [u8; 4] {
        let levels = (1u32 << bits) - 1;
        let mut out = [0u8; 4];
        for channel in 0..4 {
            let level = (color[channel] as u32 * levels + 127) / 255;
            out[channel] = ((level * 255 + levels / 2) / levels) as u8;
        }
        out
    };
    let mut bits: Option<u32> = None;
    if distinct.len() > MAX_SYNTHESIZED_MATERIALS {
        for candidate in (2..=7u32).rev() {
            let quantized: HashSet<[u8; 4]> =
                distinct.iter().map(|c| quantize(*c, candidate)).collect();
            if quantized.len() <= MAX_SYNTHESIZED_MATERIALS {
                bits = Some(candidate);
                break;
            }
        }
        if bits.is_none() {
            bits = Some(2);
        }
    }
    let representative = |color: [u8; 4]| -> [u8; 4] {
        match bits {
            Some(bits) => quantize(color, bits),
            None => color,
        }
    };

    let mut name_by_color: HashMap<[u8; 4], String> = HashMap::new();
    for (i, color) in face_colors.iter().enumerate() {
        let Some(color) = color else { continue };
        let color = representative(*color);
        let name = match name_by_color.get(&color) {
            Some(name) => name.clone(),
            None => {
                let base = if color[3] < 255 {
                    format!(
                        "scanforge_color_{:02x}{:02x}{:02x}{:02x}",
                        color[0], color[1], color[2], color[3]
                    )
                } else {
                    format!(
                        "scanforge_color_{:02x}{:02x}{:02x}",
                        color[0], color[1], color[2]
                    )
                };
                let mut name = base.clone();
                let mut suffix = 2;
                while materials.iter().any(|m| m.name == name) {
                    name = format!("{base}_{suffix}");
                    suffix += 1;
                }
                materials.push(Material {
                    name: name.clone(),
                    diffuse: Some([
                        color[0] as f64 / 255.0,
                        color[1] as f64 / 255.0,
                        color[2] as f64 / 255.0,
                        color[3] as f64 / 255.0,
                    ]),
                    texture: None,
                });
                name_by_color.insert(color, name.clone());
                name
            }
        };
        assignments[i] = Some(name);
    }

    notes.push(match bits {
        Some(bits) => format!(
            "OBJ: synthesized {} MTL materials from face/vertex colors (cap {}); \
             {} distinct face colors exceeded the cap, so material colors were \
             quantized to {bits} bits per channel — exact vertex colors remain \
             in the OBJ v lines",
            name_by_color.len(),
            MAX_SYNTHESIZED_MATERIALS,
            distinct.len()
        ),
        None => format!(
            "OBJ: synthesized {} MTL materials from face/vertex colors (exact \
             colors; uniform-color faces match their vertex color) — vertex \
             colors also remain in the OBJ v lines",
            name_by_color.len()
        ),
    });
    (materials, assignments, notes)
}

/// Materials to write: the scene's, plus a synthesized texture
/// material when a texture is declared but no material carries it,
/// plus placeholders for face material names without definitions.
pub fn effective_materials(scene: &Scene) -> Vec<Material> {
    let mut materials = scene.materials.clone();
    for face in &scene.faces {
        if let Some(name) = &face.material {
            ensure_material(&mut materials, name);
        }
    }
    if let Some(texture) = &scene.texture_name {
        let base = basename(texture);
        if !materials
            .iter()
            .any(|m| m.texture.as_deref().map(basename).as_deref() == Some(base.as_str()))
        {
            materials.push(Material {
                name: "ScanForgeTexture".to_string(),
                diffuse: Some([1.0, 1.0, 1.0, 1.0]),
                texture: Some(base),
            });
        }
    }
    materials
}

fn face_material_name(face: &SceneFace, materials: &[Material]) -> Option<String> {
    if let Some(name) = &face.material {
        return Some(name.clone());
    }
    // Unmaterialed faces take the synthesized texture material when
    // one exists, so the texture actually displays.
    materials
        .iter()
        .find(|m| m.name == "ScanForgeTexture")
        .map(|m| m.name.clone())
}

fn ensure_material(materials: &mut Vec<Material>, name: &str) {
    if !materials.iter().any(|m| m.name == name) && materials.len() < MAX_MATERIALS {
        materials.push(Material {
            name: name.to_string(),
            ..Material::default()
        });
    }
}

fn parse_floats(rest: &str, label: &str, line_no: usize, what: &str) -> Result<Vec<f64>> {
    let mut values = Vec::new();
    for token in rest.split_whitespace() {
        let value: f64 = token.parse().map_err(|_| {
            PlyError::invalid_input(format!(
                "{label} line {}: \"{token}\" is not a number in a \"{what}\" record. \
                 The file is corrupt; re-export it from the source application.",
                line_no + 1
            ))
        })?;
        values.push(value);
        if values.len() > 16 {
            break;
        }
    }
    Ok(values)
}

fn parse_corner(
    token: &str,
    vertex_count: usize,
    uv_count: usize,
    normal_count: usize,
    label: &str,
    line_no: usize,
) -> Result<(u32, Option<u32>, Option<u32>)> {
    let mut parts = token.split('/');
    let v = resolve_index(
        parts.next().unwrap_or(""),
        vertex_count,
        label,
        line_no,
        "vertex",
    )?;
    let vt = match parts.next() {
        None | Some("") => None,
        Some(text) => Some(resolve_index(text, uv_count, label, line_no, "texture")?),
    };
    let vn = match parts.next() {
        None | Some("") => None,
        Some(text) => Some(resolve_index(text, normal_count, label, line_no, "normal")?),
    };
    if parts.next().is_some() {
        return Err(bad_line(label, line_no, "face corner has too many indices"));
    }
    Ok((v, vt, vn))
}

fn resolve_index(text: &str, count: usize, label: &str, line_no: usize, what: &str) -> Result<u32> {
    let raw: i64 = text.parse().map_err(|_| {
        PlyError::invalid_input(format!(
            "{label} line {}: \"{text}\" is not a valid {what} index. The file is \
             corrupt; re-export it from the source application.",
            line_no + 1
        ))
    })?;
    let resolved = if raw > 0 {
        raw - 1
    } else if raw < 0 {
        count as i64 + raw
    } else {
        -1
    };
    if resolved < 0 || resolved >= count as i64 {
        return Err(PlyError::invalid_input(format!(
            "{label} line {}: {what} index {raw} is out of range ({} {what} records \
             defined so far). The file is corrupt or truncated; re-export it from \
             the source application.",
            line_no + 1,
            count
        )));
    }
    Ok(resolved as u32)
}

fn bad_line(label: &str, line_no: usize, why: &str) -> PlyError {
    PlyError::invalid_input(format!(
        "{label} line {}: {why}. The file is corrupt; re-export it from the \
         source application.",
        line_no + 1
    ))
}

fn too_many(label: &str, what: &str) -> PlyError {
    PlyError::unsupported_input(format!(
        "{label} declares more {what} than ScanForge's in-memory hub limit. \
         Reduce it in the source application first."
    ))
}

fn cap_name(name: &str) -> String {
    clean_comment(name).chars().take(255).collect()
}

/// OBJ-safe material name (no whitespace/control characters).
pub fn obj_name(name: &str) -> String {
    let clean: String = name
        .chars()
        .map(|c| {
            if c.is_whitespace() || c.is_control() {
                '_'
            } else {
                c
            }
        })
        .take(255)
        .collect();
    if clean.is_empty() {
        "material".to_string()
    } else {
        clean
    }
}

fn fmt_channel(value: u8) -> String {
    fmt_f64(value as f64 / 255.0)
}
