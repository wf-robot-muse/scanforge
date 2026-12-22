//! Integration tests for the six orthogonal views: PCA alignment on a
//! rotated box, PNG+DXF output, section cut, units label-vs-scale,
//! subsets, point clouds, reduction, and determinism.

use scanforge_core::{generate_views_bytes, NullSink, Units, ViewKind, ViewsOptions};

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
    assert!(scanforge_core::parse_view_formats("svg").is_err());
    assert_eq!(
        scanforge_core::parse_view_formats("png").unwrap(),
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
    opts.reduce = Some(scanforge_core::Reduce::parse("50").unwrap());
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
    let zip = scanforge_core::bundle_zip(&a);
    assert_eq!(&zip[..4], &[0x50, 0x4B, 0x03, 0x04]);
    let text = String::from_utf8_lossy(&zip);
    assert!(text.contains("box_front.png"));
    assert!(text.contains("box_section.dxf"));
}

/// Parse DXF entities as `(type, layer, group-code map)` for
/// structural assertions on annotation placement.
type DxfEntity = (String, String, Vec<(i32, String)>);

fn dxf_entities(dxf: &str) -> Vec<DxfEntity> {
    let lines: Vec<&str> = dxf.lines().collect();
    let mut entities = Vec::new();
    let mut current: Option<(String, Vec<(i32, String)>)> = None;
    let mut i = 0;
    while i + 1 < lines.len() {
        let code: i32 = lines[i].trim().parse().unwrap_or(-1);
        let value = lines[i + 1].trim().to_string();
        if code == 0 {
            if let Some((kind, pairs)) = current.take() {
                let layer = pairs
                    .iter()
                    .find(|(c, _)| *c == 8)
                    .map(|(_, v)| v.clone())
                    .unwrap_or_default();
                entities.push((kind, layer, pairs));
            }
            current = Some((value, Vec::new()));
        } else if let Some((_, pairs)) = &mut current {
            pairs.push((code, value));
        }
        i += 2;
    }
    entities
}

fn group(pairs: &[(i32, String)], code: i32) -> Option<&str> {
    pairs
        .iter()
        .find(|(c, _)| *c == code)
        .map(|(_, v)| v.as_str())
}

#[test]
fn dxf_annotations_never_overlay_object_all_views() {
    // Six views + section of a 10x6x4 box; every DIMENSIONS/TEXT
    // entity's geometry must lie outside the object rectangle
    // [0, view_w] x [0, view_h] for that view.
    let ply = box_ply(10.0, 6.0, 4.0, 0.0);
    let mut opts = options("m");
    opts.size = 512;
    opts.section = Some(2.0);
    let (outputs, _) = generate_views_bytes(&ply, "box.ply", "box", &opts, &mut NullSink).unwrap();
    assert_eq!(outputs.len(), 7);
    let object_size = |kind: ViewKind| match kind {
        ViewKind::Front | ViewKind::Back => (10.0, 4.0),
        ViewKind::Left | ViewKind::Right => (6.0, 4.0),
        ViewKind::Top | ViewKind::Bottom | ViewKind::Section => (10.0, 6.0),
    };
    for output in &outputs {
        let (view_w, view_h) = object_size(output.kind);
        let dxf = String::from_utf8(output.dxf.clone().unwrap()).unwrap();
        let mut annotation_entities = 0;
        for (kind, layer, pairs) in dxf_entities(&dxf) {
            if layer != "DIMENSIONS" && layer != "TEXT" {
                continue;
            }
            annotation_entities += 1;
            // Entity bounding box. TEXT width is estimated at
            // 0.75 x height per character (the layout's own margin
            // estimate); alignment group 72: 0 left, 1 center.
            let (x, y) = (
                group(&pairs, 10).unwrap().parse::<f64>().unwrap(),
                group(&pairs, 20).unwrap().parse::<f64>().unwrap(),
            );
            let (min_x, min_y, max_x, max_y) = if kind == "LINE" {
                let (x2, y2) = (
                    group(&pairs, 11).unwrap().parse::<f64>().unwrap(),
                    group(&pairs, 21).unwrap().parse::<f64>().unwrap(),
                );
                (x.min(x2), y.min(y2), x.max(x2), y.max(y2))
            } else if kind == "TEXT" {
                let height = group(&pairs, 40).unwrap().parse::<f64>().unwrap();
                let text = group(&pairs, 1).unwrap();
                let width = text.chars().count() as f64 * 0.75 * height;
                if group(&pairs, 72) == Some("1") {
                    (
                        x - width / 2.0,
                        y - height / 2.0,
                        x + width / 2.0,
                        y + height / 2.0,
                    )
                } else {
                    (x, y, x + width, y + height)
                }
            } else {
                panic!("unexpected annotation entity {kind} on {layer}");
            };
            let overlaps = min_x < view_w && max_x > 0.0 && min_y < view_h && max_y > 0.0;
            assert!(
                !overlaps,
                "{} {kind} on {layer} at ({min_x},{min_y})-({max_x},{max_y}) \
                 overlays object [0,{view_w}]x[0,{view_h}]",
                output.stem
            );
        }
        assert!(
            annotation_entities >= 14,
            "{} has title + dimensions + scale bar, got {annotation_entities}",
            output.stem
        );
    }
}

#[test]
fn house_test_files_measure_exactly() {
    // The shipped known-size house files: markers flush in the wall
    // planes, so aligned dimensions are exactly 12.0 x 8.0 x 5.8 m
    // = 39.37 x 26.25 x 19.03 ft.
    let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../examples/test-files");
    for (file, views) in [
        ("test-house-mesh-meters.ply", ViewKind::SIX.to_vec()),
        ("test-house-points-meters.ply", vec![ViewKind::Front]),
    ] {
        let bytes = std::fs::read(dir.join(file)).unwrap();
        let info = scanforge_core::inspect_bytes(&bytes, file).unwrap();
        assert_eq!(
            info.declared_units,
            Some(scanforge_core::Unit::Meter),
            "{file} declares meters"
        );
        let mut opts = options("m:ft");
        opts.size = 256;
        opts.views = views;
        opts.section = Some(4.0);
        let (outputs, summary) =
            generate_views_bytes(&bytes, file, "house", &opts, &mut NullSink).unwrap();
        let expected = [39.37007874015748, 26.246719160104987, 19.028871391076115];
        for (got, want) in summary.dimensions.iter().zip(expected) {
            assert!((got - want).abs() < 0.01, "{file}: {got} != {want}");
        }
        assert_eq!(
            summary.dimensions_line(opts.units),
            "39.37 ft wide x 26.25 ft deep x 19.03 ft high",
            "{file}"
        );
        // Dimension labels carry the exact values too.
        let front_dxf = String::from_utf8(outputs[0].dxf.clone().unwrap()).unwrap();
        assert!(front_dxf.contains("39.37 ft"), "{file} front width label");
        assert!(front_dxf.contains("19.03 ft"), "{file} front height label");
    }
}

#[test]
fn view_dxf_has_complete_skeleton_and_framing() {
    // Same reference-aligned skeleton contract as conversion DXF
    // (v0.4.2): AC1024, full HEADER, all sections/tables, unique
    // handles with $HANDSEED = max + 1, owner+subclass on entities,
    // extents covering geometry + annotation bands, *Active viewport
    // framed on the drawing. CI also audits with ezdxf (0/0).
    let ply = box_ply(10.0, 6.0, 4.0, 0.0);
    let mut opts = options("m");
    opts.size = 512;
    let (outputs, _) = generate_views_bytes(&ply, "box.ply", "box", &opts, &mut NullSink).unwrap();
    let dxf = String::from_utf8(outputs[0].dxf.clone().unwrap()).unwrap();
    let lines: Vec<&str> = dxf.lines().collect();
    let pairs: Vec<(i32, String)> = lines
        .chunks(2)
        .filter(|c| c.len() == 2)
        .map(|c| (c[0].trim().parse().unwrap(), c[1].trim().to_string()))
        .collect();
    let sections: Vec<&str> = pairs
        .windows(2)
        .filter(|w| w[0] == (0, "SECTION".to_string()))
        .map(|w| w[1].1.as_str())
        .collect();
    assert_eq!(
        sections,
        ["HEADER", "CLASSES", "TABLES", "BLOCKS", "ENTITIES", "OBJECTS"]
    );
    for layer in ["GEOMETRY", "DIMENSIONS", "TEXT"] {
        assert!(
            pairs.windows(2).any(|w| w[0] == (0, "LAYER".to_string()))
                && pairs.iter().any(|(c, v)| *c == 2 && v == layer),
            "layer {layer} declared"
        );
    }
    let handseed_at = pairs.iter().position(|(_, v)| v == "$HANDSEED").unwrap();
    let handseed = u64::from_str_radix(&pairs[handseed_at + 1].1, 16).unwrap();
    let mut handles = std::collections::HashSet::new();
    for (i, (code, value)) in pairs.iter().enumerate() {
        if (*code == 5 || *code == 105) && i != handseed_at + 1 {
            let handle = u64::from_str_radix(value, 16).unwrap();
            assert!(handles.insert(handle), "handle {value} unique");
        }
    }
    assert_eq!(
        handseed,
        handles.iter().max().unwrap() + 1,
        "$HANDSEED is max handle + 1"
    );
    assert!(pairs.iter().any(|(c, v)| *c == 1 && v == "AC1024"));
    assert!(
        pairs.iter().filter(|(c, _)| *c == 9).count() >= 250,
        "full HEADER variable set"
    );
    // Extents include the annotation bands around the 10x4 front view.
    let header_point = |name: &str| -> [f64; 3] {
        let at = pairs.iter().position(|(_, v)| v == name).unwrap();
        [
            pairs[at + 1].1.parse().unwrap(),
            pairs[at + 2].1.parse().unwrap(),
            pairs[at + 3].1.parse().unwrap(),
        ]
    };
    let ext_min = header_point("$EXTMIN");
    let ext_max = header_point("$EXTMAX");
    assert!(
        ext_min[0] < 0.0 && ext_min[1] < 0.0,
        "extents cover annotations: {ext_min:?}"
    );
    assert!(
        ext_max[0] >= 10.0 && ext_max[1] > 4.0,
        "extents cover title: {ext_max:?}"
    );
    // Viewport framed on the extents, not the 1000-unit default.
    let vport_at = pairs
        .iter()
        .position(|(c, v)| *c == 2 && v == "*Active")
        .unwrap();
    let view_height: f64 = pairs[vport_at..]
        .iter()
        .find(|(c, _)| *c == 40)
        .unwrap()
        .1
        .parse()
        .unwrap();
    assert!(
        view_height >= ext_max[1] - ext_min[1] && view_height < 100.0,
        "viewport height {view_height} frames the view"
    );
    // Every entity carries owner + subclass markers.
    let mut in_entities = false;
    for (kind, _layer, entity_pairs) in dxf_entities(&dxf) {
        if kind == "SECTION" {
            in_entities = entity_pairs.iter().any(|(c, v)| *c == 2 && v == "ENTITIES");
            continue;
        }
        if kind == "ENDSEC" {
            in_entities = false;
            continue;
        }
        if in_entities {
            assert!(entity_pairs.iter().any(|(c, _)| *c == 5), "{kind} handle");
            assert!(entity_pairs.iter().any(|(c, _)| *c == 330), "{kind} owner");
            assert!(
                entity_pairs
                    .iter()
                    .any(|(c, v)| *c == 100 && v == "AcDbEntity"),
                "{kind} subclass"
            );
        }
    }
}

/// Entity-level contract (v0.4.3): the views DXF opened black in
/// AutoCAD 2027 even with the reference-aligned skeleton because the
/// LAYER table omitted layer "0" (only GEOMETRY/DIMENSIONS/TEXT were
/// declared) and left-aligned TEXT lacked the second AcDbText
/// subclass marker. Both are asserted here against the working
/// reference file's structure.
#[test]
fn view_dxf_declares_layer_zero_and_text_subclasses() {
    let ply = box_ply(10.0, 6.0, 4.0, 0.0);
    let mut opts = options("m");
    opts.size = 512;
    let (outputs, _) = generate_views_bytes(&ply, "box.ply", "box", &opts, &mut NullSink).unwrap();
    let dxf = String::from_utf8(outputs[0].dxf.clone().unwrap()).unwrap();
    let entities = dxf_entities(&dxf);
    // Layer "0" declared alongside the named view layers.
    for layer in ["0", "GEOMETRY", "DIMENSIONS", "TEXT", "Defpoints"] {
        assert!(
            entities
                .iter()
                .any(|(kind, _, pairs)| kind == "LAYER" && group(pairs, 2) == Some(layer)),
            "layer {layer} declared"
        );
    }
    // Every TEXT (title is left-aligned, labels centered) carries
    // exactly [AcDbEntity, AcDbText, AcDbText] and no group 7.
    let texts: Vec<_> = entities
        .iter()
        .filter(|(kind, _, _)| kind == "TEXT")
        .collect();
    assert!(!texts.is_empty(), "TEXT entities present");
    for (_, _, pairs) in texts {
        let subclasses: Vec<&str> = pairs
            .iter()
            .filter(|(c, _)| *c == 100)
            .map(|(_, v)| v.as_str())
            .collect();
        assert_eq!(
            subclasses,
            ["AcDbEntity", "AcDbText", "AcDbText"],
            "TEXT subclass markers"
        );
        assert!(
            group(pairs, 7).is_none(),
            "TEXT carries no group 7 style name (reference form)"
        );
    }
}

// --- Item #7: views from every hub format -----------------------------------

use scanforge_core::views::{generate_views_file, Appearance, PointSize};
use scanforge_core::{ErrorKind, Unit};

fn test_files_dir() -> std::path::PathBuf {
    std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../examples/test-files")
}

fn small_options(units: &str) -> ViewsOptions {
    let mut opts = options(units);
    opts.size = 256;
    opts.views = vec![ViewKind::Front, ViewKind::Top];
    opts
}

#[test]
fn every_format_produces_views_with_correct_dims() {
    // (file, explicit units or None for declared, render description part)
    let cases: [(&str, Option<&str>, &str); 7] = [
        ("test-house-mesh-meters.ply", None, "PLY mesh, shaded faces"),
        ("test-house-mesh-meters.obj", None, "OBJ mesh, shaded faces"),
        (
            "test-house-points-meters.e57",
            None,
            "E57 point cloud, RGB points",
        ),
        (
            "test-house-points-meters.las",
            None,
            "LAS point cloud, RGB points",
        ),
        (
            "test-house-points-meters.laz",
            None,
            "LAZ point cloud, RGB points",
        ),
        ("test-house-mesh-meters.glb", None, "GLB mesh, shaded faces"),
        (
            "test-textured-box-meters.obj",
            None,
            "OBJ mesh, textured faces",
        ),
    ];
    for (file, explicit, description) in cases {
        let path = test_files_dir().join(file);
        let out_dir = std::env::temp_dir().join(format!(
            "scanforge-views-test-{}-{}",
            std::process::id(),
            file.replace('.', "-")
        ));
        let _ = std::fs::remove_dir_all(&out_dir);
        let mut opts = match explicit {
            Some(units) => small_options(units),
            None => {
                let mut opts = ViewsOptions::declared(None);
                opts.size = 256;
                opts.views = vec![ViewKind::Front, ViewKind::Top];
                opts
            }
        };
        opts.section = Some(0.5);
        let summary = generate_views_file(&path, &out_dir, &opts, &mut NullSink)
            .unwrap_or_else(|e| panic!("{file}: {}", e.message));
        // Front/top/section x PNG+DXF.
        assert_eq!(summary.files.len(), 6, "{file} files");
        for written in &summary.files {
            let bytes = std::fs::read(written).unwrap();
            assert!(!bytes.is_empty(), "{file} {} empty", written.display());
            if written.extension().is_some_and(|e| e == "png") {
                assert_eq!(
                    &bytes[..8],
                    &[137, 80, 78, 71, 13, 10, 26, 10],
                    "{file} png"
                );
            } else {
                let dxf = String::from_utf8(bytes).unwrap();
                assert!(
                    dxf.contains("\nLINE\n") || dxf.contains("\nPOINT\n"),
                    "{file} dxf geometry"
                );
            }
        }
        let expected = if file.contains("textured") {
            [2.0, 1.0, 1.0]
        } else {
            [12.0, 8.0, 5.8]
        };
        for (got, want) in summary.dimensions.iter().zip(expected) {
            assert!((got - want).abs() < 0.01, "{file}: {got} != {want}");
        }
        assert!(
            summary.render_description.contains(description),
            "{file}: {}",
            summary.render_description
        );
        assert_eq!(summary.units_used.target, Unit::Meter, "{file} units");
        assert!(
            summary
                .notes
                .iter()
                .any(|n| n.starts_with("Views rendered from:")),
            "{file} report line"
        );
        let _ = std::fs::remove_dir_all(&out_dir);
    }
}

#[test]
fn declared_units_and_missing_units_per_format() {
    let dir = test_files_dir();
    // E57/GLB declare meters by spec: no explicit units needed, and
    // declared+target scales.
    for file in ["test-house-points-meters.e57", "test-house-mesh-meters.glb"] {
        let bytes = std::fs::read(dir.join(file)).unwrap();
        let mut opts = ViewsOptions::declared(Some(Unit::Foot));
        opts.size = 128;
        opts.views = vec![ViewKind::Front];
        let (_, summary) =
            generate_views_bytes(&bytes, file, "house", &opts, &mut NullSink).unwrap();
        assert!(
            (summary.dimensions[0] - 39.3701).abs() < 0.01,
            "{file} scaled"
        );
        assert!(
            summary.notes.iter().any(|n| n.contains("declared in file")),
            "{file} declared note: {:?}",
            summary.notes
        );
    }
    // No declaration anywhere: formatted missing-units error per file.
    // (House LAS/LAZ declare meters via GeoKeys; bare PLY/OBJ do not.)
    for (label, bytes) in [
        ("cloud.ply", cloud_ply()),
        ("box.obj", b"v 0 0 0\nv 1 0 0\nv 0 1 0\nf 1 2 3\n".to_vec()),
    ] {
        let opts = ViewsOptions::declared(None);
        let err = match generate_views_bytes(&bytes, label, "x", &opts, &mut NullSink) {
            Ok(_) => panic!("{label} without units must error"),
            Err(err) => err,
        };
        assert_eq!(err.kind, ErrorKind::MissingUnits, "{label}");
        assert!(
            err.message.contains("not declared"),
            "{label}: {}",
            err.message
        );
        assert!(err.message.contains("-u m"), "{label}: {}", err.message);
    }
    // Explicit units win over a declaration.
    let bytes = std::fs::read(dir.join("test-house-mesh-meters.ply")).unwrap();
    let mut opts = small_options("ft");
    opts.views = vec![ViewKind::Front];
    let (_, summary) =
        generate_views_bytes(&bytes, "house.ply", "house", &opts, &mut NullSink).unwrap();
    assert_eq!(summary.units_used.source, Unit::Foot);
    assert!(
        summary
            .notes
            .iter()
            .any(|n| n.contains("explicit choice wins")),
        "{:?}",
        summary.notes
    );
}

#[test]
fn appearance_point_size_section_thickness_effects() {
    let dir = test_files_dir();
    let obj = std::fs::read(dir.join("test-house-mesh-meters.obj")).unwrap();
    let render = |appearance: Appearance| {
        let mut opts = small_options("m");
        opts.appearance = appearance;
        let (outputs, summary) =
            generate_views_bytes(&obj, "house.obj", "house", &opts, &mut NullSink).unwrap();
        (outputs[0].png.clone().unwrap(), summary)
    };
    let (color_png, _) = render(Appearance::Color);
    let (plain_png, plain_summary) = render(Appearance::Plain);
    let (line_png, line_summary) = render(Appearance::Line);
    assert_ne!(color_png, plain_png, "plain differs from color");
    assert_ne!(color_png, line_png, "line differs from color");
    assert_ne!(plain_png, line_png);
    assert!(plain_summary.render_description.contains("plain"));
    assert!(line_summary.render_description.contains("linework"));

    // Point size changes the rendered splats.
    let e57 = std::fs::read(dir.join("test-house-points-meters.e57")).unwrap();
    let render_points = |point_size: PointSize| {
        let mut opts = small_options("m");
        opts.size = 1024;
        opts.views = vec![ViewKind::Front];
        opts.png = true;
        opts.dxf = false;
        opts.point_size = point_size;
        let (outputs, _) =
            generate_views_bytes(&e57, "scan.e57", "scan", &opts, &mut NullSink).unwrap();
        outputs[0].png.clone().unwrap()
    };
    assert_ne!(
        render_points(PointSize::Small),
        render_points(PointSize::Large),
        "point size affects PNG"
    );

    // Section thickness gathers more slab points (DXF POINT count).
    let cloud = cloud_ply();
    let section_points = |thickness: Option<f64>| {
        let mut opts = small_options("m");
        opts.views = vec![];
        opts.section = Some(2.0);
        opts.section_thickness = thickness;
        opts.png = false;
        let (outputs, _) =
            generate_views_bytes(&cloud, "cloud.ply", "cloud", &opts, &mut NullSink).unwrap();
        let dxf = String::from_utf8(outputs[0].dxf.clone().unwrap()).unwrap();
        dxf.matches("\nPOINT\n").count()
    };
    let thin = section_points(Some(0.01));
    let thick = section_points(Some(2.5));
    assert!(thick > thin, "thick slab {thick} > thin slab {thin}");
    // Thickness without a section, and non-positive thickness, error.
    let mut bad = small_options("m");
    bad.section_thickness = Some(0.3);
    let err = generate_views_bytes(&cloud, "cloud.ply", "cloud", &bad, &mut NullSink).unwrap_err();
    assert!(
        err.message.contains("--section-thickness needs"),
        "{}",
        err.message
    );
    let mut bad = small_options("m");
    bad.section = Some(2.0);
    bad.section_thickness = Some(0.0);
    assert!(generate_views_bytes(&cloud, "cloud.ply", "cloud", &bad, &mut NullSink).is_err());
}

#[test]
fn classification_and_intensity_coloring() {
    // No RGB: classification colors automatically.
    let mut text = String::from(
        "ply\nformat ascii 1.0\nelement vertex 4\nproperty float x\nproperty float y\n\
         property float z\nproperty int classification\nend_header\n",
    );
    for (x, class) in [(0.0, 2), (4.0, 6), (0.0, 9), (4.0, 5)] {
        text += &format!(
            "{x} {} {} {class}\n",
            if class == 9 || class == 5 { 3.0 } else { 0.0 },
            if class == 5 { 2.0 } else { 0.0 }
        );
    }
    let mut opts = small_options("m");
    opts.views = vec![ViewKind::Front];
    let (outputs, summary) =
        generate_views_bytes(text.as_bytes(), "cloud.ply", "cloud", &opts, &mut NullSink).unwrap();
    assert!(
        summary
            .render_description
            .contains("classification-colored"),
        "{}",
        summary.render_description
    );
    let dxf = String::from_utf8(outputs[0].dxf.clone().unwrap()).unwrap();
    // True-color group 420 carries the class colors into the DXF.
    assert!(dxf.contains("\n420\n"), "classification true color in DXF");

    // No RGB/classification: intensity shading.
    let text = text.replace("classification", "intensity");
    let (_, summary) =
        generate_views_bytes(text.as_bytes(), "cloud.ply", "cloud", &opts, &mut NullSink).unwrap();
    assert!(
        summary.render_description.contains("intensity-shaded"),
        "{}",
        summary.render_description
    );

    // Neither: plain.
    let (_, summary) =
        generate_views_bytes(&cloud_ply(), "cloud.ply", "cloud", &opts, &mut NullSink).unwrap();
    assert!(
        summary.render_description.contains("plain depth-shaded"),
        "{}",
        summary.render_description
    );
}

#[test]
fn malformed_and_unknown_inputs_error_formatted() {
    let opts = small_options("m");
    // Unknown format names the accepted list.
    let err = generate_views_bytes(b"hello", "scan.xyz", "scan", &opts, &mut NullSink).unwrap_err();
    assert_eq!(err.kind, ErrorKind::UnsupportedInput);
    assert!(err.message.contains(".ply, .obj, .e57"), "{}", err.message);
    // Malformed inputs of each scene format error (never panic).
    for (label, bytes) in [
        ("bad.glb", b"glTFgarbagegarbage".as_slice()),
        ("bad.e57", b"ASTM-E57garbage".as_slice()),
        ("bad.las", b"LASFgarbage".as_slice()),
        ("bad.laz", b"LASFgarbage".as_slice()),
        ("bad.obj", b"v not numbers here\nf 1 2 3\n".as_slice()),
        (
            "bad.ply",
            b"ply\nformat ascii 1.0\nelement vertex 1\n".as_slice(),
        ),
    ] {
        assert!(
            generate_views_bytes(bytes, label, "bad", &opts, &mut NullSink).is_err(),
            "{label} malformed must error"
        );
    }
    // OBJ without MTL beside it (bytes path): views still generate,
    // plain shading noted — not an error.
    let obj = b"# units: meters\nv 0 0 0\nv 2 0 0\nv 2 1 0\nv 0 1 0\n\
                v 0 0 1\nv 2 0 1\nv 2 1 1\nv 0 1 1\nmtllib missing.mtl\n\
                usemtl wall\nf 1 2 3 4\nf 5 8 7 6\nf 1 5 6 2\nf 2 6 7 3\n\
                f 3 7 8 4\nf 4 8 5 1\n";
    let mut declared = ViewsOptions::declared(None);
    declared.size = 128;
    declared.views = vec![ViewKind::Front];
    let (_, summary) =
        generate_views_bytes(obj, "box.obj", "box", &declared, &mut NullSink).unwrap();
    assert!(
        summary.notes.iter().any(|n| n.contains("missing.mtl")),
        "{:?}",
        summary.notes
    );
}
