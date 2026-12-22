//! Item #5 (LAZ input) + thorough all-input matrix tests (Wade:
//! "thorough tests ... for all possible input options").
//!
//! Every input format (PLY mesh, PLY points, OBJ+MTL+texture,
//! E57, LAS, LAZ, GLB) × every destination package (AutoCAD,
//! ReCap, 3ds Max) + explicit format lists, asserting job-folder
//! contents, report accuracy, metadata, and data retention.
//! LAZ: exact round-trip vs LAS, streaming/memory proof on a
//! large generated cloud, malformed-input formatted errors.

use std::io::Cursor;
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};

use scanforge_core::e57::write_e57;
use scanforge_core::glb::write_glb;
use scanforge_core::hub::{convert_hub_bytes, Destination, HubOptions, OutFormat, SampleSpacing};
use scanforge_core::inspect::{inspect_any_bytes, inspect_any_file};
use scanforge_core::las::{for_each_las_record, read_las, write_las};
use scanforge_core::model::{Material, Scene, SceneFace, SceneVertex, Texture};
use scanforge_core::obj::write_obj;
use scanforge_core::{ConvertOptions, Mode, NullSink, Unit, Units};

static COUNTER: AtomicUsize = AtomicUsize::new(0);

fn temp_dir(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "scanforge-matrix-{}-{}-{}",
        std::process::id(),
        name,
        COUNTER.fetch_add(1, Ordering::SeqCst)
    ));
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn hub(destination: Option<Destination>, formats: Vec<OutFormat>) -> HubOptions {
    HubOptions {
        destination,
        formats,
        convert: ConvertOptions {
            mode: Mode::Auto,
            units: Units::parse("m").unwrap(),
            reduce: None,
            restart: false,
        },
        // Test spacing: the matrix mesh is house-sized, so the
        // 5 mm default would sample ~5M points per conversion.
        // Sampling itself is covered in stage_b/sampling tests.
        sample_spacing: SampleSpacing::parse("250mm").unwrap(),
    }
}

const PNG_BYTES: &[u8] = b"\x89PNG\r\n\x1a\nfake-png-payload-for-scanforge-tests";

fn scene(mesh: bool) -> Scene {
    let mut scene = Scene {
        source_format: "PLY".to_string(),
        declared_units: Some(Unit::Meter),
        crs: Some("EPSG:32616".to_string()),
        texture_name: Some("texture.png".to_string()),
        materials: vec![Material {
            name: "wall".to_string(),
            diffuse: Some([0.8, 0.2, 0.1, 1.0]),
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
        [12.0, 0.0, 0.0],
        [12.0, 8.0, 5.8],
        [0.0, 8.0, 5.8],
        [6.0, 4.0, 2.9],
    ];
    for (i, pos) in positions.iter().enumerate() {
        scene.vertices.push(SceneVertex {
            pos: *pos,
            color: Some([200 - i as u8 * 30, 50 + i as u8 * 40, 90, 255]),
            normal: Some([0.0, 0.0, 1.0]),
            uv: Some([i as f64 * 0.2, 1.0 - i as f64 * 0.2]),
            classification: Some(2 + i as i64),
            intensity: Some(100.0 + i as f64),
            gps_time: Some(500_000.0 + i as f64),
            scalars: vec![("confidence".to_string(), 0.9)],
        });
    }
    if mesh {
        scene.faces.push(SceneFace {
            indices: vec![0, 1, 4],
            material: Some("wall".to_string()),
            classification: Some(6),
            ..SceneFace::default()
        });
        scene.faces.push(SceneFace {
            indices: vec![1, 2, 4],
            material: Some("wall".to_string()),
            classification: Some(6),
            ..SceneFace::default()
        });
        scene.faces.push(SceneFace {
            indices: vec![2, 3, 4],
            material: Some("wall".to_string()),
            classification: Some(6),
            ..SceneFace::default()
        });
        scene.faces.push(SceneFace {
            indices: vec![3, 0, 4],
            material: Some("wall".to_string()),
            classification: Some(6),
            ..SceneFace::default()
        });
    }
    scene
}

const MESH_PLY: &str = "ply\nformat ascii 1.0\ncomment units: meters\n\
element vertex 5\nproperty float x\nproperty float y\nproperty float z\n\
property uchar red\nproperty uchar green\nproperty uchar blue\n\
property float nx\nproperty float ny\nproperty float nz\n\
property float s\nproperty float t\nproperty int classification\n\
element face 2\nproperty list uchar int vertex_indices\nend_header\n\
0 0 0 200 50 90 0 0 1 0 1 2\n12 0 0 170 90 90 0 0 1 0.2 0.8 3\n\
12 8 5.8 140 130 90 0 0 1 0.4 0.6 4\n0 8 5.8 110 170 90 0 0 1 0.6 0.4 5\n\
6 4 2.9 80 210 90 0 0 1 0.8 0.2 6\n3 0 1 2\n3 0 2 3\n";

const POINTS_PLY: &str = "ply\nformat ascii 1.0\ncomment units: meters\n\
element vertex 5\nproperty float x\nproperty float y\nproperty float z\n\
property uchar red\nproperty uchar green\nproperty uchar blue\n\
property int classification\nproperty float intensity\nproperty double gps_time\nend_header\n\
0 0 0 200 50 90 2 100 500000\n12 0 0 170 90 90 3 101 500001\n\
12 8 5.8 140 130 90 4 102 500002\n0 8 5.8 110 170 90 5 103 500003\n\
6 4 2.9 80 210 90 6 104 500004\n";

/// Compress LAS bytes (format 6/7, as write_las produces) into a
/// LAZ file: LASzip VLR inserted, format bit 7 set, records
/// LASzip-compressed. Test-only use of the laz crate compressor.
/// The standalone compression leaves the chunk-table offset
/// relative to point-data start; laz_round_trip_is_exact_vs_las
/// also patches it to the file-absolute form laspy writes.
fn las_to_laz(las: &[u8]) -> Vec<u8> {
    let header_size = u16::from_le_bytes([las[94], las[95]]) as usize;
    let offset = u32::from_le_bytes([las[96], las[97], las[98], las[99]]) as usize;
    let vlr_count = u32::from_le_bytes([las[100], las[101], las[102], las[103]]);
    let format = las[104] & 0x3F;
    let record_len = u16::from_le_bytes([las[105], las[106]]) as usize;
    let count = u64::from_le_bytes(las[247..255].try_into().unwrap()) as usize;
    let mut builder = laz::LazItemRecordBuilder::new();
    let builder = builder.add_item(laz::LazItemType::Point14);
    let builder = if format == 7 {
        builder.add_item(laz::LazItemType::RGB14)
    } else {
        builder
    };
    let items = builder.build();
    let vlr = laz::LazVlrBuilder::new(items)
        .with_fixed_chunk_size(50_000)
        .build();
    let mut vlr_data = Vec::new();
    vlr.write_to(&mut vlr_data).unwrap();
    let mut vlr_rec = vec![0u8; 54];
    vlr_rec[2..16].copy_from_slice(b"laszip encoded");
    vlr_rec[18..20].copy_from_slice(&22204u16.to_le_bytes());
    vlr_rec[20..22].copy_from_slice(&(vlr_data.len() as u16).to_le_bytes());
    vlr_rec.extend_from_slice(&vlr_data);

    let mut out = las[..offset].to_vec();
    out[104] |= 0x80;
    out[96..100].copy_from_slice(&((offset + vlr_rec.len()) as u32).to_le_bytes());
    out[100..104].copy_from_slice(&(vlr_count + 1).to_le_bytes());
    let _ = header_size;
    out.extend_from_slice(&vlr_rec);
    let mut compressed = Cursor::new(Vec::new());
    let mut comp = laz::LasZipCompressor::new(&mut compressed, vlr).unwrap();
    for i in 0..count {
        comp.compress_one(&las[offset + i * record_len..offset + (i + 1) * record_len])
            .unwrap();
    }
    comp.done().unwrap();
    drop(comp);
    out.extend_from_slice(&compressed.into_inner());
    out
}

fn all_inputs() -> Vec<(&'static str, Vec<u8>, bool)> {
    // (label, bytes, is_mesh)
    let mesh = scene(true);
    let points = scene(false);
    let obj = write_obj(&mesh, "house").obj;
    let (e57, _notes) = write_e57(&points);
    let (las, _notes) = write_las(&points, Some(Unit::Meter));
    let laz = las_to_laz(&las);
    let (glb, _notes) = write_glb(&mesh);
    vec![
        ("house.ply", MESH_PLY.as_bytes().to_vec(), true),
        ("cloud.ply", POINTS_PLY.as_bytes().to_vec(), false),
        ("house.obj", obj, true),
        ("cloud.e57", e57, false),
        ("cloud.las", las, false),
        ("cloud.laz", laz, false),
        ("house.glb", glb, true),
    ]
}

#[test]
fn every_input_every_destination_package() {
    for (label, bytes, is_mesh) in all_inputs() {
        // Metadata line: kind, counts, dims, lighting stated.
        let metadata = inspect_any_bytes(&bytes, label)
            .unwrap_or_else(|e| panic!("inspect {label}: {}", e.message));
        assert_eq!(metadata.is_mesh, is_mesh, "{label}");
        assert_eq!(metadata.vertex_count, 5, "{label}");
        let line = metadata.describe();
        assert!(line.contains("12"), "{label} metadata: {line}");
        assert!(line.contains("lighting"), "{label} metadata: {line}");

        for destination in [
            Destination::AutoCad,
            Destination::ReCap,
            Destination::Max3ds,
        ] {
            let (zip, summary) = convert_hub_bytes(
                &bytes,
                label,
                &hub(Some(destination), vec![]),
                &mut NullSink,
            )
            .unwrap_or_else(|e| panic!("{label} -> {}: {}", destination.label(), e.message));
            assert!(!zip.is_empty(), "{label} zip empty");
            let files = &summary.files;
            assert!(
                files.iter().any(|f| f.ends_with("scanforge-report.txt")),
                "{label} -> {}: no report in {files:?}",
                destination.label()
            );
            let expected_ext = match destination {
                Destination::AutoCad => ".dxf",
                Destination::ReCap => ".e57",
                Destination::Max3ds => ".glb",
            };
            assert!(
                files.iter().any(|f| f.ends_with(expected_ext)),
                "{label} -> {}: missing {expected_ext} in {files:?}",
                destination.label()
            );
            if destination == Destination::ReCap {
                assert!(
                    files.iter().any(|f| f.ends_with(".las")),
                    "{label} recap las"
                );
            }
            if destination == Destination::Max3ds {
                if is_mesh {
                    assert!(files.iter().any(|f| f.ends_with(".obj")), "{label} max obj");
                } else {
                    // Points: OBJ dropped (mesh-only), LAS instead.
                    assert!(files.iter().any(|f| f.ends_with(".las")), "{label} max las");
                    assert!(
                        !files.iter().any(|f| f.ends_with(".obj")),
                        "{label} max points must not include obj: {files:?}"
                    );
                }
            }
        }

        // Explicit format list: all five outputs at once.
        let (_zip, summary) = convert_hub_bytes(
            &bytes,
            label,
            &hub(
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
        .unwrap_or_else(|e| panic!("{label} explicit formats: {}", e.message));
        for ext in [
            ".dxf",
            ".obj",
            ".glb",
            ".e57",
            ".las",
            "scanforge-report.txt",
        ] {
            assert!(
                summary.files.iter().any(|f| f.ends_with(ext)),
                "{label} explicit: missing {ext} in {:?}",
                summary.files
            );
        }
    }
}

#[test]
fn laz_round_trip_is_exact_vs_las() {
    let points = scene(false);
    let (las, _) = write_las(&points, Some(Unit::Meter));
    let laz = las_to_laz(&las);
    let from_las = read_las(&las, "cloud.las").unwrap();
    let from_laz = read_las(&laz, "cloud.laz").unwrap();
    assert_eq!(from_laz.source_format, "LAZ");
    assert_eq!(from_laz.vertices.len(), from_las.vertices.len());
    for (a, b) in from_las.vertices.iter().zip(from_laz.vertices.iter()) {
        assert_eq!(a.pos, b.pos);
        assert_eq!(a.color, b.color);
        assert_eq!(a.classification, b.classification);
        assert_eq!(a.intensity, b.intensity);
        assert_eq!(a.gps_time, b.gps_time);
    }
    // Absolute chunk-table offset (the laspy/lazrs form, measured
    // from file start) reads identically to the relative form
    // las_to_laz produces (measured from point-data start).
    let point_offset = u32::from_le_bytes(laz[96..100].try_into().unwrap()) as usize;
    let mut absolute = laz.clone();
    let stored = u64::from_le_bytes(absolute[point_offset..point_offset + 8].try_into().unwrap());
    absolute[point_offset..point_offset + 8]
        .copy_from_slice(&(stored + point_offset as u64).to_le_bytes());
    let from_absolute = read_las(&absolute, "cloud.laz").unwrap();
    assert_eq!(from_absolute.vertices.len(), from_las.vertices.len());
    for (a, b) in from_las.vertices.iter().zip(from_absolute.vertices.iter()) {
        assert_eq!(a.pos, b.pos);
        assert_eq!(a.color, b.color);
    }
    assert_eq!(from_laz.crs, from_las.crs);
    assert_eq!(from_laz.declared_units, from_las.declared_units);
    assert_eq!(from_laz.declared_units, Some(Unit::Meter));
    // LASzip VLR under a .las name is detected too.
    let renamed = read_las(&laz, "cloud.las").unwrap();
    assert_eq!(renamed.vertices.len(), 5);
    // Metadata identical apart from format label/notes.
    let meta = inspect_any_bytes(&laz, "cloud.laz").unwrap();
    assert_eq!(meta.format, "LAZ");
    assert!(meta.describe().contains("classification"));
}

#[test]
fn laz_fixture_file_matches_las_twin() {
    let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../examples/test-files");
    let las_meta = inspect_any_file(&dir.join("test-house-points-meters.las")).unwrap();
    let laz_meta = inspect_any_file(&dir.join("test-house-points-meters.laz")).unwrap();
    assert_eq!(laz_meta.format, "LAZ");
    assert_eq!(laz_meta.vertex_count, las_meta.vertex_count);
    assert_eq!(laz_meta.dims, las_meta.dims);
    assert_eq!(laz_meta.describe(), las_meta.describe());
}

#[test]
fn laz_streaming_large_cloud_bounded_memory() {
    // 600k points: decompression must stream one record at a time
    // (peak buffer == one 36-byte record), never whole-file.
    let mut points = Scene::default();
    for i in 0..600_000u32 {
        points.vertices.push(SceneVertex {
            pos: [
                (i % 1000) as f64 * 0.01,
                (i / 1000 % 600) as f64 * 0.01,
                (i % 97) as f64 * 0.05,
            ],
            color: Some([200, 100, 50, 255]),
            classification: Some(2),
            intensity: Some(42.0),
            gps_time: Some(500_000.0 + i as f64 * 0.001),
            ..SceneVertex::default()
        });
    }
    let (las, _) = write_las(&points, Some(Unit::Meter));
    let laz = las_to_laz(&las);
    assert!(
        laz.len() < las.len() / 2,
        "LAZ should compress: {} vs {}",
        laz.len(),
        las.len()
    );

    let mut count = 0u64;
    let mut checksum = 0i64;
    let stats = for_each_las_record(Cursor::new(&laz), "big.laz", &mut |_header, rec| {
        count += 1;
        checksum += i32::from_le_bytes(rec[0..4].try_into().unwrap()) as i64;
        Ok(())
    })
    .unwrap();
    assert_eq!(stats.points, 600_000);
    assert_eq!(count, 600_000);
    assert!(stats.compressed);
    assert_eq!(
        stats.peak_record_buffer_bytes, 36,
        "LAZ peak buffer must be exactly one point record"
    );
    // Checksum matches the uncompressed stream.
    let mut las_checksum = 0i64;
    let las_stats = for_each_las_record(Cursor::new(&las), "big.las", &mut |_h, rec| {
        las_checksum += i32::from_le_bytes(rec[0..4].try_into().unwrap()) as i64;
        Ok(())
    })
    .unwrap();
    assert_eq!(checksum, las_checksum);
    assert!(las_stats.peak_record_buffer_bytes <= 8192 * 36);
}

#[test]
fn malformed_laz_formatted_errors_never_panic() {
    let points = scene(false);
    let (las, _) = write_las(&points, Some(Unit::Meter));
    let laz = las_to_laz(&las);

    // Garbage with .laz name.
    let err = read_las(b"LASF not really laszip", "scan.laz").unwrap_err();
    assert!(err.message.contains("scan.laz"), "{}", err.message);
    // .laz name but no LASzip VLR (plain LAS bytes).
    let err = read_las(&las, "scan.laz").unwrap_err();
    assert!(err.message.contains("LASzip VLR"), "{}", err.message);
    // Truncated compressed stream.
    let truncated = &laz[..laz.len() - 40];
    let err = read_las(truncated, "scan.laz").unwrap_err();
    assert!(
        err.message.contains("LASzip") || err.message.contains("truncated"),
        "{}",
        err.message
    );
    // Corrupted compressed payload (flip bytes mid-stream).
    let mut corrupt = laz.clone();
    let mid = corrupt.len() / 2;
    for b in &mut corrupt[mid..mid + 32] {
        *b ^= 0xFF;
    }
    // Either a formatted error or decoded points that still
    // validate — never a panic.
    match read_las(&corrupt, "scan.laz") {
        Ok(scene) => assert!(scene.vertices.len() <= 5),
        Err(err) => assert!(err.message.contains("scan.laz"), "{}", err.message),
    }
    // Inspect + hub paths surface the same formatted errors.
    assert!(inspect_any_bytes(b"junk", "scan.laz").is_err());
    assert!(convert_hub_bytes(
        b"junk",
        "scan.laz",
        &hub(Some(Destination::ReCap), vec![]),
        &mut NullSink
    )
    .is_err());
}

#[test]
fn every_input_malformed_is_formatted_error() {
    for (label, _bytes, _mesh) in all_inputs() {
        for bad in [&b""[..], b"junk junk junk", b"\x00\x01\x02\x03"] {
            let result = inspect_any_bytes(bad, label);
            assert!(result.is_err(), "{label} accepted garbage");
            let err = result.unwrap_err();
            assert!(!err.message.is_empty(), "{label} empty error");
        }
    }
}

#[test]
fn laz_file_path_streams_from_disk() {
    let dir = temp_dir("lazfile");
    let points = scene(false);
    let (las, _) = write_las(&points, Some(Unit::Meter));
    std::fs::write(dir.join("cloud.laz"), las_to_laz(&las)).unwrap();
    let summary = scanforge_core::hub::convert_hub_file(
        &dir.join("cloud.laz"),
        None,
        &hub(Some(Destination::ReCap), vec![]),
        &mut NullSink,
    )
    .unwrap();
    assert_eq!(summary.folder, dir.join("cloud_scanforge"));
    let report = std::fs::read_to_string(&summary.report).unwrap();
    assert!(report.contains("LAZ"), "{report}");
    assert!(report.contains("bounded-memory"), "{report}");
}
