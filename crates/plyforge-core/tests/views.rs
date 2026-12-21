//! Integration tests for the six orthogonal views: PCA alignment on a
//! rotated box, PNG+DXF output, section cut, units label-vs-scale,
//! subsets, point clouds, reduction, and determinism.

use plyforge_core::{generate_views_bytes, NullSink, Units, ViewKind, ViewsOptions};

/// ASCII PLY box mesh, `w`×`d`×`h`, rotated `degrees` about Z and
/// translated, with vertex colors.
fn box_ply(w: f64, d: f64, h: f64, degrees: f64) -> Vec<u8> {
    let corners = [
        (0.0, 0.0, 0.0),
        (w, 0.0, 0.0),
        (w, d, 0.0),
        (0.0, d, 0.0),
        (0.0, 0.0, h),
        (w, 0.0, h),
        (w, d, h),
        (0.0, d, h),
    ];
    let faces = [
        (0, 3, 2, 1),
        (4, 5, 6, 7),
        (0, 1, 5, 4),
        (1, 2, 6, 5),
        (2, 3, 7, 6),
        (3, 0, 4, 7),
    ];
    let theta = degrees.to_radians();
    let (sin, cos) = theta.sin_cos();
    let mut text = String::from(
        "ply\nformat ascii 1.0\nelement vertex 8\nproperty float x\nproperty float y\n\
         property float z\nproperty uchar red\nproperty uchar green\nproperty uchar blue\n\
         element face 6\nproperty list uchar int vertex_indices\nend_header\n",
    );
    for (i, (x, y, z)) in corners.iter().enumerate() {
        let rx = x * cos - y * sin + 100.0;
        let ry = x * sin + y * cos - 40.0;
        text += &format!(
            "{rx} {ry} {} {} {} {}\n",
            z + 7.0,
            40 + i * 20,
            120,
            200 - i * 15
        );
    }
    for (a, b, c, e) in faces {
        text += &format!("4 {a} {b} {c} {e}\n");
    }
    text.into_bytes()
}

/// Point-cloud PLY: grid over a 10×6×4 box volume surface shell.
fn cloud_ply() -> Vec<u8> {
    let mut points = Vec::new();
    for ix in 0..=10 {
        for iy in 0..=6 {
            for iz in 0..=4 {
                if ix == 0 || ix == 10 || iy == 0 || iy == 6 || iz == 0 || iz == 4 {
                    points.push((ix as f64, iy as f64, iz as f64));
                }
            }
        }
    }
    let mut text = format!(
        "ply\nformat ascii 1.0\nelement vertex {}\nproperty float x\nproperty float y\n\
         property float z\nend_header\n",
        points.len()
    );
    for (x, y, z) in &points {
        text += &format!("{x} {y} {z}\n");
    }
    text.into_bytes()
}

fn options(units: &str) -> ViewsOptions {
    ViewsOptions::new(Units::parse(units).unwrap())
}

#[test]
fn pca_aligns_rotated_box_and_writes_six_views() {
    let ply = box_ply(10.0, 6.0, 4.0, 30.0);
    let mut opts = options("m");
    opts.size = 512;
    let (outputs, summary) =
        generate_views_bytes(&ply, "box.ply", "box", &opts, &mut NullSink).unwrap();
    assert_eq!(outputs.len(), 6);
    // PCA recovers the true extents despite the 30° rotation.
    assert!(
        (summary.dimensions[0] - 10.0).abs() < 0.01,
        "{:?}",
        summary.dimensions
    );
    assert!(
        (summary.dimensions[1] - 6.0).abs() < 0.01,
        "{:?}",
        summary.dimensions
    );
    assert!(
        (summary.dimensions[2] - 4.0).abs() < 0.01,
        "{:?}",
        summary.dimensions
    );
    for output in &outputs {
        let png = output.png.as_ref().expect("png written");
        assert_eq!(&png[..8], &[137, 80, 78, 71, 13, 10, 26, 10]);
        let dxf = String::from_utf8(output.dxf.clone().expect("dxf written")).unwrap();
        assert!(dxf.contains("LINE"), "{} dxf has linework", output.stem);
        assert!(dxf.contains("GEOMETRY"));
        assert!(dxf.contains("DIMENSIONS"));
        // INSUNITS 6 = meters (label-only).
        assert!(dxf.contains("$INSUNITS\n 70\n6\n"), "{}", output.stem);
    }
    let front = &outputs[0];
    assert_eq!(front.kind, ViewKind::Front);
    assert_eq!(front.stem, "box_front");
    let front_dxf = String::from_utf8(front.dxf.clone().unwrap()).unwrap();
    assert!(
        front_dxf.contains("10 m"),
        "front width dimension: {front_dxf}"
    );
    assert!(front_dxf.contains("4 m"), "front height dimension");
}

#[test]
fn section_cut_produces_segments_and_file() {
    let ply = box_ply(10.0, 6.0, 4.0, 0.0);
    let mut opts = options("m");
    opts.size = 512;
    opts.section = Some(2.0);
    let (outputs, _) = generate_views_bytes(&ply, "box.ply", "box", &opts, &mut NullSink).unwrap();
    assert_eq!(outputs.len(), 7);
    let section = outputs.last().unwrap();
    assert_eq!(section.kind, ViewKind::Section);
    assert_eq!(section.stem, "box_section");
    let dxf = String::from_utf8(section.dxf.clone().unwrap()).unwrap();
    // Box section is a rectangle: at least 4 segment LINEs plus
    // dimension lines.
    assert!(dxf.matches("\nLINE\n").count() >= 4 + 10);
    assert!(dxf.contains("SECTION AT 2 m"));
    // Section above the model is a descriptive error.
    let mut bad = options("m");
    bad.section = Some(99.0);
    let err = generate_views_bytes(&ply, "box.ply", "box", &bad, &mut NullSink).unwrap_err();
    assert!(err.message.contains("above the top"), "{}", err.message);
}

#[test]
fn units_scale_dimensions_and_insunits() {
    let ply = box_ply(10.0, 6.0, 4.0, 0.0);
    let mut opts = options("m:ft");
    opts.size = 256;
    opts.views = vec![ViewKind::Front];
    let (outputs, summary) =
        generate_views_bytes(&ply, "box.ply", "box", &opts, &mut NullSink).unwrap();
    assert!((summary.dimensions[0] - 32.8084).abs() < 0.01);
    let dxf = String::from_utf8(outputs[0].dxf.clone().unwrap()).unwrap();
    assert!(dxf.contains("$INSUNITS\n 70\n2\n"), "feet INSUNITS");
    assert!(dxf.contains("32.81 ft"), "scaled dimension label");
}

#[test]
fn view_format_and_dimension_subsets() {
    let ply = box_ply(10.0, 6.0, 4.0, 0.0);
    let mut opts = options("m");
    opts.size = 256;
    opts.views = ViewKind::parse_list("top,front").unwrap();
    // Canonical order regardless of typed order.
    assert_eq!(opts.views, vec![ViewKind::Front, ViewKind::Top]);
    opts.png = false;
    opts.dimensions = false;
    let (outputs, _) = generate_views_bytes(&ply, "box.ply", "box", &opts, &mut NullSink).unwrap();
    assert_eq!(outputs.len(), 2);
    for output in &outputs {
        assert!(output.png.is_none());
        let dxf = String::from_utf8(output.dxf.clone().unwrap()).unwrap();
        assert!(!dxf.contains("10 m"), "no dimension labels when off");
        assert!(!dxf.contains("  8\nDIMENSIONS"), "no dimension entities");
    }
    // Bad view names and formats are descriptive errors.
    assert!(ViewKind::parse_list("front,sideways").is_err());
    assert!(plyforge_core::parse_view_formats("svg").is_err());
    assert_eq!(
        plyforge_core::parse_view_formats("png").unwrap(),
        (true, false)
    );
}

#[test]
fn point_cloud_views_and_section_slab() {
    let ply = cloud_ply();
    let mut opts = options("m");
    opts.size = 512;
    opts.section = Some(2.0);
    let (outputs, summary) =
        generate_views_bytes(&ply, "cloud.ply", "cloud", &opts, &mut NullSink).unwrap();
    assert_eq!(outputs.len(), 7);
    assert!((summary.dimensions[0] - 10.0).abs() < 0.01);
    let front_dxf = String::from_utf8(outputs[0].dxf.clone().unwrap()).unwrap();
    assert_eq!(
        front_dxf.matches("\nPOINT\n").count() as u64,
        summary.vertices_in,
        "every point projected"
    );
    let section_dxf = String::from_utf8(outputs[6].dxf.clone().unwrap()).unwrap();
    assert!(
        section_dxf.matches("\nPOINT\n").count() > 0,
        "slab points in section"
    );
}

#[test]
fn reduce_thins_points_before_rendering() {
    let ply = cloud_ply();
    let mut opts = options("m");
    opts.size = 256;
    opts.views = vec![ViewKind::Top];
    opts.reduce = Some(plyforge_core::Reduce::parse("50").unwrap());
    let (_, summary) =
        generate_views_bytes(&ply, "cloud.ply", "cloud", &opts, &mut NullSink).unwrap();
    assert!(summary.vertices_used <= 60, "{}", summary.vertices_used);
    assert!(summary.notes.iter().any(|n| n.contains("thinned")));
}

#[test]
fn output_is_deterministic() {
    let ply = box_ply(10.0, 6.0, 4.0, 15.0);
    let mut opts = options("m:ft");
    opts.size = 512;
    opts.section = Some(6.0);
    let (a, _) = generate_views_bytes(&ply, "box.ply", "box", &opts, &mut NullSink).unwrap();
    let (b, _) = generate_views_bytes(&ply, "box.ply", "box", &opts, &mut NullSink).unwrap();
    for (x, y) in a.iter().zip(b.iter()) {
        assert_eq!(x.png, y.png, "{} png deterministic", x.stem);
        assert_eq!(x.dxf, y.dxf, "{} dxf deterministic", x.stem);
    }
    // ZIP bundle carries every file.
    let zip = plyforge_core::bundle_zip(&a);
    assert_eq!(&zip[..4], &[0x50, 0x4B, 0x03, 0x04]);
    let text = String::from_utf8_lossy(&zip);
    assert!(text.contains("box_front.png"));
    assert!(text.contains("box_section.dxf"));
}
