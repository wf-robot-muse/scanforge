//! Integration tests for the ScanForge engine: real PLY fixtures (ASCII
//! and binary, mesh and point cloud) converted end to end, with the DXF
//! output parsed back and checked structurally — entity counts, units
//! labelling vs. scaling, reduction, resume, and descriptive errors.

use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};

use scanforge_core::{
    convert_bytes, convert_file, inspect_bytes, ConvertOptions, ErrorKind, Mode, NullSink,
    Progress, ProgressSink, Reduce, Unit, Units,
};

static COUNTER: AtomicUsize = AtomicUsize::new(0);

fn temp_dir(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "scanforge-test-{}-{}-{}",
        std::process::id(),
        name,
        COUNTER.fetch_add(1, Ordering::SeqCst)
    ));
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn options(units: &str) -> ConvertOptions {
    ConvertOptions {
        mode: Mode::Auto,
        units: Units::parse(units).unwrap(),
        reduce: None,
        restart: false,
    }
}

/// A tetrahedron mesh, ASCII, with vertex colors and normals (normals
/// must be reported as not-carried, colors preserved).
const TETRA_ASCII: &str = "\
ply
format ascii 1.0
comment test tetrahedron
element vertex 4
property float x
property float y
property float z
property float nx
property float ny
property float nz
property uchar red
property uchar green
property uchar blue
element face 4
property list uchar int vertex_indices
end_header
0 0 0 0 0 1 255 0 0
1 0 0 0 0 1 0 255 0
0 1 0 0 0 1 0 0 255
0 0 1 0 0 1 255 255 0
3 0 2 1
3 0 1 3
3 1 2 3
3 2 0 3
";

/// A point cloud, ASCII, with colors.
fn points_ascii(count: usize) -> String {
    let mut text = format!(
        "ply\nformat ascii 1.0\nelement vertex {count}\nproperty float x\nproperty float y\nproperty float z\nproperty uchar red\nproperty uchar green\nproperty uchar blue\nend_header\n"
    );
    for i in 0..count {
        text += &format!("{}.5 {} {} 10 20 30\n", i, i * 2, i * 3);
    }
    text
}

/// A grid mesh (binary little-endian) with `n`x`n` vertices.
fn grid_mesh_binary(n: usize) -> Vec<u8> {
    let vertices = n * n;
    let faces = (n - 1) * (n - 1) * 2;
    let header = format!(
        "ply\nformat binary_little_endian 1.0\nelement vertex {vertices}\nproperty float x\nproperty float y\nproperty float z\nproperty uchar red\nproperty uchar green\nproperty uchar blue\nelement face {faces}\nproperty list uchar int vertex_indices\nend_header\n"
    );
    let mut bytes = header.into_bytes();
    for y in 0..n {
        for x in 0..n {
            for v in [x as f32, y as f32, ((x + y) % 7) as f32 * 0.1] {
                bytes.extend_from_slice(&v.to_le_bytes());
            }
            bytes.extend_from_slice(&[200, 100, 50]);
        }
    }
    for y in 0..n - 1 {
        for x in 0..n - 1 {
            let a = (y * n + x) as i32;
            let b = a + 1;
            let c = a + n as i32;
            let d = c + 1;
            for tri in [[a, b, c], [b, d, c]] {
                bytes.push(3u8);
                for index in tri {
                    bytes.extend_from_slice(&index.to_le_bytes());
                }
            }
        }
    }
    bytes
}

/// Parse DXF group-code pairs for structural assertions.
fn dxf_pairs(bytes: &[u8]) -> Vec<(i32, String)> {
    let text = String::from_utf8_lossy(bytes);
    let lines: Vec<&str> = text.lines().collect();
    let mut pairs = Vec::new();
    let mut i = 0;
    while i + 1 < lines.len() {
        if let Ok(code) = lines[i].trim().parse::<i32>() {
            pairs.push((code, lines[i + 1].trim().to_string()));
        }
        i += 2;
    }
    pairs
}

fn count_entities(pairs: &[(i32, String)], name: &str) -> usize {
    pairs
        .iter()
        .filter(|(code, value)| *code == 0 && value == name)
        .count()
}

fn insunits(pairs: &[(i32, String)]) -> Option<String> {
    pairs
        .windows(2)
        .find(|w| w[0].1 == "$INSUNITS")
        .map(|w| w[1].1.clone())
}

#[test]
fn mesh_ascii_to_polyface_with_color() {
    let (dxf, summary) = convert_bytes(
        TETRA_ASCII.as_bytes(),
        "tetra.ply",
        &options("m"),
        &mut NullSink,
    )
    .unwrap();
    assert_eq!(summary.mode_used, Mode::Mesh);
    assert_eq!(summary.faces_out, 4);
    assert_eq!(summary.entities_out, 1);
    assert!(summary.colors_preserved);
    // Normals honestly reported as not carried.
    assert!(summary.notes.iter().any(|n| n.contains("normals")));

    let pairs = dxf_pairs(&dxf);
    assert_eq!(count_entities(&pairs, "POLYLINE"), 1);
    assert_eq!(count_entities(&pairs, "SEQEND"), 1);
    // 4 vertex records + 4 face records.
    assert_eq!(count_entities(&pairs, "VERTEX"), 8);
    assert_eq!(insunits(&pairs).as_deref(), Some("6")); // meters
                                                        // True color for red vertex (255,0,0) = 0xFF0000 = 16711680.
    assert!(pairs.iter().any(|(c, v)| *c == 420 && v == "16711680"));
    assert_eq!(pairs.last().unwrap().1, "EOF");
}

#[test]
fn point_cloud_to_point_entities() {
    let ply = points_ascii(100);
    let (dxf, summary) =
        convert_bytes(ply.as_bytes(), "cloud.ply", &options("ft"), &mut NullSink).unwrap();
    assert_eq!(summary.mode_used, Mode::Point);
    assert_eq!(summary.points_out, 100);
    let pairs = dxf_pairs(&dxf);
    assert_eq!(count_entities(&pairs, "POINT"), 100);
    assert_eq!(insunits(&pairs).as_deref(), Some("2")); // feet
}

#[test]
fn units_label_only_vs_scaled() {
    let ply = points_ascii(2); // first point x=0.5, second x=1.5
    let (labelled, _) =
        convert_bytes(ply.as_bytes(), "c.ply", &options("m"), &mut NullSink).unwrap();
    let labelled = String::from_utf8_lossy(&labelled);
    assert!(labelled.contains("\n1.5\n"), "label-only keeps coordinates");

    let (scaled, _) =
        convert_bytes(ply.as_bytes(), "c.ply", &options("m:ft"), &mut NullSink).unwrap();
    let pairs = dxf_pairs(&scaled);
    assert_eq!(insunits(&pairs).as_deref(), Some("2"));
    // 1.5 m = 4.921259842519685 ft.
    assert!(
        pairs
            .iter()
            .any(|(c, v)| *c == 10 && v.starts_with("4.9212598425")),
        "scaled coordinate present"
    );
}

#[test]
fn reduce_points_percent_and_count() {
    let ply = points_ascii(1000);
    let mut opts = options("m");
    opts.reduce = Some(Reduce::parse("25%").unwrap());
    let (_, summary) = convert_bytes(ply.as_bytes(), "c.ply", &opts, &mut NullSink).unwrap();
    assert_eq!(summary.points_out, 250);

    opts.reduce = Some(Reduce::parse("123").unwrap());
    let (_, summary) = convert_bytes(ply.as_bytes(), "c.ply", &opts, &mut NullSink).unwrap();
    assert_eq!(summary.points_out, 123);
}

#[test]
fn reduce_mesh_binary_grid() {
    let ply = grid_mesh_binary(60); // 3600 vertices, 6962 faces
    let mut opts = options("m");
    opts.reduce = Some(Reduce::parse("10%").unwrap());
    let (dxf, summary) = convert_bytes(&ply, "grid.ply", &opts, &mut NullSink).unwrap();
    assert_eq!(summary.faces_in, 6962);
    assert!(
        summary.faces_out < summary.faces_in / 3,
        "simplification substantially reduces faces: {} -> {}",
        summary.faces_in,
        summary.faces_out
    );
    assert!(summary.faces_out > 0);
    let pairs = dxf_pairs(&dxf);
    assert!(count_entities(&pairs, "POLYLINE") >= 1);
    // Every polyface face index within its entity's vertex count.
    assert_polyface_indices_valid(&pairs);
}

/// Byte-identity assertion that reports the first differing offset
/// instead of dumping both files.
fn assert_bytes_identical(a: &[u8], b: &[u8]) {
    if a != b {
        let first_diff = a.iter().zip(b.iter()).position(|(x, y)| x != y);
        panic!(
            "outputs differ: len {} vs {}, first diff at {:?}: {:?} vs {:?}",
            a.len(),
            b.len(),
            first_diff,
            first_diff.map(|i| String::from_utf8_lossy(
                &a[i.saturating_sub(40)..(i + 40).min(a.len())]
            )
            .into_owned()),
            first_diff.map(|i| String::from_utf8_lossy(
                &b[i.saturating_sub(40)..(i + 40).min(b.len())]
            )
            .into_owned()),
        );
    }
}

fn assert_polyface_indices_valid(pairs: &[(i32, String)]) {
    // Scope to the ENTITIES section: skeleton tables (DIMSTYLE, VPORT)
    // legitimately contain 70/71 codes that are not face records.
    let mut in_entities = false;
    let mut vertex_count: Option<i64> = None;
    let mut in_faces = false;
    for (code, value) in pairs {
        match (*code, value.as_str()) {
            (2, "ENTITIES") => in_entities = true,
            (0, "ENDSEC") if in_entities => in_entities = false,
            (0, "POLYLINE") if in_entities => {
                vertex_count = None;
                in_faces = false;
            }
            (0, "SEQEND") if in_entities => {
                in_faces = false;
            }
            (71, _) if in_entities && vertex_count.is_none() && !in_faces => {
                vertex_count = value.parse().ok();
            }
            (70, "128") if in_entities => in_faces = true,
            (71..=74, _) if in_entities && in_faces => {
                let index: i64 = value.parse().unwrap();
                let count = vertex_count.expect("polyline declares vertex count");
                assert!(
                    index >= 1 && index <= count,
                    "face index {index} outside 1..={count}"
                );
                assert!(count <= 30_000, "polyface vertex cap respected");
            }
            _ => {}
        }
    }
}

#[test]
fn large_mesh_splits_into_multiple_polyfaces() {
    // 200x200 grid = 40,000 vertices > 30,000 cap.
    let ply = grid_mesh_binary(200);
    let (dxf, summary) = convert_bytes(&ply, "big.ply", &options("m"), &mut NullSink).unwrap();
    assert!(summary.entities_out > 1, "split into multiple polyfaces");
    assert_eq!(summary.faces_out, summary.faces_in);
    assert_polyface_indices_valid(&dxf_pairs(&dxf));
}

#[test]
fn binary_big_endian_points() {
    let mut bytes = b"ply\nformat binary_big_endian 1.0\nelement vertex 2\nproperty double x\nproperty double y\nproperty double z\nend_header\n".to_vec();
    for (x, y, z) in [(1.0f64, 2.0, 3.0), (4.0, 5.0, 6.0)] {
        for v in [x, y, z] {
            bytes.extend_from_slice(&v.to_be_bytes());
        }
    }
    let (dxf, summary) = convert_bytes(&bytes, "be.ply", &options("m"), &mut NullSink).unwrap();
    assert_eq!(summary.points_out, 2);
    let pairs = dxf_pairs(&dxf);
    assert!(pairs.iter().any(|(c, v)| *c == 10 && v == "4"));
}

#[test]
fn mode_mismatch_errors_are_descriptive() {
    let mut opts = options("m");
    opts.mode = Mode::Point;
    let err = convert_bytes(TETRA_ASCII.as_bytes(), "tetra.ply", &opts, &mut NullSink).unwrap_err();
    assert_eq!(err.kind, ErrorKind::ModeMismatch);
    assert!(err.message.contains("discard"));

    opts.mode = Mode::Mesh;
    let ply = points_ascii(3);
    let err = convert_bytes(ply.as_bytes(), "c.ply", &opts, &mut NullSink).unwrap_err();
    assert_eq!(err.kind, ErrorKind::ModeMismatch);
}

#[test]
fn truncated_and_invalid_errors() {
    // Header promises 100 vertices, file has 2.
    let ply = points_ascii(2).replace("element vertex 2", "element vertex 100");
    let err = convert_bytes(ply.as_bytes(), "c.ply", &options("m"), &mut NullSink).unwrap_err();
    assert_eq!(err.kind, ErrorKind::TruncatedPly);
    assert!(err.message.contains("100"));

    let err = convert_bytes(b"not a ply file", "x.ply", &options("m"), &mut NullSink).unwrap_err();
    assert_eq!(err.kind, ErrorKind::InvalidPly);

    // Face referencing a missing vertex.
    let bad = TETRA_ASCII.replace("3 0 2 1", "3 0 2 99");
    let err = convert_bytes(bad.as_bytes(), "tetra.ply", &options("m"), &mut NullSink).unwrap_err();
    assert_eq!(err.kind, ErrorKind::InvalidPly);
    assert!(err.message.contains("99"));
}

#[test]
fn reduce_target_too_large_errors() {
    let ply = points_ascii(10);
    let mut opts = options("m");
    opts.reduce = Some(Reduce::parse("500").unwrap());
    let err = convert_bytes(ply.as_bytes(), "c.ply", &opts, &mut NullSink).unwrap_err();
    assert_eq!(err.kind, ErrorKind::ReduceTargetTooLarge);
}

/// Sink that cancels after a fixed number of progress updates, simulating
/// an interrupted conversion.
struct CancelAfter {
    remaining: usize,
}

impl ProgressSink for CancelAfter {
    fn progress(&mut self, _progress: &Progress) {
        self.remaining = self.remaining.saturating_sub(1);
    }
    fn cancelled(&self) -> bool {
        self.remaining == 0
    }
}

#[test]
fn resume_after_interruption_matches_uninterrupted() {
    let dir = temp_dir("resume");
    let input = dir.join("grid.ply");
    let output = dir.join("grid.dxf");
    std::fs::write(&input, grid_mesh_binary(120)).unwrap();

    // Interrupted run: cancel during the face pass.
    let mut sink = CancelAfter { remaining: 3 };
    let err = convert_file(&input, &output, &options("m"), &mut sink).unwrap_err();
    assert_eq!(err.kind, ErrorKind::Cancelled);
    assert!(!output.exists(), "no finished-looking output after cancel");
    assert!(
        dir.join("grid.dxf.scanforge-checkpoint.json").exists()
            || dir.join("grid.dxf.partial").exists(),
        "resume state kept"
    );

    // Resumed run completes and reports the resume.
    let summary = convert_file(&input, &output, &options("m"), &mut NullSink).unwrap();
    assert!(output.exists());
    let resumed_bytes = std::fs::read(&output).unwrap();
    assert!(
        !dir.join("grid.dxf.scanforge-checkpoint.json").exists(),
        "checkpoint cleaned up after success"
    );
    assert!(!dir.join("grid.dxf.partial").exists());

    // Byte-identical to an uninterrupted conversion.
    let output2 = dir.join("grid2.dxf");
    let summary2 = convert_file(&input, &output2, &options("m"), &mut NullSink).unwrap();
    assert_bytes_identical(&resumed_bytes, &std::fs::read(&output2).unwrap());
    assert_eq!(summary.faces_out, summary2.faces_out);
}

#[test]
fn resume_points_after_interruption() {
    let dir = temp_dir("resume-points");
    let input = dir.join("cloud.ply");
    let output = dir.join("cloud.dxf");
    // Enough points for several chunks (chunk = 8192).
    std::fs::write(&input, points_ascii(50_000)).unwrap();

    let mut sink = CancelAfter { remaining: 2 };
    let err = convert_file(&input, &output, &options("m"), &mut sink).unwrap_err();
    assert_eq!(err.kind, ErrorKind::Cancelled);

    let summary = convert_file(&input, &output, &options("m"), &mut NullSink).unwrap();
    assert!(summary.resumed, "second run resumed from checkpoint");
    assert_eq!(summary.points_out, 50_000);

    let output2 = dir.join("cloud2.dxf");
    convert_file(&input, &output2, &options("m"), &mut NullSink).unwrap();
    assert_bytes_identical(
        &std::fs::read(&output).unwrap(),
        &std::fs::read(&output2).unwrap(),
    );
}

#[test]
fn checkpoint_mismatch_and_restart() {
    let dir = temp_dir("mismatch");
    let input = dir.join("cloud.ply");
    let output = dir.join("cloud.dxf");
    std::fs::write(&input, points_ascii(50_000)).unwrap();

    let mut sink = CancelAfter { remaining: 2 };
    let _ = convert_file(&input, &output, &options("m"), &mut sink).unwrap_err();

    // Different units than the interrupted run: refuse to splice.
    let err = convert_file(&input, &output, &options("ft"), &mut NullSink).unwrap_err();
    assert_eq!(err.kind, ErrorKind::CheckpointMismatch);
    assert!(err.message.contains("--restart"));

    // --restart converts fresh with the new options.
    let mut opts = options("ft");
    opts.restart = true;
    let summary = convert_file(&input, &output, &opts, &mut NullSink).unwrap();
    assert!(!summary.resumed);
    assert_eq!(summary.points_out, 50_000);
}

/// PLY with the given header comments (one vertex, no faces).
fn ply_with_comments(comments: &[&str]) -> Vec<u8> {
    let mut text = String::from("ply\nformat ascii 1.0\n");
    for comment in comments {
        text += &format!("comment {comment}\n");
    }
    text += "element vertex 1\nproperty float x\nproperty float y\nproperty float z\n\
             end_header\n0 0 0\n";
    text.into_bytes()
}

#[test]
fn inspect_reports_declared_units() {
    // The API front-ends surface: HeaderInfo.declared_units.
    let info = inspect_bytes(&ply_with_comments(&["scan export, units: meters"]), "a.ply").unwrap();
    assert_eq!(info.declared_units, Some(Unit::Meter));

    let info = inspect_bytes(&ply_with_comments(&["unit: ft"]), "b.ply").unwrap();
    assert_eq!(info.declared_units, Some(Unit::Foot));

    // No declaration, prose mention, unsupported value, and
    // conflicting declarations all report None (never a guess).
    for comments in [
        &[][..],
        &["no units in file"][..],
        &["units: furlongs"][..],
        &["units: m", "units: ft"][..],
    ] {
        let info = inspect_bytes(&ply_with_comments(comments), "c.ply").unwrap();
        assert_eq!(info.declared_units, None, "{comments:?}");
    }
}

/// Structural contract for the reference-aligned AC1024 skeleton
/// (v0.4.2: v0.4.1's hand-completed skeleton with a 34-variable
/// HEADER still opened black in AutoCAD 2027 for mesh/view DXFs,
/// while identical entities in a reference library's skeleton
/// opened). Every DXF ScanForge writes — mesh, point cloud, views —
/// must carry the full 250-variable HEADER, all sections/tables,
/// the reference table/object inventory, unique handles with
/// $HANDSEED exactly one past the largest, owner + subclass markers
/// on entities, extents matching the geometry, and a *Active
/// viewport framed on the model. CI additionally audits generated
/// files with ezdxf (0 errors, 0 fixes required).
fn assert_complete_dxf_skeleton(pairs: &[(i32, String)], ext_min: [f64; 3], ext_max: [f64; 3]) {
    // Sections present, in order.
    let sections: Vec<&str> = pairs
        .windows(2)
        .filter(|w| w[0] == (0, "SECTION".to_string()))
        .map(|w| w[1].1.as_str())
        .collect();
    assert_eq!(
        sections,
        ["HEADER", "CLASSES", "TABLES", "BLOCKS", "ENTITIES", "OBJECTS"],
        "complete DXF sections in order"
    );
    // Required tables.
    for table in [
        "VPORT",
        "LTYPE",
        "LAYER",
        "STYLE",
        "VIEW",
        "UCS",
        "APPID",
        "DIMSTYLE",
        "BLOCK_RECORD",
    ] {
        assert!(
            pairs
                .windows(2)
                .any(|w| w[0] == (0, "TABLE".to_string()) && w[1].1 == table),
            "TABLE {table} present"
        );
    }
    // Handles: every 5/105 handle unique and below $HANDSEED.
    let handseed = pairs
        .windows(2)
        .find(|w| w[0].1 == "$HANDSEED")
        .map(|w| u64::from_str_radix(w[1].1.trim(), 16).unwrap())
        .expect("$HANDSEED present");
    let mut handles = std::collections::HashSet::new();
    for (code, value) in pairs {
        if *code == 5 || *code == 105 {
            // The $HANDSEED value itself rides in a 5 pair after its 9.
            if value == &format!("{handseed:X}") {
                continue;
            }
            let handle = u64::from_str_radix(value.trim(), 16)
                .unwrap_or_else(|_| panic!("handle {value} is hex"));
            assert!(handle < handseed, "handle {value} below HANDSEED");
            assert!(handles.insert(handle), "handle {value} unique");
        }
    }
    assert!(handles.len() > 40, "skeleton + entity handles present");
    // $HANDSEED is the actual next free handle, not a far-future
    // placeholder (v0.4.1 wrote 3FFFFFFF).
    assert_eq!(
        handseed,
        handles.iter().max().unwrap() + 1,
        "$HANDSEED is max handle + 1"
    );
    // Reference-template alignment (v0.4.2): AC1024 + maintver 6,
    // the full HEADER variable set, APPID entries, and OBJECTS
    // dictionary variables matching the skeleton AutoCAD opens.
    let header_value = |name: &str| -> &str {
        let at = pairs.iter().position(|(_, v)| v == name).unwrap();
        pairs[at + 1].1.trim()
    };
    assert_eq!(header_value("$ACADVER"), "AC1024");
    assert_eq!(header_value("$ACADMAINTVER"), "6");
    assert_eq!(header_value("$DIMSTYLE"), "ISO-25");
    let header_vars = pairs.iter().filter(|(c, _)| *c == 9).count();
    assert!(
        header_vars >= 250,
        "full HEADER variable set ({header_vars} vars)"
    );
    for var in [
        "$INSUNITS",
        "$MEASUREMENT",
        "$PDMODE",
        "$PDSIZE",
        "$UCSORG",
        "$PUCSORG",
        "$FINGERPRINTGUID",
        "$VERSIONGUID",
        "$DIMTXSTY",
        "$CMATERIAL",
        "$TILEMODE",
    ] {
        assert!(
            pairs.iter().any(|(c, v)| *c == 9 && v == var),
            "HEADER {var} present"
        );
    }
    for appid in ["ACAD", "HATCHBACKGROUNDCOLOR", "SCANFORGE"] {
        assert!(
            pairs.iter().any(|(c, v)| *c == 2 && v == appid),
            "APPID {appid} present"
        );
    }
    let count_records = |name: &str| pairs.iter().filter(|(c, v)| *c == 0 && v == name).count();
    assert_eq!(count_records("CLASS"), 15, "CLASSES inventory");
    assert_eq!(count_records("DICTIONARY"), 12, "OBJECTS dictionaries");
    assert_eq!(count_records("DICTIONARYVAR"), 2, "dictionary variables");
    assert_eq!(count_records("LAYOUT"), 2, "layouts");
    assert_eq!(count_records("MATERIAL"), 3, "materials");
    // Entities: owner + AcDbEntity subclass on every ENTITIES record.
    let mut in_entities = false;
    let mut record: Vec<&(i32, String)> = Vec::new();
    let check_record = |record: &Vec<&(i32, String)>| {
        if record.is_empty() || record[0].1 == "ENDSEC" {
            return;
        }
        assert!(
            record.iter().any(|(c, _)| *c == 5),
            "{} has a handle",
            record[0].1
        );
        assert!(
            record.iter().any(|(c, _)| *c == 330),
            "{} has an owner",
            record[0].1
        );
        assert!(
            record.iter().any(|(c, v)| *c == 100 && v == "AcDbEntity"),
            "{} has AcDbEntity subclass",
            record[0].1
        );
    };
    for pair in pairs {
        if pair.0 == 2 && pair.1 == "ENTITIES" {
            in_entities = true;
            continue;
        }
        if in_entities && pair.0 == 0 {
            check_record(&record);
            record.clear();
            if pair.1 == "ENDSEC" {
                in_entities = false;
                continue;
            }
        }
        if in_entities {
            record.push(pair);
        }
    }
    // Extents match the geometry.
    let header_point = |name: &str| -> [f64; 3] {
        let at = pairs.iter().position(|(_, v)| v == name).unwrap();
        [
            pairs[at + 1].1.trim().parse().unwrap(),
            pairs[at + 2].1.trim().parse().unwrap(),
            pairs[at + 3].1.trim().parse().unwrap(),
        ]
    };
    assert_eq!(header_point("$EXTMIN"), ext_min, "$EXTMIN matches geometry");
    assert_eq!(header_point("$EXTMAX"), ext_max, "$EXTMAX matches geometry");
    // *Active viewport framed on the model: center at bounds center,
    // height covering the model (not the 1000-unit template default
    // that made geometry open really really small).
    let vport_at = pairs
        .iter()
        .position(|(c, v)| *c == 2 && v == "*Active")
        .expect("*Active VPORT present");
    let vport = &pairs[vport_at..];
    let get = |code: i32| -> f64 {
        vport
            .iter()
            .find(|(c, _)| *c == code)
            .unwrap()
            .1
            .trim()
            .parse()
            .unwrap()
    };
    let center = [get(12), get(22)];
    assert!(
        (center[0] - (ext_min[0] + ext_max[0]) / 2.0).abs() < 1e-6,
        "viewport centered x: {center:?}"
    );
    assert!(
        (center[1] - (ext_min[1] + ext_max[1]) / 2.0).abs() < 1e-6,
        "viewport centered y: {center:?}"
    );
    let view_height = get(40);
    let model_height = ext_max[1] - ext_min[1];
    let model_width = ext_max[0] - ext_min[0];
    assert!(
        view_height >= model_height && view_height * 1.34 >= model_width,
        "viewport height {view_height} covers model {model_width}x{model_height}"
    );
    assert!(
        view_height <= model_height.max(model_width) * 2.0 + 1.0,
        "viewport height {view_height} is framed, not a speck view"
    );
}

#[test]
fn mesh_dxf_has_complete_skeleton_and_framing() {
    let (dxf, _) = convert_bytes(
        TETRA_ASCII.as_bytes(),
        "tetra.ply",
        &options("m"),
        &mut NullSink,
    )
    .unwrap();
    assert_complete_dxf_skeleton(&dxf_pairs(&dxf), [0.0, 0.0, 0.0], [1.0, 1.0, 1.0]);
}

#[test]
fn point_dxf_has_complete_skeleton_and_framing() {
    // points_ascii: x=i+0.5, y=2i, z=3i for i in 0..100.
    let ply = points_ascii(100);
    let (dxf, _) = convert_bytes(ply.as_bytes(), "c.ply", &options("m"), &mut NullSink).unwrap();
    assert_complete_dxf_skeleton(&dxf_pairs(&dxf), [0.5, 0.0, 0.0], [99.5, 198.0, 297.0]);
}

/// Entity-level contract (v0.4.3): Wade's AutoCAD 2027 retest of the
/// reference-aligned v0.4.2 skeleton still opened mesh/view DXFs
/// black while points opened. Diffing against the working reference
/// files isolated three entity defects, each asserted here so they
/// cannot regress: polyface VERTEX/SEQEND records owned by their
/// POLYLINE (not *Model_Space), face records carrying exactly
/// [AcDbEntity, AcDbFaceRecord] (no extra AcDbVertex), coordinate
/// vertices exactly [AcDbEntity, AcDbVertex, AcDbPolyFaceMeshVertex],
/// and layer "0" declared in the LAYER table.
#[test]
fn mesh_dxf_vertex_ownership_and_subclasses_match_reference() {
    let (dxf, _) = convert_bytes(
        TETRA_ASCII.as_bytes(),
        "tetra.ply",
        &options("m"),
        &mut NullSink,
    )
    .unwrap();
    let pairs = dxf_pairs(&dxf);
    // Records: (type, [(code, value), ...]).
    let mut records: Vec<(String, Vec<(i32, String)>)> = Vec::new();
    for (code, value) in &pairs {
        if *code == 0 {
            records.push((value.clone(), Vec::new()));
        } else if let Some((_, fields)) = records.last_mut() {
            fields.push((*code, value.clone()));
        }
    }
    fn field(fields: &[(i32, String)], code: i32) -> Option<&str> {
        fields
            .iter()
            .find(|(c, _)| *c == code)
            .map(|(_, v)| v.as_str())
    }
    fn subclasses(fields: &[(i32, String)]) -> Vec<&str> {
        fields
            .iter()
            .filter(|(c, _)| *c == 100)
            .map(|(_, v)| v.as_str())
            .collect()
    }
    // Layer "0" declared.
    assert!(
        records
            .iter()
            .any(|(kind, f)| kind == "LAYER" && field(f, 2) == Some("0")),
        "layer 0 declared in LAYER table"
    );
    let polyline = records
        .iter()
        .find(|(kind, _)| kind == "POLYLINE")
        .expect("POLYLINE present");
    let polyline_handle = field(&polyline.1, 5).expect("POLYLINE handle");
    let mut coord_vertices = 0;
    let mut face_records = 0;
    for (kind, fields) in &records {
        match kind.as_str() {
            "VERTEX" => {
                assert_eq!(
                    field(fields, 330),
                    Some(polyline_handle),
                    "VERTEX owner is the POLYLINE handle"
                );
                match field(fields, 70) {
                    Some("192") => {
                        coord_vertices += 1;
                        assert_eq!(
                            subclasses(fields),
                            ["AcDbEntity", "AcDbVertex", "AcDbPolyFaceMeshVertex"],
                            "coordinate vertex subclasses"
                        );
                    }
                    Some("128") => {
                        face_records += 1;
                        assert_eq!(
                            subclasses(fields),
                            ["AcDbEntity", "AcDbFaceRecord"],
                            "face record subclasses (no AcDbVertex)"
                        );
                    }
                    other => panic!("unexpected VERTEX flags {other:?}"),
                }
            }
            "SEQEND" => {
                assert_eq!(
                    field(fields, 330),
                    Some(polyline_handle),
                    "SEQEND owner is the POLYLINE handle"
                );
            }
            _ => {}
        }
    }
    assert!(
        coord_vertices > 0 && face_records > 0,
        "both vertex kinds present"
    );
}

#[test]
fn point_dxf_declares_layer_zero() {
    let ply = points_ascii(10);
    let (dxf, _) = convert_bytes(ply.as_bytes(), "c.ply", &options("m"), &mut NullSink).unwrap();
    let pairs = dxf_pairs(&dxf);
    assert!(
        pairs.windows(2).any(|w| w[0] == (0, "LAYER".to_string()))
            && pairs
                .windows(6)
                .any(|w| w[0] == (0, "LAYER".to_string())
                    && w.iter().any(|(c, v)| *c == 2 && v == "0")),
        "layer 0 declared in LAYER table"
    );
}
