//! MeshLab reference-fixture tests (item #6).
//!
//! The fixtures under `examples/test-files/meshlab-*` are hand-crafted
//! to MeshLab/VCGLIB export conventions (see
//! `scripts/generate-test-fixtures.py`) — independently produced, not
//! ScanForge output — so they test retention against a real source
//! application's habits: `quality` scalar fields (vertex + face),
//! vertex normals/colors/alpha, OBJ `g` groups + `usemtl` materials +
//! `map_Kd` texture, and a hand-built GLB with embedded texture.
//!
//! Known retention gaps these tests deliberately do NOT assert away
//! (documented for the coordinator; fixing them is in hub/obj/glb
//! code outside this workstream):
//! * OBJ group names (`g walls`) are not retained separately when a
//!   `usemtl` is active — faces carry the material only, and OBJ
//!   output groups by material, so original group names are lost.
//! * Face scalar fields (face `quality`) survive in the scene and
//!   PLY round-trip, but no hub output format carries them and the
//!   report's scalar-field lines describe vertex scalars only.
//! * GLB has no custom attribute for arbitrary scalars (`quality`);
//!   retention is via the attributes CSV sidecar. LAS likewise
//!   (no extra-bytes dimensions written); E57 carries them as custom
//!   prototype fields; DXF as XDATA.

use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};

use scanforge_core::e57::{read_e57, write_e57};
use scanforge_core::glb::read_glb;
use scanforge_core::hub::{convert_hub_file, HubOptions, OutFormat, SampleSpacing};
use scanforge_core::inspect::{inspect_any_file, load_scene_file};
use scanforge_core::obj::write_obj;
use scanforge_core::{ConvertOptions, Mode, NullSink, Unit, Units};

static COUNTER: AtomicUsize = AtomicUsize::new(0);

fn fixture(name: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../examples/test-files")
        .join(name)
}

fn temp_dir(name: &str) -> PathBuf {
    // CARGO_TARGET_TMPDIR (set by cargo for integration tests) keeps
    // job folders off a small /tmp tmpfs.
    let base = std::env::var_os("CARGO_TARGET_TMPDIR")
        .map(PathBuf::from)
        .unwrap_or_else(std::env::temp_dir);
    let dir = base.join(format!(
        "scanforge-meshlab-{}-{}-{}",
        std::process::id(),
        name,
        COUNTER.fetch_add(1, Ordering::SeqCst)
    ));
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn hub_options(formats: Vec<OutFormat>) -> HubOptions {
    let mut options = HubOptions::new(ConvertOptions {
        mode: Mode::Auto,
        units: Units::parse("m").unwrap(),
        reduce: None,
        restart: false,
    });
    options.formats = formats;
    // Test spacing (default 5 mm sampling is covered in stage_b).
    options.sample_spacing = SampleSpacing::parse("100mm").unwrap();
    options
}

fn scalar(scalars: &[(String, f64)], name: &str) -> Option<f64> {
    scalars.iter().find(|(n, _)| n == name).map(|(_, v)| *v)
}

#[test]
fn meshlab_quality_mesh_ply_loads_with_scalars_normals_color() {
    let scene = load_scene_file(&fixture("meshlab-quality-mesh.ply")).unwrap();
    assert_eq!(scene.vertices.len(), 8);
    assert_eq!(scene.faces.len(), 12);
    assert_eq!(scene.declared_units, Some(Unit::Meter));
    assert_eq!(scene.dims(), Some([2.0, 1.0, 0.5]));
    assert!(scene.has_vertex_color());
    assert!(scene.has_normals());
    // Vertex quality 0.10..0.80 in order.
    for (i, vertex) in scene.vertices.iter().enumerate() {
        let quality = scalar(&vertex.scalars, "quality").expect("vertex quality");
        assert!((quality - 0.1 * (i as f64 + 1.0)).abs() < 1e-6, "{quality}");
        assert!(vertex.normal.is_some());
        assert_eq!(vertex.color.map(|c| c[3]), Some(255));
    }
    // Face quality retained in the scene.
    for (i, face) in scene.faces.iter().enumerate() {
        let quality = scalar(&face.scalars, "quality").expect("face quality");
        assert!(
            (quality - 0.05 * (i as f64 + 1.0)).abs() < 1e-6,
            "{quality}"
        );
    }
    // Metadata inventory names the scalar field.
    let metadata = inspect_any_file(&fixture("meshlab-quality-mesh.ply")).unwrap();
    assert!(metadata.is_mesh);
    assert!(
        metadata.fields.iter().any(|f| f == "vertex.quality"),
        "fields: {:?}",
        metadata.fields
    );
    assert!(
        metadata.fields.iter().any(|f| f == "face.quality"),
        "fields: {:?}",
        metadata.fields
    );
    let detail = metadata.detail_lines().join("\n");
    assert!(detail.contains("quality"), "{detail}");
}

#[test]
fn meshlab_points_ply_loads_as_point_cloud_with_quality() {
    let scene = load_scene_file(&fixture("meshlab-points.ply")).unwrap();
    assert_eq!(scene.vertices.len(), 20);
    assert!(scene.faces.is_empty(), "point cloud");
    assert_eq!(scene.dims(), Some([2.0, 1.5, 0.0]));
    assert!(scene.has_vertex_color() && scene.has_normals());
    let last = scalar(&scene.vertices[19].scalars, "quality").unwrap();
    assert!((last - 0.20).abs() < 1e-6);
    let metadata = inspect_any_file(&fixture("meshlab-points.ply")).unwrap();
    assert!(!metadata.is_mesh);
}

#[test]
fn meshlab_quality_survives_ply_and_e57_round_trips() {
    let scene = load_scene_file(&fixture("meshlab-quality-mesh.ply")).unwrap();
    // PLY serialization carries vertex + face quality.
    let ply = String::from_utf8(scene.to_ply_bytes()).unwrap();
    assert!(ply.contains("property double quality"), "{ply}");
    let back = scanforge_core::Scene::from_ply_bytes(ply.as_bytes(), "roundtrip.ply").unwrap();
    assert!(scalar(&back.vertices[7].scalars, "quality").is_some());
    assert!(scalar(&back.faces[11].scalars, "quality").is_some());

    // E57: quality as a custom prototype field, read back as scalar.
    let (e57, notes) = write_e57(&scene);
    assert!(
        notes.iter().any(|n| n.contains("quality")),
        "notes: {notes:?}"
    );
    let back = read_e57(&e57, "meshlab.e57").unwrap();
    assert_eq!(back.vertices.len(), 8);
    let quality = scalar(&back.vertices[7].scalars, "quality").expect("E57 quality");
    assert!((quality - 0.8).abs() < 1e-6, "{quality}");
}

#[test]
fn meshlab_quality_in_csv_sidecar_and_report_for_obj_glb_las() {
    let dir = temp_dir("quality-convert");
    let input = dir.join("meshlab-quality-mesh.ply");
    std::fs::copy(fixture("meshlab-quality-mesh.ply"), &input).unwrap();
    let summary = convert_hub_file(
        &input,
        Some(&dir),
        &hub_options(vec![OutFormat::Obj, OutFormat::Glb, OutFormat::Las]),
        &mut NullSink,
    )
    .unwrap();
    let names: Vec<String> = summary
        .files
        .iter()
        .map(|p| p.file_name().unwrap().to_string_lossy().into_owned())
        .collect();
    let csv_name = names
        .iter()
        .find(|n| n.ends_with("-attributes.csv"))
        .unwrap_or_else(|| panic!("attributes CSV sidecar missing: {names:?}"));
    let csv = std::fs::read_to_string(summary.folder.join(csv_name)).unwrap();
    assert!(csv.lines().next().unwrap().contains("quality"), "{csv}");
    assert!(csv.contains("0.8"), "quality values in CSV: {csv}");
    let report = std::fs::read_to_string(&summary.report).unwrap();
    assert!(report.contains("quality"), "{report}");
    assert!(report.contains("sidecar"), "{report}");
}

#[test]
fn meshlab_groups_obj_materials_and_texture_retained() {
    let scene = load_scene_file(&fixture("meshlab-groups.obj")).unwrap();
    // OBJ reader expands per-corner attributes: 2 quads -> 8 corner
    // vertices from 6 source positions.
    assert_eq!(scene.vertices.len(), 8);
    assert_eq!(scene.faces.len(), 2);
    assert_eq!(scene.declared_units, Some(Unit::Meter));
    assert!(scene.has_uv());
    assert!(scene.has_normals());
    // Materials from the MTL, faces assigned by usemtl.
    let material_names: Vec<&str> = scene.materials.iter().map(|m| m.name.as_str()).collect();
    assert!(
        material_names.contains(&"wall_material"),
        "{material_names:?}"
    );
    assert!(
        material_names.contains(&"roof_material"),
        "{material_names:?}"
    );
    assert_eq!(scene.faces[0].material.as_deref(), Some("wall_material"));
    assert_eq!(scene.faces[1].material.as_deref(), Some("roof_material"));
    // Texture reference + bytes (sidecar beside the OBJ).
    assert!(
        scene
            .texture_files()
            .iter()
            .any(|n| n == "meshlab-texture.png"),
        "textures: {:?}",
        scene.texture_files()
    );
    assert!(
        scene
            .textures
            .iter()
            .any(|t| t.name == "meshlab-texture.png" && !t.bytes.is_empty()),
        "texture bytes loaded from sidecar"
    );
    let roof = scene
        .materials
        .iter()
        .find(|m| m.name == "roof_material")
        .unwrap();
    assert_eq!(roof.texture.as_deref(), Some("meshlab-texture.png"));
    assert!(roof.diffuse.is_some());

    // OBJ output keeps both materials + the map_Kd reference.
    let output = write_obj(&scene, "meshlab-groups");
    let obj = String::from_utf8(output.obj).unwrap();
    assert!(obj.contains("usemtl wall_material"), "{obj}");
    assert!(obj.contains("usemtl roof_material"), "{obj}");
    let mtl = String::from_utf8(output.mtl.expect("MTL written")).unwrap();
    assert!(mtl.contains("newmtl roof_material"), "{mtl}");
    assert!(mtl.contains("map_Kd meshlab-texture.png"), "{mtl}");
    assert!(output
        .texture_names
        .iter()
        .any(|n| n == "meshlab-texture.png"));

    // Inspect names the texture.
    let metadata = inspect_any_file(&fixture("meshlab-groups.obj")).unwrap();
    assert!(metadata.has_uv);
    assert!(
        metadata
            .texture_files
            .iter()
            .any(|n| n == "meshlab-texture.png"),
        "{:?}",
        metadata.texture_files
    );
    assert_eq!(metadata.material_count, 2);
}

#[test]
fn meshlab_glb_loads_with_color_material_texture() {
    let bytes = std::fs::read(fixture("meshlab-mesh.glb")).unwrap();
    let scene = read_glb(&bytes, "meshlab-mesh.glb").unwrap();
    assert_eq!(scene.vertices.len(), 8);
    assert_eq!(scene.faces.len(), 12);
    assert_eq!(scene.dims(), Some([2.0, 1.0, 0.5]));
    assert!(scene.has_vertex_color());
    assert!(scene.has_uv());
    assert!(
        scene.materials.iter().any(|m| m.name == "meshlab_material"),
        "materials: {:?}",
        scene.materials.iter().map(|m| &m.name).collect::<Vec<_>>()
    );
    assert!(
        !scene.textures.is_empty(),
        "embedded texture extracted from GLB"
    );
    let metadata = inspect_any_file(&fixture("meshlab-mesh.glb")).unwrap();
    assert!(metadata.is_mesh);
    assert!(metadata.has_vertex_color);
}
