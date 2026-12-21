//! Integration tests for the PlyForge engine: real PLY fixtures (ASCII
//! and binary, mesh and point cloud) converted end to end, with the DXF
//! output parsed back and checked structurally — entity counts, units
//! labelling vs. scaling, reduction, resume, and descriptive errors.

use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};

use plyforge_core::{
    convert_bytes, convert_file, inspect_bytes, ConvertOptions, ErrorKind, Mode, NullSink,
    Progress, ProgressSink, Reduce, Unit, Units,
};

static COUNTER: AtomicUsize = AtomicUsize::new(0);

fn temp_dir(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "plyforge-test-{}-{}-{}",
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

fn assert_polyface_indices_valid(pairs: &[(i32, String)]) {
    let mut vertex_count: Option<i64> = None;
    let mut in_faces = false;
    for (code, value) in pairs {
        match (*code, value.as_str()) {
            (0, "POLYLINE") => {
                vertex_count = None;
                in_faces = false;
            }
            (71, _) if vertex_count.is_none() && !in_faces => {
                vertex_count = value.parse().ok();
            }
            (70, "128") => in_faces = true,
            (71..=74, _) if in_faces => {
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
        dir.join("grid.dxf.plyforge-checkpoint.json").exists()
            || dir.join("grid.dxf.partial").exists(),
        "resume state kept"
    );

    // Resumed run completes and reports the resume.
    let summary = convert_file(&input, &output, &options("m"), &mut NullSink).unwrap();
    assert!(output.exists());
    let resumed_bytes = std::fs::read(&output).unwrap();
    assert!(
        !dir.join("grid.dxf.plyforge-checkpoint.json").exists(),
        "checkpoint cleaned up after success"
    );
    assert!(!dir.join("grid.dxf.partial").exists());

    // Byte-identical to an uninterrupted conversion.
    let output2 = dir.join("grid2.dxf");
    let summary2 = convert_file(&input, &output2, &options("m"), &mut NullSink).unwrap();
    assert_eq!(resumed_bytes, std::fs::read(&output2).unwrap());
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
    assert_eq!(
        std::fs::read(&output).unwrap(),
        std::fs::read(&output2).unwrap(),
        "resumed output byte-identical to uninterrupted"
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
