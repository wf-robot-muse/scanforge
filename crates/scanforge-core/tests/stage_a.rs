//! Stage A (ScanForge 1.0) tests: everything-convertible DXF
//! (face color, alpha, classification layers, XDATA scalar fields,
//! edges, texture MATERIAL) and always-job-folder + report.

use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};

use scanforge_core::{
    convert_bytes, convert_job_bytes, convert_job_file, views_job_file, ConvertOptions, Mode,
    NullSink, Units, ViewsOptions,
};

static COUNTER: AtomicUsize = AtomicUsize::new(0);

fn temp_dir(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "scanforge-stagea-{}-{}-{}",
        std::process::id(),
        name,
        COUNTER.fetch_add(1, Ordering::SeqCst)
    ));
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn options() -> ConvertOptions {
    ConvertOptions {
        mode: Mode::Auto,
        units: Units::parse("m").unwrap(),
        reduce: None,
        restart: false,
    }
}

/// Mesh with face color, face alpha, classification, material index,
/// scalar field, UVs, texture declaration, and an edge element.
const EVERYTHING_MESH: &str = "\
ply
format ascii 1.0
comment units: meters
comment TextureFile texture.png
element vertex 4
property float x
property float y
property float z
property uchar red
property uchar green
property uchar blue
property uchar alpha
property float u
property float v
property float intensity
element face 2
property list uchar int vertex_indices
property uchar red
property uchar green
property uchar blue
property uchar alpha
property int classification
property int material_index
property list uchar float texcoord
element edge 2
property int vertex1
property int vertex2
property uchar red
property uchar green
property uchar blue
end_header
0 0 0 255 0 0 255 0 0 1.5
1 0 0 0 255 0 200 1 0 2.5
1 1 0 0 0 255 255 1 1 3.5
0 1 0 255 255 0 255 0 1 4.5
3 0 1 2 255 0 0 128 2 7 6 0 0 1 0 1 1
3 0 2 3 0 0 255 255 5 7 6 0 0 1 1 0 1
0 1 10 20 30
1 2 40 50 60
";

/// Point cloud with classification, alpha, scalar fields, GPS time.
const EVERYTHING_POINTS: &str = "\
ply
format ascii 1.0
element vertex 3
property float x
property float y
property float z
property uchar red
property uchar green
property uchar blue
property uchar alpha
property uchar classification
property float intensity
property double gps_time
property int id
end_header
0 0 0 255 0 0 128 2 10.5 123456.25 101
1 0 0 0 255 0 255 5 20.5 123457.25 102
2 0 0 0 0 255 255 2 30.5 123458.25 103
";

#[test]
fn mesh_everything_converts_to_3dface_layers_xdata_edges_material() {
    let (dxf, summary) = convert_bytes(
        EVERYTHING_MESH.as_bytes(),
        "mesh.ply",
        &options(),
        &mut NullSink,
    )
    .unwrap();
    let text = String::from_utf8_lossy(&dxf);
    // Face color via 3DFACE, not polyface.
    assert_eq!(text.matches("\n3DFACE\n").count(), 2, "{text}");
    assert!(text.contains("AcDbFace"));
    // Classification layers declared + used.
    assert!(text.contains("CLASSIFICATION_2"));
    assert!(text.contains("CLASSIFICATION_5"));
    assert!(summary.layers.iter().any(|l| l == "CLASSIFICATION_2"));
    // Alpha transparency (128 -> 0x02000080 = 33554560).
    assert!(text.contains("33554560"), "transparency 440");
    // XDATA scalar fields + UV + texcoord + material index.
    assert!(text.contains("SCANFORGE"));
    assert!(text.contains("material_index=7"));
    assert!(text.contains("v0_intensity=1.5"));
    assert!(text.contains("v0_u=0"));
    assert!(text.contains("texcoord=0 0 1 0 1 1"));
    // Edges as LINEs on EDGES layer.
    assert_eq!(summary.edges_out, 2);
    assert!(text.contains("EDGES"));
    assert_eq!(text.matches("\nLINE\n").count(), 2);
    // Texture MATERIAL.
    assert!(text.contains("ScanForgeTexture"));
    assert!(text.contains("texture.png"));
    assert_eq!(summary.texture_file.as_deref(), Some("texture.png"));
    // Converted list names the features.
    let joined = summary.converted.join(";");
    assert!(joined.contains("face true color"), "{joined}");
    assert!(joined.contains("scalar fields"), "{joined}");
}

#[test]
fn points_classification_alpha_xdata() {
    let (dxf, summary) = convert_bytes(
        EVERYTHING_POINTS.as_bytes(),
        "pts.ply",
        &options(),
        &mut NullSink,
    )
    .unwrap();
    let text = String::from_utf8_lossy(&dxf);
    assert!(text.contains("CLASSIFICATION_2"));
    assert!(text.contains("CLASSIFICATION_5"));
    assert!(text.contains("33554560"));
    assert!(text.contains("intensity=10.5"));
    assert!(text.contains("gps_time=123456.25"));
    assert!(text.contains("id=101"));
    assert_eq!(summary.points_out, 3);
}

#[test]
fn job_folder_always_with_report_and_texture_copy() {
    let dir = temp_dir("job");
    std::fs::write(dir.join("mesh.ply"), EVERYTHING_MESH).unwrap();
    std::fs::write(dir.join("texture.png"), b"fake-png-bytes").unwrap();
    let job = convert_job_file(&dir.join("mesh.ply"), None, &options(), &mut NullSink).unwrap();
    assert_eq!(job.folder, dir.join("mesh_scanforge"));
    assert!(job.dxf.exists());
    assert!(job.report.exists());
    assert_eq!(
        job.texture_copied.as_deref(),
        Some(dir.join("mesh_scanforge/texture.png").as_path())
    );
    let report = std::fs::read_to_string(&job.report).unwrap();
    assert!(
        report.contains("conversion report") && report.starts_with("ScanForge "),
        "{report}"
    );
    assert!(report.contains("Units: meters -> meters"));
    assert!(report.contains("face true color"));
    assert!(report.contains("texture image texture.png copied"));
    assert!(report.contains("Not convertible:"));
    assert!(
        report.contains("TextureFile texture.png"),
        "header metadata"
    );
}

#[test]
fn job_bytes_zip_contains_folder_dxf_and_report() {
    let (zip, _summary) = convert_job_bytes(
        EVERYTHING_POINTS.as_bytes(),
        "pts.ply",
        &options(),
        &mut NullSink,
    )
    .unwrap();
    let text = String::from_utf8_lossy(&zip);
    assert!(text.contains("pts_scanforge/pts.dxf"));
    assert!(text.contains("pts_scanforge/scanforge-report.txt"));
    assert!(text.contains("conversion report"));
}

#[test]
fn views_job_folder_with_report() {
    let dir = temp_dir("views");
    std::fs::write(dir.join("mesh.ply"), EVERYTHING_MESH).unwrap();
    let options = ViewsOptions::new(Units::parse("m").unwrap());
    let (folder, summary) =
        views_job_file(&dir.join("mesh.ply"), None, &options, &mut NullSink).unwrap();
    assert_eq!(folder, dir.join("mesh_views"));
    assert!(folder.join("scanforge-report.txt").exists());
    assert!(!summary.files.is_empty());
    let report = std::fs::read_to_string(folder.join("scanforge-report.txt")).unwrap();
    assert!(report.contains("views report"), "{report}");
}

#[test]
fn normals_report_only_not_xdata() {
    let ply = "\
ply
format ascii 1.0
element vertex 3
property float x
property float y
property float z
property float nx
property float ny
property float nz
end_header
0 0 0 0 0 1
1 0 0 0 0 1
0 1 0 0 0 1
";
    let (_dxf, summary) =
        convert_bytes(ply.as_bytes(), "n.ply", &options(), &mut NullSink).unwrap();
    assert!(
        summary.notes.iter().any(|n| n.contains("vertex normals")),
        "{:?}",
        summary.notes
    );
}
