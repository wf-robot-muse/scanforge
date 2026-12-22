//! Stage B (conversion hub + item #4 metadata) tests: format
//! round-trips, destination packages, report assertions, metadata
//! describe/detail, and malformed-input errors (never panics).

use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};

use scanforge_core::e57::{crc32c, read_e57, write_e57};
use scanforge_core::glb::{read_glb, write_glb};
use scanforge_core::hub::{
    convert_hub_bytes, convert_hub_file, package_formats, package_formats_for, parse_formats,
    Destination, HubOptions, OutFormat, SampleSpacing,
};
use scanforge_core::inspect::{inspect_any_bytes, inspect_any_file};
use scanforge_core::las::{read_las, write_las};
use scanforge_core::model::{Material, Scene, SceneFace, SceneVertex, Texture};
use scanforge_core::obj::{read_obj, write_obj};
use scanforge_core::{ConvertOptions, Mode, NullSink, Reduce, Unit, Units};

static COUNTER: AtomicUsize = AtomicUsize::new(0);

fn temp_dir(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "scanforge-stageb-{}-{}-{}",
        std::process::id(),
        name,
        COUNTER.fetch_add(1, Ordering::SeqCst)
    ));
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn convert_options(units: &str) -> ConvertOptions {
    ConvertOptions {
        mode: Mode::Auto,
        units: Units::parse(units).unwrap(),
        reduce: None,
        restart: false,
    }
}

fn hub_options(destination: Option<Destination>, formats: Vec<OutFormat>) -> HubOptions {
    HubOptions {
        destination,
        formats,
        convert: convert_options("m"),
        sample_spacing: SampleSpacing::Default,
    }
}

const PNG_BYTES: &[u8] = b"\x89PNG\r\n\x1a\nfake-png-payload-for-scanforge-tests";

fn mesh_scene() -> Scene {
    let mut scene = Scene {
        source_format: "PLY".to_string(),
        declared_units: Some(Unit::Meter),
        crs: Some("EPSG:32616".to_string()),
        comments: vec!["test mesh".to_string()],
        texture_name: Some("texture.png".to_string()),
        materials: vec![Material {
            name: "wall".to_string(),
            diffuse: Some([0.8, 0.2, 0.1, 0.9]),
            texture: Some("texture.png".to_string()),
        }],
        textures: vec![Texture {
            name: "texture.png".to_string(),
            bytes: PNG_BYTES.to_vec(),
        }],
        ..Scene::default()
    };
    let positions = [
        [0.0, 0.0, 0.0],
        [2.0, 0.0, 0.0],
        [2.0, 3.0, 0.5],
        [0.0, 3.0, 0.5],
    ];
    let colors = [
        [255, 0, 0, 255],
        [0, 255, 0, 200],
        [0, 0, 255, 255],
        [255, 255, 0, 255],
    ];
    for (i, pos) in positions.iter().enumerate() {
        scene.vertices.push(SceneVertex {
            pos: *pos,
            color: Some(colors[i]),
            normal: Some([0.0, 0.0, 1.0]),
            uv: Some([i as f64 * 0.25, 1.0 - i as f64 * 0.25]),
            classification: Some(2 + i as i64),
            intensity: Some(10.5 + i as f64),
            gps_time: Some(123456.25 + i as f64),
            scalars: vec![("roughness".to_string(), 0.5 + i as f64 * 0.1)],
        });
    }
    scene.faces.push(SceneFace {
        indices: vec![0, 1, 2],
        color: Some([10, 20, 30, 128]),
        material: Some("wall".to_string()),
        classification: Some(6),
        ..SceneFace::default()
    });
    scene.faces.push(SceneFace {
        indices: vec![0, 2, 3],
        color: Some([40, 50, 60, 255]),
        material: Some("wall".to_string()),
        classification: Some(6),
        ..SceneFace::default()
    });
    scene
}

fn points_scene() -> Scene {
    let mut scene = mesh_scene();
    scene.faces.clear();
    scene
}

const EVERYTHING_MESH_PLY: &str = "\
ply
format ascii 1.0
comment units: meters
comment TextureFile texture.png
comment crs: EPSG:32616
element vertex 4
property float x
property float y
property float z
property uchar red
property uchar green
property uchar blue
property uchar alpha
property float nx
property float ny
property float nz
property float u
property float v
property float intensity
property uchar classification
element face 2
property list uchar int vertex_indices
property uchar red
property uchar green
property uchar blue
property uchar alpha
property int classification
property list uchar float texcoord
end_header
0 0 0 255 0 0 255 0 0 1 0 0 1.5 2
2 0 0 0 255 0 200 0 0 1 1 0 2.5 2
2 3 0.5 0 0 255 255 0 0 1 1 1 3.5 5
0 3 0.5 255 255 0 255 0 0 1 0 1 4.5 5
3 0 1 2 255 0 0 128 6 6 0 0 1 0 1 1
3 0 2 3 0 0 255 255 6 6 0 0 1 1 0 1
";

const POINTS_PLY: &str = "\
ply
format ascii 1.0
comment units: meters
comment crs: EPSG:32616
element vertex 4
property float x
property float y
property float z
property uchar red
property uchar green
property uchar blue
property uchar classification
property float intensity
property double gps_time
property float roughness
end_header
0 0 0 255 0 0 2 10.5 123456.25 0.5
1 0 0 0 255 0 5 20.5 123457.25 0.6
2 1 0 0 0 255 2 30.5 123458.25 0.7
3 1 1 255 255 0 9 40.5 123459.25 0.8
";

fn approx(a: f64, b: f64, tolerance: f64) -> bool {
    (a - b).abs() <= tolerance
}

#[test]
fn destination_and_format_parsing() {
    assert_eq!(Destination::parse("autocad").unwrap(), Destination::AutoCad);
    assert_eq!(Destination::parse("ReCap").unwrap(), Destination::ReCap);
    assert_eq!(Destination::parse("3dsmax").unwrap(), Destination::Max3ds);
    assert_eq!(Destination::parse("3ds-max").unwrap(), Destination::Max3ds);
    assert_eq!(Destination::parse("max").unwrap(), Destination::Max3ds);
    assert!(Destination::parse("blender").is_err());
    assert_eq!(Destination::AutoCad.name(), "autocad");
    assert_eq!(Destination::Max3ds.label(), "3ds Max");
    assert_eq!(
        package_formats(Destination::AutoCad),
        vec![OutFormat::Dxf, OutFormat::E57]
    );
    assert_eq!(
        package_formats(Destination::ReCap),
        vec![OutFormat::E57, OutFormat::Las]
    );
    assert_eq!(
        package_formats(Destination::Max3ds),
        vec![OutFormat::Glb, OutFormat::Obj]
    );
    // Points to 3ds Max: OBJ dropped (mesh-only), LAS instead.
    assert_eq!(
        package_formats_for(Destination::Max3ds, false),
        vec![OutFormat::Glb, OutFormat::Las]
    );
    assert_eq!(
        package_formats_for(Destination::Max3ds, true),
        vec![OutFormat::Glb, OutFormat::Obj]
    );
    assert_eq!(
        parse_formats("dxf,obj,glb,e57,las").unwrap(),
        vec![
            OutFormat::Dxf,
            OutFormat::Obj,
            OutFormat::Glb,
            OutFormat::E57,
            OutFormat::Las
        ]
    );
    assert_eq!(
        parse_formats(" obj, obj ,dxf").unwrap(),
        vec![OutFormat::Obj, OutFormat::Dxf]
    );
    assert!(parse_formats("").is_err());
    assert!(parse_formats("fbx").is_err());
    assert_eq!(OutFormat::Glb.extension(), "glb");
    // Resolution: legacy DXF-only, package, explicit override.
    assert_eq!(
        hub_options(None, vec![]).resolved_formats(),
        vec![OutFormat::Dxf]
    );
    assert_eq!(
        hub_options(Some(Destination::ReCap), vec![]).resolved_formats(),
        vec![OutFormat::E57, OutFormat::Las]
    );
    assert_eq!(
        hub_options(Some(Destination::ReCap), vec![OutFormat::Obj]).resolved_formats(),
        vec![OutFormat::Obj]
    );
}

#[test]
fn obj_round_trip_preserves_geometry_color_uv_normal_material_texture() {
    let scene = mesh_scene();
    let output = write_obj(&scene, "mesh");
    assert_eq!(output.mtl_name.as_deref(), Some("mesh.mtl"));
    assert_eq!(output.texture_names, vec!["texture.png".to_string()]);
    let obj_text = String::from_utf8_lossy(&output.obj);
    assert!(obj_text.contains("mtllib mesh.mtl"), "{obj_text}");
    assert!(obj_text.contains("usemtl wall"), "{obj_text}");
    assert!(obj_text.contains("# units: meters"), "{obj_text}");
    assert!(obj_text.contains("# crs: EPSG:32616"), "{obj_text}");
    let mtl_text = String::from_utf8_lossy(output.mtl.as_ref().unwrap());
    assert!(mtl_text.contains("newmtl wall"), "{mtl_text}");
    assert!(mtl_text.contains("map_Kd texture.png"), "{mtl_text}");
    assert!(mtl_text.contains("d 0.9"), "{mtl_text}");

    let back = read_obj(&output.obj, "mesh.obj", output.mtl.as_deref()).unwrap();
    assert_eq!(back.vertices.len(), 4);
    assert_eq!(back.faces.len(), 2);
    assert_eq!(back.vertices[2].pos, [2.0, 3.0, 0.5]);
    assert_eq!(back.vertices[0].color, Some([255, 0, 0, 255]));
    assert_eq!(back.vertices[1].color.unwrap()[3], 200);
    assert_eq!(back.vertices[1].uv, Some([0.25, 0.75]));
    assert_eq!(back.vertices[0].normal, Some([0.0, 0.0, 1.0]));
    assert_eq!(back.faces[0].material.as_deref(), Some("wall"));
    assert_eq!(back.declared_units, Some(Unit::Meter));
    assert_eq!(back.crs.as_deref(), Some("EPSG:32616"));
    assert_eq!(back.texture_name.as_deref(), Some("texture.png"));
    let material = &back.materials[0];
    assert!(approx(material.diffuse.unwrap()[0], 0.8, 1e-9));
    assert!(approx(material.diffuse.unwrap()[3], 0.9, 1e-9));
}

#[test]
fn obj_reader_negative_indices_polygons_groups_and_vertex_colors() {
    let obj = "\
# units: feet
mtllib scene.mtl
o building
v 0 0 0 1 0 0
v 1 0 0 0 1 0
v 1 1 0 0 0 1
v 0 1 0 1 1 0
v 0.5 0.5 1 1 1 1
vt 0 0
vt 1 0
vt 1 1
vt 0 1
vt 0.5 0.5
vn 0 0 1
usemtl roof
f -5/-5/-1 -4/-4/-1 -3/-3/-1 -2/-2/-1
f 1//1 2//1 5//1
";
    let mtl = "newmtl roof\nKd 0.5 0.25 0.125\nd 0.75\nmap_Kd roof.png\n";
    let scene = read_obj(obj.as_bytes(), "scene.obj", Some(mtl.as_bytes())).unwrap();
    assert_eq!(scene.faces.len(), 2);
    assert_eq!(scene.faces[0].indices.len(), 4, "quad kept as polygon");
    assert_eq!(scene.declared_units, Some(Unit::Foot));
    assert_eq!(scene.faces[0].material.as_deref(), Some("roof"));
    assert_eq!(scene.texture_name.as_deref(), Some("roof.png"));
    assert!(scene.has_vertex_color());
    assert!(scene.has_uv());
    assert!(scene.has_normals());
    // Out-of-range index is a descriptive error, not a panic.
    let bad = "v 0 0 0\nv 1 0 0\nv 0 1 0\nf 1 2 99\n";
    let err = read_obj(bad.as_bytes(), "bad.obj", None).unwrap_err();
    assert!(err.message.contains("out of range"), "{}", err.message);
}

#[test]
fn glb_round_trip_preserves_attributes_material_and_texture() {
    let scene = mesh_scene();
    let (glb, _notes) = write_glb(&scene);
    assert_eq!(&glb[0..4], b"glTF");
    let back = read_glb(&glb, "mesh.glb").unwrap();
    assert_eq!(back.vertices.len(), 4);
    assert_eq!(back.faces.len(), 2);
    assert!(approx(back.vertices[2].pos[1], 3.0, 1e-6));
    assert_eq!(back.vertices[0].color, Some([255, 0, 0, 255]));
    assert_eq!(back.vertices[1].color.unwrap()[3], 200);
    assert_eq!(back.vertices[1].uv, Some([0.25, 0.75]));
    assert!(approx(back.vertices[0].normal.unwrap()[2], 1.0, 1e-6));
    assert_eq!(back.vertices[3].classification, Some(5));
    assert!(approx(back.vertices[1].intensity.unwrap(), 11.5, 1e-4));
    assert!(approx(back.vertices[0].gps_time.unwrap(), 123456.25, 0.1));
    assert_eq!(back.crs.as_deref(), Some("EPSG:32616"));
    assert_eq!(back.declared_units, Some(Unit::Meter));
    assert_eq!(back.textures.len(), 1);
    assert_eq!(back.textures[0].bytes, PNG_BYTES);
    assert_eq!(back.materials[0].name, "wall");
    assert!(approx(back.materials[0].diffuse.unwrap()[0], 0.8, 1e-9));
    assert_eq!(back.faces[0].material.as_deref(), Some("wall"));
}

#[test]
fn glb_points_mode_and_lighting_camera_metadata() {
    let scene = points_scene();
    let (glb, _) = write_glb(&scene);
    let text = String::from_utf8_lossy(&glb);
    assert!(text.contains("\"mode\":0"), "points primitive");
    let back = read_glb(&glb, "pts.glb").unwrap();
    assert_eq!(back.vertices.len(), 4);
    assert!(back.faces.is_empty());

    // Hand-built GLB with a camera and a punctual light.
    let json = r#"{"asset":{"version":"2.0"},"scene":0,"scenes":[{"nodes":[0]}],"nodes":[{"mesh":0}],"meshes":[{"primitives":[{"attributes":{"POSITION":0},"mode":0}]}],"accessors":[{"bufferView":0,"componentType":5126,"count":1,"type":"VEC3","min":[1,2,3],"max":[1,2,3]}],"bufferViews":[{"buffer":0,"byteOffset":0,"byteLength":12}],"buffers":[{"byteLength":12}],"cameras":[{"type":"perspective","perspective":{"yfov":0.7,"znear":0.1}}],"extensions":{"KHR_lights_punctual":{"lights":[{"type":"directional","name":"sun"}]}}}"#;
    let mut json_bytes = json.as_bytes().to_vec();
    while !json_bytes.len().is_multiple_of(4) {
        json_bytes.push(b' ');
    }
    let mut bin = Vec::new();
    for value in [1.0f32, 2.0, 3.0] {
        bin.extend_from_slice(&value.to_le_bytes());
    }
    let total = 12 + 8 + json_bytes.len() + 8 + bin.len();
    let mut glb = Vec::new();
    glb.extend_from_slice(b"glTF");
    glb.extend_from_slice(&2u32.to_le_bytes());
    glb.extend_from_slice(&(total as u32).to_le_bytes());
    glb.extend_from_slice(&(json_bytes.len() as u32).to_le_bytes());
    glb.extend_from_slice(b"JSON");
    glb.extend_from_slice(&json_bytes);
    glb.extend_from_slice(&(bin.len() as u32).to_le_bytes());
    glb.extend_from_slice(b"BIN\0");
    glb.extend_from_slice(&bin);
    let metadata = inspect_any_bytes(&glb, "lit.glb").unwrap();
    assert!(metadata.lighting);
    assert_eq!(metadata.lights, 1);
    assert_eq!(metadata.cameras, 1);
    assert!(
        metadata.describe().contains("lighting"),
        "{}",
        metadata.describe()
    );
    assert!(
        metadata.describe().contains("1 cameras"),
        "{}",
        metadata.describe()
    );
}

#[test]
fn e57_round_trip_preserves_points_attributes_and_crs() {
    let scene = points_scene();
    let (e57, _notes) = write_e57(&scene);
    assert_eq!(&e57[0..8], b"ASTM-E57");
    assert_eq!(e57.len() % 1024, 0, "whole pages");
    for page in e57.chunks(1024) {
        // ASTM spec: page CRC-32C stored big-endian.
        let stored = u32::from_be_bytes([page[1020], page[1021], page[1022], page[1023]]);
        assert_eq!(stored, crc32c(&page[..1020]), "page CRC-32C big-endian");
    }
    let text = String::from_utf8_lossy(&e57);
    assert!(text.contains("<cartesianX"), "prototype in XML");
    assert!(text.contains("EPSG:32616"), "coordinateMetadata");
    // Spec form: fileOffset/recordCount are attributes, not children.
    assert!(
        text.contains("<points type=\"CompressedVector\" fileOffset=\""),
        "points attributes: {text}"
    );
    assert!(text.contains("recordCount=\"4\">"), "recordCount attribute");
    assert!(!text.contains("<recordCount"), "no child recordCount");
    assert!(!text.contains("<fileOffset"), "no child fileOffset");
    assert!(
        text.contains("<creationDateTime"),
        "creationDateTime present"
    );
    // Root and scan GUIDs are distinct.
    let guids: Vec<&str> = text
        .split("<guid type=\"String\"><![CDATA[")
        .skip(1)
        .map(|rest| rest.split("]]></guid>").next().unwrap())
        .collect();
    assert_eq!(guids.len(), 2, "root + scan guid: {guids:?}");
    assert_ne!(guids[0], guids[1], "root and scan GUIDs differ");
    let back = read_e57(&e57, "pts.e57").unwrap();
    assert_eq!(back.vertices.len(), 4);
    assert!(back.faces.is_empty());
    assert_eq!(back.vertices[2].pos, [2.0, 3.0, 0.5]);
    assert_eq!(back.vertices[0].color, Some([255, 0, 0, 255]));
    assert_eq!(back.vertices[1].color.unwrap()[3], 200);
    assert_eq!(back.vertices[3].classification, Some(5));
    assert!(approx(back.vertices[1].intensity.unwrap(), 11.5, 1e-12));
    assert!(approx(back.vertices[0].gps_time.unwrap(), 123456.25, 1e-9));
    assert_eq!(back.vertices[1].uv, Some([0.25, 0.75]));
    assert!(approx(back.vertices[0].normal.unwrap()[2], 1.0, 1e-12));
    assert!(
        back.vertices[2]
            .scalars
            .iter()
            .any(|(name, value)| name == "roughness" && approx(*value, 0.7, 1e-12)),
        "scalar field preserved: {:?}",
        back.vertices[2].scalars
    );
    assert_eq!(back.crs.as_deref(), Some("EPSG:32616"));
    assert_eq!(back.declared_units, Some(Unit::Meter));
}

#[test]
fn las_round_trip_preserves_points_classification_gps_and_crs() {
    let scene = points_scene();
    let (las, _notes) = write_las(&scene, Some(Unit::Meter));
    assert_eq!(&las[0..4], b"LASF");
    assert_eq!(las[24], 1);
    assert_eq!(las[25], 4, "LAS 1.4");
    assert_eq!(las[104], 7, "format 7 with RGB");
    let back = read_las(&las, "pts.las").unwrap();
    assert_eq!(back.vertices.len(), 4);
    assert!(approx(back.vertices[2].pos[0], 2.0, 0.001));
    assert!(approx(back.vertices[2].pos[2], 0.5, 0.001));
    assert_eq!(back.vertices[0].color, Some([255, 0, 0, 255]));
    assert_eq!(back.vertices[3].classification, Some(5));
    assert!(approx(back.vertices[1].intensity.unwrap(), 12.0, 0.01));
    assert!(approx(back.vertices[0].gps_time.unwrap(), 123456.25, 1e-9));
    assert_eq!(back.crs.as_deref(), Some("EPSG:32616"));
    assert_eq!(back.declared_units, Some(Unit::Meter));
}

#[test]
fn las_reader_legacy_12_format_3() {
    // Hand-built LAS 1.2, format 3 (GPS + RGB), scale 0.01.
    let mut las = vec![0u8; 227];
    las[0..4].copy_from_slice(b"LASF");
    las[24] = 1;
    las[25] = 2;
    las[94..96].copy_from_slice(&227u16.to_le_bytes());
    las[96..100].copy_from_slice(&227u32.to_le_bytes());
    las[104] = 3;
    las[105..107].copy_from_slice(&34u16.to_le_bytes());
    las[107..111].copy_from_slice(&2u32.to_le_bytes());
    for (at, value) in [
        (131, 0.01f64),
        (139, 0.01),
        (147, 0.01),
        (155, 100.0),
        (163, 200.0),
        (171, 300.0),
    ] {
        las[at..at + 8].copy_from_slice(&value.to_le_bytes());
    }
    for i in 0..2i32 {
        let start = las.len();
        las.resize(start + 34, 0);
        las[start..start + 4].copy_from_slice(&(i * 100).to_le_bytes());
        las[start + 4..start + 8].copy_from_slice(&0i32.to_le_bytes());
        las[start + 8..start + 12].copy_from_slice(&50i32.to_le_bytes());
        las[start + 12..start + 14].copy_from_slice(&42u16.to_le_bytes());
        las[start + 15] = 0x40 | 2; // key-point flag + class 2
        las[start + 20..start + 28].copy_from_slice(&(999.5f64).to_le_bytes());
        las[start + 28..start + 30].copy_from_slice(&65535u16.to_le_bytes());
    }
    let scene = read_las(&las, "legacy.las").unwrap();
    assert_eq!(scene.vertices.len(), 2);
    assert!(approx(scene.vertices[1].pos[0], 101.0, 1e-9));
    assert!(approx(scene.vertices[0].pos[2], 300.5, 1e-9));
    assert_eq!(scene.vertices[0].classification, Some(2));
    assert!(approx(scene.vertices[0].intensity.unwrap(), 42.0, 1e-9));
    assert!(approx(scene.vertices[0].gps_time.unwrap(), 999.5, 1e-9));
    assert_eq!(scene.vertices[0].color, Some([255, 0, 0, 255]));
}

#[test]
fn malformed_laz_is_formatted_error() {
    // Item #5: LAZ is supported; malformed LAZ errors are formatted.
    let err = read_las(b"LASF whatever", "scan.laz").unwrap_err();
    assert!(err.message.contains("scan.laz"), "{}", err.message);
    let err = inspect_any_bytes(b"LASF whatever", "scan.laz").unwrap_err();
    assert!(err.message.contains("scan.laz"), "{}", err.message);
    let err = convert_hub_bytes(
        b"LASF whatever",
        "scan.laz",
        &hub_options(Some(Destination::ReCap), vec![]),
        &mut NullSink,
    )
    .unwrap_err();
    assert!(err.message.contains("scan.laz"), "{}", err.message);
}

#[test]
fn ply_to_each_destination_package_contents_and_report() {
    for (destination, expected_files) in [
        (
            Destination::AutoCad,
            vec![
                "mesh.dxf",
                "mesh.e57",
                "texture.png",
                "scanforge-report.txt",
            ],
        ),
        (
            Destination::ReCap,
            vec!["mesh.e57", "mesh.las", "scanforge-report.txt"],
        ),
        (
            Destination::Max3ds,
            vec![
                "mesh.glb",
                "mesh.obj",
                "mesh.mtl",
                "texture.png",
                "scanforge-report.txt",
            ],
        ),
    ] {
        let dir = temp_dir(destination.name());
        std::fs::write(dir.join("mesh.ply"), EVERYTHING_MESH_PLY).unwrap();
        std::fs::write(dir.join("texture.png"), PNG_BYTES).unwrap();
        let summary = convert_hub_file(
            &dir.join("mesh.ply"),
            None,
            &hub_options(Some(destination), vec![]),
            &mut NullSink,
        )
        .unwrap();
        assert_eq!(summary.folder, dir.join("mesh_scanforge"));
        assert_eq!(summary.destination, Some(destination));
        let names: Vec<String> = summary
            .files
            .iter()
            .map(|p| p.file_name().unwrap().to_string_lossy().into_owned())
            .collect();
        for expected in &expected_files {
            assert!(
                names.iter().any(|n| n == expected),
                "{} package missing {expected}: {names:?}",
                destination.label()
            );
            assert!(summary.folder.join(expected).exists());
        }
        let report = std::fs::read_to_string(&summary.report).unwrap();
        assert!(report.contains(destination.label()), "{report}");
        assert!(report.contains("Metadata: mesh"), "{report}");
        assert!(report.contains("units: meters"), "{report}");
        assert!(report.contains("Converted:"), "{report}");
        assert!(report.contains("Not convertible:"), "{report}");
        assert!(report.contains("EPSG:32616"), "{report}");
        assert_eq!(summary.summary.vertices_in, 4);
        assert_eq!(summary.summary.faces_in, 2);
        assert!(summary.metadata.has_normals);
        assert!(summary.metadata.has_face_color);
    }
}

#[test]
fn hub_bytes_zip_folder_names_and_report() {
    let (zip, summary) = convert_hub_bytes(
        POINTS_PLY.as_bytes(),
        "pts.ply",
        &hub_options(Some(Destination::ReCap), vec![]),
        &mut NullSink,
    )
    .unwrap();
    assert_eq!(summary.folder, "pts_scanforge");
    assert_eq!(summary.report, "scanforge-report.txt");
    assert!(summary.files.iter().any(|f| f == "pts.e57"));
    assert!(summary.files.iter().any(|f| f == "pts.las"));
    let text = String::from_utf8_lossy(&zip);
    assert!(text.contains("pts_scanforge/pts.e57"), "zip entries");
    assert!(text.contains("pts_scanforge/pts.las"), "zip entries");
    assert!(
        text.contains("pts_scanforge/scanforge-report.txt"),
        "zip entries"
    );
    assert!(text.contains("ReCap"), "report in zip");
    assert!(text.contains("classification"), "report in zip");
}

#[test]
fn obj_input_to_dxf_and_glb() {
    let dir = temp_dir("obj-in");
    let scene = mesh_scene();
    let output = write_obj(&scene, "mesh");
    std::fs::write(dir.join("mesh.obj"), &output.obj).unwrap();
    std::fs::write(dir.join("mesh.mtl"), output.mtl.as_ref().unwrap()).unwrap();
    std::fs::write(dir.join("texture.png"), PNG_BYTES).unwrap();
    let summary = convert_hub_file(
        &dir.join("mesh.obj"),
        None,
        &hub_options(None, vec![OutFormat::Dxf, OutFormat::Glb]),
        &mut NullSink,
    )
    .unwrap();
    let dxf = std::fs::read_to_string(summary.folder.join("mesh.dxf")).unwrap();
    assert!(dxf.contains("ENTITIES"), "DXF entities");
    assert!(dxf.contains("ScanForgeTexture"), "texture MATERIAL");
    assert!(dxf.contains("texture.png"), "texture reference");
    let glb = std::fs::read(summary.folder.join("mesh.glb")).unwrap();
    assert_eq!(&glb[0..4], b"glTF");
    let back = read_glb(&glb, "mesh.glb").unwrap();
    assert_eq!(back.textures.len(), 1, "texture embedded from sidecar");
    assert!(
        summary.folder.join("texture.png").exists(),
        "texture sidecar"
    );
}

#[test]
fn e57_and_las_inputs_to_dxf_and_glb() {
    let scene = points_scene();
    let (e57, _) = write_e57(&scene);
    let (las, _) = write_las(&scene, Some(Unit::Meter));
    for (bytes, label) in [(e57, "pts.e57"), (las, "pts.las")] {
        let (zip, summary) = convert_hub_bytes(
            &bytes,
            label,
            &hub_options(None, vec![OutFormat::Dxf, OutFormat::Glb]),
            &mut NullSink,
        )
        .unwrap();
        assert_eq!(summary.summary.vertices_in, 4, "{label}");
        let text = String::from_utf8_lossy(&zip);
        assert!(text.contains("pts_scanforge/pts.dxf"), "{label} dxf in zip");
        assert!(text.contains("pts_scanforge/pts.glb"), "{label} glb in zip");
        assert!(
            text.contains("CLASSIFICATION_"),
            "{label} classification layers in DXF"
        );
    }
}

#[test]
fn metadata_describe_and_detail_per_format() {
    // PLY mesh.
    let metadata = inspect_any_bytes(EVERYTHING_MESH_PLY.as_bytes(), "mesh.ply").unwrap();
    let describe = metadata.describe();
    assert!(
        describe.starts_with("mesh · 4 vertices · 2 faces"),
        "{describe}"
    );
    assert!(describe.contains("units: meters"), "{describe}");
    assert!(describe.contains("vertex + face color"), "{describe}");
    assert!(describe.contains("normals"), "{describe}");
    assert!(describe.contains("UV + texture"), "{describe}");
    assert!(describe.contains("classification"), "{describe}");
    assert!(describe.contains("no lighting"), "{describe}");
    assert!(!describe.contains('\n'), "one line: {describe}");
    let detail = metadata.detail_lines().join("\n");
    assert!(detail.contains("Format: PLY"), "{detail}");
    assert!(detail.contains("CRS: EPSG:32616"), "{detail}");
    assert!(detail.contains("texture.png"), "{detail}");
    assert!(detail.contains("vertex.classification"), "{detail}");

    // PLY points with GPS.
    let metadata = inspect_any_bytes(POINTS_PLY.as_bytes(), "pts.ply").unwrap();
    assert!(
        metadata.describe().contains("point cloud"),
        "{}",
        metadata.describe()
    );
    assert!(
        metadata.describe().contains("GPS EPSG:32616"),
        "{}",
        metadata.describe()
    );
    assert!(metadata.gps);

    // OBJ / GLB / E57 / LAS via writers.
    let scene = mesh_scene();
    let obj = write_obj(&scene, "mesh");
    let metadata = inspect_any_bytes(&obj.obj, "mesh.obj").unwrap();
    assert_eq!(metadata.format, "OBJ");
    assert!(metadata.is_mesh);
    let (glb, _) = write_glb(&scene);
    let metadata = inspect_any_bytes(&glb, "mesh.glb").unwrap();
    assert_eq!(metadata.format, "GLB");
    assert!(
        metadata.describe().contains("no lighting"),
        "{}",
        metadata.describe()
    );
    let (e57, _) = write_e57(&points_scene());
    let metadata = inspect_any_bytes(&e57, "pts.e57").unwrap();
    assert_eq!(metadata.format, "E57");
    assert!(metadata.gps);
    assert!(metadata.classification_values.is_some());
    let (las, _) = write_las(&points_scene(), Some(Unit::Meter));
    let metadata = inspect_any_bytes(&las, "pts.las").unwrap();
    assert_eq!(metadata.format, "LAS");
    assert!(
        metadata.describe().contains("GPS EPSG:32616"),
        "{}",
        metadata.describe()
    );
    let detail = metadata.detail_lines().join("\n");
    assert!(detail.contains("Lighting: none in source"), "{detail}");

    // File inspection finds OBJ sidecars.
    let dir = temp_dir("inspect-obj");
    std::fs::write(dir.join("mesh.obj"), &obj.obj).unwrap();
    std::fs::write(dir.join("mesh.mtl"), obj.mtl.as_ref().unwrap()).unwrap();
    let metadata = inspect_any_file(&dir.join("mesh.obj")).unwrap();
    assert_eq!(metadata.texture_files, vec!["texture.png".to_string()]);
    assert_eq!(metadata.material_count, 1);
}

#[test]
fn malformed_inputs_error_not_panic() {
    // OBJ: bad number, missing vertices.
    assert!(read_obj(b"v a b c\n", "x.obj", None).is_err());
    assert!(read_obj(b"# nothing\n", "x.obj", None).is_err());
    // GLB: bad signature, truncated, bad JSON.
    assert!(read_glb(b"nope", "x.glb").is_err());
    let (glb, _) = write_glb(&points_scene());
    assert!(read_glb(&glb[..glb.len() / 2], "x.glb").is_err());
    let mut bad_json = glb.clone();
    bad_json[20] = b'!';
    assert!(read_glb(&bad_json, "x.glb").is_err());
    // E57: bad signature, truncated.
    assert!(read_e57(b"ASTM-E57 short", "x.e57").is_err());
    let (e57, _) = write_e57(&points_scene());
    assert!(read_e57(&e57[..2048], "x.e57").is_err());
    // LAS: bad signature, truncated points.
    assert!(read_las(b"XXXX", "x.las").is_err());
    let (las, _) = write_las(&points_scene(), Some(Unit::Meter));
    assert!(read_las(&las[..las.len() - 10], "x.las").is_err());
    // Unknown format dispatch.
    let err = inspect_any_bytes(b"hello", "model.fbx").unwrap_err();
    assert!(err.message.contains("Supported inputs"), "{}", err.message);
    // PLY through hub dispatch.
    assert!(inspect_any_bytes(b"ply\nformat ascii 1.0\n", "x.ply").is_err());
}

#[test]
fn reduce_and_units_scaling_apply_to_hub_outputs() {
    let mut options = hub_options(None, vec![OutFormat::Obj, OutFormat::E57]);
    options.convert = ConvertOptions {
        mode: Mode::Auto,
        units: Units::parse("m:ft").unwrap(),
        reduce: Some(Reduce::Percent(50.0)),
        restart: false,
    };
    let (zip, summary) =
        convert_hub_bytes(POINTS_PLY.as_bytes(), "pts.ply", &options, &mut NullSink).unwrap();
    assert_eq!(summary.summary.vertices_in, 4);
    assert_eq!(summary.summary.vertices_out, 2, "50% of 4 points");
    let text = String::from_utf8_lossy(&zip);
    // First point 0,0,0; second kept point is index 2 (2,1,0) in feet.
    assert!(
        text.contains("6.561679790026246"),
        "scaled x in OBJ: {text}"
    );
    assert!(text.contains("# units: feet"), "declared target units");
    assert!(
        summary
            .summary
            .notes
            .iter()
            .any(|n| n.contains("reduced point cloud")),
        "{:?}",
        summary.summary.notes
    );
    // E57 is scaled back to true meters (OBJ keeps feet), and the
    // report note states the scale applied.
    assert!(
        summary
            .summary
            .notes
            .iter()
            .any(|n| n.contains("E57 coordinates scaled from feet to true meters (x0.3048)")),
        "E57 meters scaling note: {:?}",
        summary.summary.notes
    );
}

#[test]
fn mode_mismatch_and_reduce_too_large_are_errors() {
    let mut options = hub_options(Some(Destination::ReCap), vec![]);
    options.convert.mode = Mode::Mesh;
    let err =
        convert_hub_bytes(POINTS_PLY.as_bytes(), "pts.ply", &options, &mut NullSink).unwrap_err();
    assert!(err.message.contains("--mode mesh"), "{}", err.message);

    let mut options = hub_options(Some(Destination::Max3ds), vec![]);
    options.convert.mode = Mode::Point;
    let err = convert_hub_bytes(
        EVERYTHING_MESH_PLY.as_bytes(),
        "mesh.ply",
        &options,
        &mut NullSink,
    )
    .unwrap_err();
    assert!(err.message.contains("--mode point"), "{}", err.message);

    let mut options = hub_options(Some(Destination::ReCap), vec![]);
    options.convert.reduce = Some(Reduce::Count(100));
    let err =
        convert_hub_bytes(POINTS_PLY.as_bytes(), "pts.ply", &options, &mut NullSink).unwrap_err();
    assert!(err.message.contains("nothing to reduce"), "{}", err.message);
}

#[test]
fn attributes_sidecar_for_obj_and_report_limits() {
    let (zip, summary) = convert_hub_bytes(
        POINTS_PLY.as_bytes(),
        "pts.ply",
        &hub_options(None, vec![OutFormat::Obj]),
        &mut NullSink,
    )
    .unwrap();
    assert!(
        summary.files.iter().any(|f| f == "pts-attributes.csv"),
        "{:?}",
        summary.files
    );
    let text = String::from_utf8_lossy(&zip);
    assert!(
        text.contains("index,x,y,z,classification,intensity,gps_time,roughness"),
        "csv header"
    );
    assert!(text.contains("0,0,0,0,2,10.5,123456.25,0.5"), "csv row");
    assert!(
        summary
            .summary
            .not_convertible
            .iter()
            .any(|n| n.contains("OBJ: classification")),
        "{:?}",
        summary.summary.not_convertible
    );
}

#[test]
fn ply_normals_survive_into_scene_and_obj() {
    let scene = Scene::from_ply_bytes(EVERYTHING_MESH_PLY.as_bytes(), "mesh.ply").unwrap();
    assert_eq!(scene.vertices[0].normal, Some([0.0, 0.0, 1.0]));
    assert_eq!(scene.vertices[0].classification, Some(2));
    assert_eq!(scene.faces[0].classification, Some(6));
    assert_eq!(scene.faces[0].texcoords.len(), 3);
    let output = write_obj(&scene, "mesh");
    let text = String::from_utf8_lossy(&output.obj);
    assert!(text.contains("vn 0 0 1"), "{text}");
}

#[test]
fn glb_large_coordinates_note_and_missing_texture_note() {
    let mut scene = points_scene();
    for vertex in &mut scene.vertices {
        vertex.pos[0] += 500_000.0;
    }
    let (_glb, notes) = write_glb(&scene);
    assert!(
        notes.iter().any(|n| n.contains("32-bit float")),
        "{notes:?}"
    );

    // PLY declares a texture; bytes conversion cannot copy it.
    let (_zip, summary) = convert_hub_bytes(
        EVERYTHING_MESH_PLY.as_bytes(),
        "mesh.ply",
        &hub_options(Some(Destination::AutoCad), vec![]),
        &mut NullSink,
    )
    .unwrap();
    assert!(
        summary
            .summary
            .notes
            .iter()
            .any(|n| n.contains("texture image texture.png") && n.contains("not provided")),
        "{:?}",
        summary.summary.notes
    );
    assert!(
        summary.dxf_summary.is_some(),
        "DXF produced via streaming path"
    );
}

#[test]
fn legacy_dxf_only_hub_job() {
    let dir = temp_dir("legacy");
    std::fs::write(dir.join("pts.ply"), POINTS_PLY).unwrap();
    let summary = convert_hub_file(
        &dir.join("pts.ply"),
        None,
        &hub_options(None, vec![]),
        &mut NullSink,
    )
    .unwrap();
    assert_eq!(summary.formats, vec![OutFormat::Dxf]);
    assert!(summary.folder.join("pts.dxf").exists());
    assert!(summary.report.exists());
    assert_eq!(summary.summary.points_out, 4);
    let report = std::fs::read_to_string(&summary.report).unwrap();
    assert!(report.contains("Formats: DXF"), "{report}");
}

#[test]
fn e57_multiple_packets_and_index_round_trip() {
    let mut scene = Scene {
        source_format: "PLY".to_string(),
        declared_units: Some(Unit::Meter),
        ..Scene::default()
    };
    for i in 0..5000 {
        scene.vertices.push(SceneVertex {
            pos: [i as f64 * 0.5, (i % 50) as f64, (i % 7) as f64],
            color: Some([(i % 256) as u8, 128, 64, 255]),
            classification: Some((i % 10) as i64),
            intensity: Some(i as f64),
            gps_time: Some(1000.0 + i as f64),
            ..SceneVertex::default()
        });
    }
    let (e57, _) = write_e57(&scene);
    let back = read_e57(&e57, "many.e57").unwrap();
    assert_eq!(back.vertices.len(), 5000);
    assert_eq!(back.vertices[4999].pos[0], 2499.5);
    assert_eq!(back.vertices[4999].classification, Some(9));
    assert!(approx(back.vertices[4999].gps_time.unwrap(), 5999.0, 1e-9));
}

#[test]
fn obj_point_cloud_round_trip() {
    let scene = points_scene();
    let output = write_obj(&scene, "pts");
    let text = String::from_utf8_lossy(&output.obj);
    assert!(text.contains("\np 1 2 3 4\n"), "{text}");
    let back = read_obj(&output.obj, "pts.obj", output.mtl.as_deref()).unwrap();
    assert_eq!(back.vertices.len(), 4);
    assert!(back.faces.is_empty());
    assert_eq!(back.vertices[2].pos, [2.0, 3.0, 0.5]);
}

#[test]
fn all_five_formats_from_ply_mesh() {
    let dir = temp_dir("all-formats");
    std::fs::write(dir.join("mesh.ply"), EVERYTHING_MESH_PLY).unwrap();
    std::fs::write(dir.join("texture.png"), PNG_BYTES).unwrap();
    let summary = convert_hub_file(
        &dir.join("mesh.ply"),
        None,
        &hub_options(
            None,
            vec![
                OutFormat::Dxf,
                OutFormat::Obj,
                OutFormat::Glb,
                OutFormat::E57,
                OutFormat::Las,
            ],
        ),
        &mut NullSink,
    )
    .unwrap();
    for expected in [
        "mesh.dxf",
        "mesh.obj",
        "mesh.mtl",
        "mesh.glb",
        "mesh.e57",
        "mesh.las",
        "texture.png",
        "mesh-attributes.csv",
        "scanforge-report.txt",
    ] {
        assert!(
            summary.folder.join(expected).exists(),
            "missing {expected}: {:?}",
            summary.files
        );
    }
    // Each produced file re-inspects cleanly. Mesh formats keep
    // the 4 mesh vertices; E57/LAS carry the surface-sampled
    // points (5 mm default), not the vertices.
    for name in ["mesh.obj", "mesh.glb"] {
        let metadata = inspect_any_file(&summary.folder.join(name)).unwrap();
        assert_eq!(metadata.vertex_count, 4, "{name}");
    }
    assert!(summary.summary.sampled_points > 4);
    for name in ["mesh.e57", "mesh.las"] {
        let metadata = inspect_any_file(&summary.folder.join(name)).unwrap();
        assert_eq!(
            metadata.vertex_count as u64, summary.summary.sampled_points,
            "{name}"
        );
    }
    assert!(
        summary.folder.join("mesh-sampled-attributes.csv").exists(),
        "sampled attributes sidecar: {:?}",
        summary.files
    );
    let report = std::fs::read_to_string(&summary.report).unwrap();
    for label in ["DXF:", "OBJ:", "GLB:", "E57:", "LAS:"] {
        assert!(report.contains(label), "report missing {label}:\n{report}");
    }
}

#[test]
fn glb_input_autocad_package_carries_texture_sidecar() {
    let (glb, _) = write_glb(&mesh_scene());
    let (zip, summary) = convert_hub_bytes(
        &glb,
        "mesh.glb",
        &hub_options(Some(Destination::AutoCad), vec![]),
        &mut NullSink,
    )
    .unwrap();
    assert!(
        summary.files.iter().any(|f| f == "texture.png"),
        "{:?}",
        summary.files
    );
    let text = String::from_utf8_lossy(&zip);
    assert!(text.contains("mesh_scanforge/texture.png"));
    assert!(text.contains("mesh_scanforge/mesh.dxf"));
    assert!(text.contains("mesh_scanforge/mesh.e57"));
}

// ---------------------------------------------------------------------------
// v1.3.0 core format fixes
// ---------------------------------------------------------------------------

/// E57 logical stream (page payloads concatenated, CRCs stripped).
fn e57_logical(e57: &[u8]) -> Vec<u8> {
    let mut logical = Vec::new();
    for page in e57.chunks(1024) {
        logical.extend_from_slice(&page[..1020]);
    }
    logical
}

fn e57_physical_to_logical(physical: usize) -> usize {
    (physical / 1024) * 1020 + (physical % 1024)
}

fn u64_le(bytes: &[u8], at: usize) -> u64 {
    u64::from_le_bytes(bytes[at..at + 8].try_into().unwrap())
}

#[test]
fn e57_spec_packet_forms_alignment_and_index_entries() {
    // Enough points for several data packets.
    let mut scene = Scene {
        source_format: "PLY".to_string(),
        declared_units: Some(Unit::Meter),
        ..Scene::default()
    };
    for i in 0..5000 {
        scene.vertices.push(SceneVertex {
            pos: [i as f64 * 0.5, (i % 50) as f64, (i % 7) as f64],
            color: Some([(i % 256) as u8, 128, 64, 255]),
            classification: Some((i % 10) as i64),
            intensity: Some(i as f64),
            gps_time: Some(1000.0 + i as f64),
            ..SceneVertex::default()
        });
    }
    let (e57, _) = write_e57(&scene);
    let logical = e57_logical(&e57);
    // XML fileOffset attribute locates the binary section.
    let text = String::from_utf8_lossy(&e57).into_owned();
    let section_physical: usize = text
        .split("fileOffset=\"")
        .nth(1)
        .unwrap()
        .split('"')
        .next()
        .unwrap()
        .parse()
        .unwrap();
    let section = e57_physical_to_logical(section_physical);
    assert_eq!(logical[section], 1, "CompressedVector section id");
    let index_physical = u64_le(&logical, section + 24) as usize;
    let index = e57_physical_to_logical(index_physical);
    // Spec index packet: type 0, 16-byte header.
    assert_eq!(logical[index], 0, "index packet type 0");
    let index_len = u16::from_le_bytes([logical[index + 2], logical[index + 3]]) as usize + 1;
    let entry_count = u16::from_le_bytes([logical[index + 4], logical[index + 5]]) as usize;
    assert_eq!(logical[index + 6], 0, "index level 0");
    assert_eq!(index_len, 16 + entry_count * 16, "16-byte header + entries");
    assert!(entry_count >= 2, "several data packets: {entry_count}");
    let mut starts = Vec::new();
    for i in 0..entry_count {
        let at = index + 16 + i * 16;
        let starting_record = u64_le(&logical, at);
        let child_physical = u64_le(&logical, at + 8) as usize;
        starts.push(starting_record);
        // Data packet: type 1, length a multiple of 4 (padded).
        let packet = e57_physical_to_logical(child_physical);
        assert_eq!(logical[packet], 1, "data packet type 1");
        let packet_len =
            u16::from_le_bytes([logical[packet + 2], logical[packet + 3]]) as usize + 1;
        assert_eq!(packet_len % 4, 0, "data packet padded to multiple of 4");
    }
    assert_eq!(starts[0], 0, "first entry starts at record 0");
    assert!(
        starts.windows(2).all(|w| w[1] > w[0]),
        "starting records increase: {starts:?}"
    );
    assert!(
        *starts.last().unwrap() < 5000,
        "last packet starts before the end: {starts:?}"
    );
    // And it all reads back.
    let back = read_e57(&e57, "many.e57").unwrap();
    assert_eq!(back.vertices.len(), 5000);
    assert_eq!(back.vertices[4999].pos[0], 2499.5);
}

/// Hand-built ScanForge v1.2-form E57: little-endian page CRCs,
/// child-element fileOffset/recordCount, unpadded data packet,
/// type-2 index packet with record-count entries, one shared GUID.
/// The reader must keep accepting it.
fn old_form_e57() -> Vec<u8> {
    const PAYLOAD: usize = 1020;
    let physical = |logical: usize| logical + 4 * (logical / PAYLOAD);
    // 3 points, cartesian doubles + colorRed integer (1 byte/pt).
    let xs = [10.0f64, 0.0, 0.0];
    let ys = [0.0f64, 10.0, 0.0];
    let zs = [0.0f64, 0.0, 10.0];
    let mut packet = Vec::new();
    packet.push(1u8);
    packet.push(0u8);
    let packet_len = 6 + 8 + 24 * 3 + 3; // 89, deliberately not a multiple of 4
    packet.extend_from_slice(&((packet_len - 1) as u16).to_le_bytes());
    packet.extend_from_slice(&4u16.to_le_bytes());
    for len in [24u16, 24, 24, 3] {
        packet.extend_from_slice(&len.to_le_bytes());
    }
    for values in [xs, ys, zs] {
        for value in values {
            packet.extend_from_slice(&value.to_le_bytes());
        }
    }
    // colorRed bit-packed 8 bits each: 255, 0, 128.
    packet.extend_from_slice(&[255, 0, 128]);
    assert_eq!(packet.len(), packet_len);

    let section_start = PAYLOAD;
    let data_start = section_start + 32;
    let index_start = data_start + packet.len();
    let index_len = 8 + 16;
    let section_len = 32 + packet.len() + index_len;
    let xml_start = (index_start + index_len).div_ceil(PAYLOAD) * PAYLOAD;
    let xml = format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n\
         <e57Root type=\"Structure\" xmlns=\"http://www.astm.org/COMMIT/E57/2010-e57-v1.0\">\n\
         <formatName type=\"String\"><![CDATA[ASTM E57 3D Imaging Data File]]></formatName>\n\
         <guid type=\"String\"><![CDATA[{{old-guid}}]]></guid>\n\
         <versionMajor type=\"Integer\">1</versionMajor>\n\
         <versionMinor type=\"Integer\">0</versionMinor>\n\
         <data3D type=\"Vector\" allowHeterogeneousChildren=\"1\">\n\
         <vectorChild type=\"Structure\">\n\
         <guid type=\"String\"><![CDATA[{{old-guid}}]]></guid>\n\
         <name type=\"String\"><![CDATA[ScanForge]]></name>\n\
         <description type=\"String\"><![CDATA[units: feet]]></description>\n\
         <points type=\"CompressedVector\">\n\
         <prototype type=\"Structure\">\n\
         <cartesianX type=\"Float\" precision=\"double\"/>\n\
         <cartesianY type=\"Float\" precision=\"double\"/>\n\
         <cartesianZ type=\"Float\" precision=\"double\"/>\n\
         <colorRed type=\"Integer\" minimum=\"0\" maximum=\"255\"/>\n\
         </prototype>\n\
         <codecs type=\"Vector\" allowHeterogeneousChildren=\"1\"/>\n\
         <recordCount type=\"Integer\">3</recordCount>\n\
         <fileOffset type=\"Integer\">{}</fileOffset>\n\
         </points>\n\
         </vectorChild>\n</data3D>\n</e57Root>\n",
        physical(section_start)
    );
    let total_logical = xml_start + xml.len();
    let padded = total_logical.div_ceil(PAYLOAD) * PAYLOAD;
    let mut logical = vec![0u8; padded];
    logical[0..8].copy_from_slice(b"ASTM-E57");
    logical[8..12].copy_from_slice(&1u32.to_le_bytes());
    let file_len = padded + 4 * (padded / PAYLOAD);
    logical[16..24].copy_from_slice(&(file_len as u64).to_le_bytes());
    logical[24..32].copy_from_slice(&(physical(xml_start) as u64).to_le_bytes());
    logical[32..40].copy_from_slice(&(xml.len() as u64).to_le_bytes());
    logical[40..48].copy_from_slice(&1024u64.to_le_bytes());
    logical[section_start] = 1;
    logical[section_start + 8..section_start + 16]
        .copy_from_slice(&(section_len as u64).to_le_bytes());
    logical[section_start + 16..section_start + 24]
        .copy_from_slice(&(physical(data_start) as u64).to_le_bytes());
    logical[section_start + 24..section_start + 32]
        .copy_from_slice(&(physical(index_start) as u64).to_le_bytes());
    logical[data_start..data_start + packet.len()].copy_from_slice(&packet);
    // Old index packet: type 2, 8-byte header, (record count, offset).
    logical[index_start] = 2;
    logical[index_start + 2..index_start + 4]
        .copy_from_slice(&((index_len - 1) as u16).to_le_bytes());
    logical[index_start + 4..index_start + 6].copy_from_slice(&1u16.to_le_bytes());
    logical[index_start + 6] = 0;
    logical[index_start + 8..index_start + 16].copy_from_slice(&3u64.to_le_bytes());
    logical[index_start + 16..index_start + 24]
        .copy_from_slice(&(physical(data_start) as u64).to_le_bytes());
    logical[xml_start..xml_start + xml.len()].copy_from_slice(xml.as_bytes());
    // Old page CRCs: little-endian.
    let mut out = Vec::new();
    for page in logical.chunks(PAYLOAD) {
        out.extend_from_slice(page);
        out.extend_from_slice(&crc32c(page).to_le_bytes());
    }
    out
}

#[test]
fn e57_reader_accepts_old_v12_form() {
    let scene = read_e57(&old_form_e57(), "old.e57").unwrap();
    assert_eq!(scene.vertices.len(), 3);
    assert_eq!(scene.vertices[0].pos, [10.0, 0.0, 0.0]);
    assert_eq!(scene.vertices[1].pos, [0.0, 10.0, 0.0]);
    assert_eq!(scene.declared_units, Some(Unit::Foot), "description units");
}

fn feet_scene() -> Scene {
    let mut scene = Scene {
        source_format: "PLY".to_string(),
        declared_units: Some(Unit::Foot),
        comments: vec!["units: feet".to_string(), "cube".to_string()],
        ..Scene::default()
    };
    for pos in [[0.0, 0.0, 0.0], [10.0, 0.0, 0.0], [10.0, 10.0, 10.0]] {
        scene.vertices.push(SceneVertex {
            pos,
            color: Some([255, 0, 0, 255]),
            ..SceneVertex::default()
        });
    }
    scene.faces.push(SceneFace {
        indices: vec![0, 1, 2],
        ..SceneFace::default()
    });
    scene
}

#[test]
fn e57_and_glb_scale_known_units_to_true_meters() {
    let scene = feet_scene();
    let (e57, notes) = write_e57(&scene);
    assert!(
        notes
            .iter()
            .any(|n| n.contains("E57 coordinates scaled from feet to true meters (x0.3048)")),
        "{notes:?}"
    );
    let back = read_e57(&e57, "cube.e57").unwrap();
    assert!(
        approx(back.vertices[1].pos[0], 3.048, 1e-12),
        "10 ft = 3.048 m"
    );
    assert!(approx(back.vertices[2].pos[2], 3.048, 1e-12));
    assert_eq!(back.declared_units, Some(Unit::Meter));
    let text = String::from_utf8_lossy(&e57);
    assert!(text.contains("units: meters"), "{text}");
    assert!(!text.contains("units: feet"), "stale units comment dropped");

    let (glb, notes) = write_glb(&scene);
    assert!(
        notes
            .iter()
            .any(|n| n.contains("GLB coordinates scaled from feet to true meters (x0.3048)")),
        "{notes:?}"
    );
    let back = read_glb(&glb, "cube.glb").unwrap();
    assert!(
        approx(back.vertices[1].pos[0], 3.048, 1e-6),
        "10 ft = 3.048 m"
    );
    assert_eq!(back.declared_units, Some(Unit::Meter));

    // Unknown units: unchanged coordinates plus a warning.
    let mut unknown = feet_scene();
    unknown.declared_units = None;
    unknown.comments.clear();
    let (e57, notes) = write_e57(&unknown);
    assert!(
        notes
            .iter()
            .any(|n| n.contains("warning: units were not declared")),
        "{notes:?}"
    );
    let back = read_e57(&e57, "unknown.e57").unwrap();
    assert_eq!(back.vertices[1].pos[0], 10.0, "unchanged when unknown");
    let (_glb, notes) = write_glb(&unknown);
    assert!(
        notes
            .iter()
            .any(|n| n.contains("warning: units were not declared")),
        "{notes:?}"
    );
}

#[test]
fn hub_report_states_meters_scaling_and_las_units() {
    let mut options = hub_options(
        None,
        vec![
            OutFormat::Obj,
            OutFormat::Glb,
            OutFormat::E57,
            OutFormat::Las,
        ],
    );
    options.convert.units = Units::parse("ft").unwrap();
    // POINTS_PLY is meters; declare feet label-only so every output
    // starts from feet coordinates.
    let (zip, summary) =
        convert_hub_bytes(POINTS_PLY.as_bytes(), "pts.ply", &options, &mut NullSink).unwrap();
    let notes = summary.summary.notes.join("\n");
    assert!(
        notes.contains("E57 coordinates scaled from feet to true meters"),
        "{notes}"
    );
    assert!(
        notes.contains("GLB coordinates scaled from feet to true meters"),
        "{notes}"
    );
    assert!(notes.contains("LAS coordinates are in feet"), "{notes}");
    let text = String::from_utf8_lossy(&zip);
    assert!(text.contains("# units: feet"), "OBJ keeps feet");
    assert!(text.contains("E57 coordinates scaled"), "report in zip");
}

#[test]
fn las_units_declared_via_geokey_round_trip_all_units() {
    for unit in Unit::ALL {
        let mut scene = points_scene();
        scene.crs = None; // units declared even with no CRS
        let (las, _notes) = write_las(&scene, Some(unit));
        // GeoKeyDirectory VLR present.
        assert!(
            String::from_utf8_lossy(&las).contains("LASF_Projection"),
            "{unit:?} GeoKey VLR"
        );
        let back = read_las(&las, "pts.las").unwrap();
        assert_eq!(back.declared_units, Some(unit), "{unit:?} round trip");
        let metadata = inspect_any_bytes(&las, "pts.las").unwrap();
        assert_eq!(metadata.declared_units, Some(unit), "{unit:?} inspect");
    }
    // With an EPSG CRS, both CRS and units survive.
    let scene = points_scene();
    let (las, notes) = write_las(&scene, Some(Unit::Foot));
    assert!(
        notes
            .iter()
            .any(|n| n.contains("LAS coordinates are in feet")),
        "{notes:?}"
    );
    let back = read_las(&las, "pts.las").unwrap();
    assert_eq!(back.crs.as_deref(), Some("EPSG:32616"));
    assert_eq!(back.declared_units, Some(Unit::Foot));
    // WKT CRS + inches (user-defined unit size): both survive.
    let mut scene = points_scene();
    scene.crs = Some(
        "PROJCRS[\"x\",BASEGEOGCRS[\"y\"],CONVERSION[\"z\"],CS[Cartesian,2],\
         AXIS[\"x\",east],AXIS[\"y\",north],LENGTHUNIT[\"inch\",0.0254]]"
            .to_string(),
    );
    let (las, _) = write_las(&scene, Some(Unit::Inch));
    let back = read_las(&las, "pts.las").unwrap();
    assert_eq!(back.declared_units, Some(Unit::Inch));
    assert!(back.crs.as_deref().unwrap_or("").contains("PROJCRS"));
    // Unknown units: no declaration, warning note.
    let mut scene = points_scene();
    scene.crs = None;
    scene.declared_units = None;
    let (las, notes) = write_las(&scene, None);
    assert!(
        notes.iter().any(|n| n.contains("no linear-units GeoKey")),
        "{notes:?}"
    );
    let back = read_las(&las, "pts.las").unwrap();
    assert_eq!(back.declared_units, None);
}

#[test]
fn obj_synthesizes_mtl_materials_from_vertex_colors() {
    // Two uniform-color faces, no materials: exact synthesized MTL.
    let mut scene = Scene {
        source_format: "PLY".to_string(),
        declared_units: Some(Unit::Meter),
        ..Scene::default()
    };
    let colors = [[255, 0, 0, 255], [0, 0, 255, 255]];
    for (face, color) in colors.iter().enumerate() {
        let base = scene.vertices.len() as u32;
        for corner in 0..3 {
            scene.vertices.push(SceneVertex {
                pos: [face as f64 + corner as f64, corner as f64, 0.0],
                color: Some(*color),
                ..SceneVertex::default()
            });
        }
        scene.faces.push(SceneFace {
            indices: vec![base, base + 1, base + 2],
            ..SceneFace::default()
        });
    }
    let output = write_obj(&scene, "mesh");
    assert_eq!(output.mtl_name.as_deref(), Some("mesh.mtl"));
    let obj_text = String::from_utf8_lossy(&output.obj);
    assert!(obj_text.contains("mtllib mesh.mtl"), "{obj_text}");
    assert!(
        obj_text.contains("usemtl scanforge_color_ff0000"),
        "{obj_text}"
    );
    assert!(
        obj_text.contains("usemtl scanforge_color_0000ff"),
        "{obj_text}"
    );
    // Vertex colors stay in the v lines.
    assert!(obj_text.contains("v 0 0 0 1 0 0"), "{obj_text}");
    let mtl_text = String::from_utf8_lossy(output.mtl.as_ref().unwrap());
    assert_eq!(mtl_text.matches("newmtl ").count(), 2, "{mtl_text}");
    assert!(mtl_text.contains("Kd 1 0 0"), "{mtl_text}");
    assert!(mtl_text.contains("Kd 0 0 1"), "{mtl_text}");
    assert!(
        output
            .notes
            .iter()
            .any(|n| n.contains("synthesized 2 MTL materials") && n.contains("exact")),
        "{:?}",
        output.notes
    );
    let back = read_obj(&output.obj, "mesh.obj", output.mtl.as_deref()).unwrap();
    assert_eq!(back.materials.len(), 2);
    assert_eq!(
        back.faces[0].material.as_deref(),
        Some("scanforge_color_ff0000")
    );

    // Existing material/texture preserved, nothing synthesized.
    let output = write_obj(&mesh_scene(), "mesh");
    let mtl_text = String::from_utf8_lossy(output.mtl.as_ref().unwrap());
    assert_eq!(mtl_text.matches("newmtl ").count(), 1, "{mtl_text}");
    assert!(mtl_text.contains("newmtl wall"), "{mtl_text}");
    assert!(mtl_text.contains("map_Kd texture.png"), "{mtl_text}");
    assert!(output.notes.is_empty(), "{:?}", output.notes);

    // Face color (no vertex color) also synthesizes.
    let mut scene = feet_scene();
    for vertex in &mut scene.vertices {
        vertex.color = None;
    }
    scene.faces[0].color = Some([0, 128, 0, 255]);
    let output = write_obj(&scene, "mesh");
    let mtl_text = String::from_utf8_lossy(output.mtl.as_ref().unwrap());
    assert!(mtl_text.contains("scanforge_color_008000"), "{mtl_text}");
}

#[test]
fn obj_synthesized_materials_capped_with_quantization() {
    // 300 distinct uniform face colors exceed the 256 cap.
    let mut scene = Scene {
        source_format: "PLY".to_string(),
        declared_units: Some(Unit::Meter),
        ..Scene::default()
    };
    for i in 0..300u32 {
        let color = [
            (i % 256) as u8,
            (i / 256 * 200) as u8,
            ((i * 37) % 256) as u8,
            255,
        ];
        let base = scene.vertices.len() as u32;
        for corner in 0..3 {
            scene.vertices.push(SceneVertex {
                pos: [i as f64, corner as f64, 0.0],
                color: Some(color),
                ..SceneVertex::default()
            });
        }
        scene.faces.push(SceneFace {
            indices: vec![base, base + 1, base + 2],
            ..SceneFace::default()
        });
    }
    let output = write_obj(&scene, "mesh");
    let mtl_text = String::from_utf8_lossy(output.mtl.as_ref().unwrap());
    let count = mtl_text.matches("newmtl ").count();
    assert!(count <= 256, "material cap: {count}");
    assert!(
        output
            .notes
            .iter()
            .any(|n| n.contains("quantized") && n.contains("bits per channel")),
        "{:?}",
        output.notes
    );
    let back = read_obj(&output.obj, "mesh.obj", output.mtl.as_deref()).unwrap();
    assert_eq!(back.faces.len(), 300);
    assert!(back.faces.iter().all(|f| f.material.is_some()));
}

#[test]
fn points_to_3dsmax_package_is_glb_plus_las() {
    let (zip, summary) = convert_hub_bytes(
        POINTS_PLY.as_bytes(),
        "pts.ply",
        &hub_options(Some(Destination::Max3ds), vec![]),
        &mut NullSink,
    )
    .unwrap();
    assert_eq!(summary.formats, vec![OutFormat::Glb, OutFormat::Las]);
    assert!(
        summary.files.iter().any(|f| f == "pts.glb"),
        "{:?}",
        summary.files
    );
    assert!(
        summary.files.iter().any(|f| f == "pts.las"),
        "{:?}",
        summary.files
    );
    assert!(
        !summary.files.iter().any(|f| f.ends_with(".obj")),
        "{:?}",
        summary.files
    );
    assert!(
        summary
            .summary
            .notes
            .iter()
            .any(|n| n.contains("OBJ is mesh-only") && n.contains("LAS included")),
        "{:?}",
        summary.summary.notes
    );
    let text = String::from_utf8_lossy(&zip);
    assert!(text.contains("GLB + LAS"), "report package line");
    assert!(text.contains("pts_scanforge/pts.las"), "zip entries");

    // Explicit OBJ for points is honored but warned about.
    let (_zip, summary) = convert_hub_bytes(
        POINTS_PLY.as_bytes(),
        "pts.ply",
        &hub_options(None, vec![OutFormat::Obj]),
        &mut NullSink,
    )
    .unwrap();
    assert!(summary.files.iter().any(|f| f == "pts.obj"));
    assert!(
        summary
            .summary
            .notes
            .iter()
            .any(|n| n.contains("OBJ was requested for a point cloud")),
        "{:?}",
        summary.summary.notes
    );
}

// --- Item #8: surface-sampling integration (hub) -------------------------

#[test]
fn sample_spacing_parsing() {
    assert_eq!(SampleSpacing::parse("").unwrap(), SampleSpacing::Default);
    assert_eq!(
        SampleSpacing::parse("default").unwrap().spacing_m(),
        Some(0.005)
    );
    assert_eq!(SampleSpacing::parse("off").unwrap(), SampleSpacing::Off);
    assert_eq!(
        SampleSpacing::parse("5mm").unwrap().spacing_m(),
        Some(0.005)
    );
    assert_eq!(SampleSpacing::parse("50").unwrap().spacing_m(), Some(0.05));
    assert_eq!(SampleSpacing::parse("1cm").unwrap().spacing_m(), Some(0.01));
    assert_eq!(
        SampleSpacing::parse("0.005m").unwrap().spacing_m(),
        Some(0.005)
    );
    let inch = SampleSpacing::parse("0.25in").unwrap().spacing_m().unwrap();
    assert!(approx(inch, 0.00635, 1e-12), "{inch}");
    let foot = SampleSpacing::parse("0.1ft").unwrap().spacing_m().unwrap();
    assert!(approx(foot, 0.03048, 1e-12), "{foot}");
    // Bare 0.005 means 0.005 mm: below the floor, error explains.
    let err = SampleSpacing::parse("0.005").unwrap_err();
    assert!(err.message.contains("bare number means"), "{}", err.message);
    assert!(SampleSpacing::parse("banana").is_err());
    assert!(SampleSpacing::parse("-5mm").is_err());
}

#[test]
fn mesh_to_point_formats_surface_samples_by_default() {
    // Explicit 50 mm on the 2x3 m quad: ~2,800 points, far above
    // the 4 mesh vertices, in both E57 and LAS, with report lines.
    let mut options = hub_options(Some(Destination::ReCap), vec![]);
    options.sample_spacing = SampleSpacing::parse("50mm").unwrap();
    let dir = temp_dir("sample-recap");
    std::fs::write(dir.join("mesh.ply"), EVERYTHING_MESH_PLY).unwrap();
    let summary = convert_hub_file(&dir.join("mesh.ply"), None, &options, &mut NullSink).unwrap();
    assert!(
        summary.summary.sampled_points > 1_000,
        "sampled {}",
        summary.summary.sampled_points
    );
    assert_eq!(summary.summary.points_out, summary.summary.sampled_points);
    assert_eq!(summary.summary.sample_spacing_m, Some(0.05));
    assert!(
        summary.summary.notes.iter().any(|n| n
            .contains("surface sampling: mesh sampled at 50 mm spacing")
            && n.contains("estimated point-format size")),
        "{:?}",
        summary.summary.notes
    );
    let las = read_las(
        &std::fs::read(summary.folder.join("mesh.las")).unwrap(),
        "mesh.las",
    )
    .unwrap();
    assert_eq!(las.vertices.len() as u64, summary.summary.sampled_points);
    // Sampled points carry color (vertex/face interpolation).
    assert!(las.has_vertex_color());
    let e57 = read_e57(
        &std::fs::read(summary.folder.join("mesh.e57")).unwrap(),
        "mesh.e57",
    )
    .unwrap();
    assert_eq!(e57.vertices.len() as u64, summary.summary.sampled_points);
    let report = std::fs::read_to_string(&summary.report).unwrap();
    assert!(
        report.contains("Surface sampling: 50 mm spacing"),
        "{report}"
    );
    assert!(report.contains("surface-sampled at 50 mm"), "{report}");

    // Default spacing (5 mm) on a 0.1 m plane: hundreds of points.
    const TINY: &str = "ply\nformat ascii 1.0\ncomment units: meters\n\
        element vertex 4\nproperty float x\nproperty float y\nproperty float z\n\
        property uchar red\nproperty uchar green\nproperty uchar blue\n\
        element face 2\nproperty list uchar int vertex_indices\nend_header\n\
        0 0 0 255 0 0\n0.1 0 0 0 255 0\n0.1 0.1 0 0 0 255\n0 0.1 0 255 255 0\n\
        3 0 1 2\n3 0 2 3\n";
    let (_zip, summary) = convert_hub_bytes(
        TINY.as_bytes(),
        "tiny.ply",
        &hub_options(Some(Destination::ReCap), vec![]),
        &mut NullSink,
    )
    .unwrap();
    assert_eq!(summary.summary.sample_spacing_m, Some(0.005));
    assert!(
        summary.summary.sampled_points > 100,
        "default 5mm sampled {}",
        summary.summary.sampled_points
    );

    // Off: vertices only, stated plainly.
    let mut options = hub_options(Some(Destination::ReCap), vec![]);
    options.sample_spacing = SampleSpacing::Off;
    let (_zip, summary) = convert_hub_bytes(
        EVERYTHING_MESH_PLY.as_bytes(),
        "mesh.ply",
        &options,
        &mut NullSink,
    )
    .unwrap();
    assert_eq!(summary.summary.sampled_points, 0);
    assert_eq!(summary.summary.points_out, 4);
    assert!(
        summary
            .summary
            .notes
            .iter()
            .any(|n| n.contains("surface sampling is off")),
        "{:?}",
        summary.summary.notes
    );

    // Point-cloud input is never resampled.
    let (_zip, summary) = convert_hub_bytes(
        POINTS_PLY.as_bytes(),
        "pts.ply",
        &hub_options(Some(Destination::ReCap), vec![]),
        &mut NullSink,
    )
    .unwrap();
    assert_eq!(summary.summary.sampled_points, 0);
    assert_eq!(summary.summary.points_out, 4);
}

#[test]
fn sampling_spacing_is_physical_and_reduce_applies_after() {
    // 1x1 ft plane, label-only feet, 50 mm spacing: physical area
    // 0.0929 m2 -> ~43 points (not the ~462 a feet-as-meters bug
    // would give). LAS bounds stay in feet; E57 bounds are meters.
    const FEET_PLANE: &str = "ply\nformat ascii 1.0\ncomment units: feet\n\
        element vertex 4\nproperty float x\nproperty float y\nproperty float z\n\
        element face 2\nproperty list uchar int vertex_indices\nend_header\n\
        0 0 0\n1 0 0\n1 1 0\n0 1 0\n3 0 1 2\n3 0 2 3\n";
    let mut options = hub_options(Some(Destination::ReCap), vec![]);
    options.convert.units = Units::parse("ft").unwrap();
    options.sample_spacing = SampleSpacing::parse("50mm").unwrap();
    let dir = temp_dir("sample-feet");
    std::fs::write(dir.join("plane.ply"), FEET_PLANE).unwrap();
    let summary = convert_hub_file(&dir.join("plane.ply"), None, &options, &mut NullSink).unwrap();
    assert!(
        (20..=80).contains(&summary.summary.sampled_points),
        "feet-plane sampled {}",
        summary.summary.sampled_points
    );
    let las = read_las(
        &std::fs::read(summary.folder.join("plane.las")).unwrap(),
        "plane.las",
    )
    .unwrap();
    let las_dims = las.dims().unwrap();
    // Sampled points sit inside the faces, inset from the edges.
    assert!(approx(las_dims[0], 1.0, 0.2), "LAS feet dims {las_dims:?}");
    assert_eq!(las.declared_units, Some(Unit::Foot));
    let e57 = read_e57(
        &std::fs::read(summary.folder.join("plane.e57")).unwrap(),
        "plane.e57",
    )
    .unwrap();
    let e57_dims = e57.dims().unwrap();
    assert!(
        approx(e57_dims[0], 0.3048, 0.06),
        "E57 meter dims {e57_dims:?}"
    );

    // --reduce count above the face count but below the sampled
    // count: applies after sampling, no too-large error.
    let mut options = hub_options(Some(Destination::ReCap), vec![]);
    options.sample_spacing = SampleSpacing::parse("50mm").unwrap();
    options.convert.reduce = Some(Reduce::Count(500));
    let (_zip, summary) = convert_hub_bytes(
        EVERYTHING_MESH_PLY.as_bytes(),
        "mesh.ply",
        &options,
        &mut NullSink,
    )
    .unwrap();
    assert_eq!(summary.summary.sampled_points, 500);
    assert_eq!(summary.summary.points_out, 500);
    assert!(
        summary
            .summary
            .notes
            .iter()
            .any(|n| n.contains("reduced sampled point cloud")),
        "{:?}",
        summary.summary.notes
    );

    // Absurd spacing refuses at the cap with the remedy named.
    let mut options = hub_options(Some(Destination::ReCap), vec![]);
    options.sample_spacing = SampleSpacing::parse("0.1mm").unwrap();
    let err = convert_hub_bytes(
        EVERYTHING_MESH_PLY.as_bytes(),
        "mesh.ply",
        &options,
        &mut NullSink,
    )
    .unwrap_err();
    assert!(err.message.contains("point cap"), "{}", err.message);
    assert!(err.message.contains("--sample-spacing"), "{}", err.message);
}
