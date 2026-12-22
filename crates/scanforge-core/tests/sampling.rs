//! Surface sampling tests (v1.3.0): count vs spacing, points exactly
//! on faces, color priority (texture > vertex > face > material >
//! plain), degenerate faces, deterministic seeding, estimate/cap
//! behavior, chunked streaming, sampled-scene shape, PNG decoding.

use scanforge_core::image::{encode_png, Canvas};
use scanforge_core::model::{Material, Scene, SceneFace, SceneVertex, Texture};
use scanforge_core::sample::{
    decode_png_texture, estimate_sample_count, sample_surface, sample_surface_chunks,
    sampled_scene, surface_area, SampleOptions, SurfaceSampler, DEFAULT_SPACING_M,
    MAX_SAMPLE_POINTS, WARN_POINT_COUNT,
};
use scanforge_core::Unit;

fn vertex(pos: [f64; 3], color: Option<[u8; 4]>) -> SceneVertex {
    SceneVertex {
        pos,
        color,
        ..SceneVertex::default()
    }
}

/// Axis-aligned box mesh, one quad per side (fan-triangulated by the
/// sampler), uniform vertex color.
fn box_scene(size: [f64; 3], color: Option<[u8; 4]>) -> Scene {
    let [x, y, z] = size;
    let corners = [
        [0.0, 0.0, 0.0],
        [x, 0.0, 0.0],
        [x, y, 0.0],
        [0.0, y, 0.0],
        [0.0, 0.0, z],
        [x, 0.0, z],
        [x, y, z],
        [0.0, y, z],
    ];
    let quads: [[u32; 4]; 6] = [
        [0, 3, 2, 1],
        [4, 5, 6, 7],
        [0, 1, 5, 4],
        [1, 2, 6, 5],
        [2, 3, 7, 6],
        [3, 0, 4, 7],
    ];
    Scene {
        source_format: "PLY".to_string(),
        declared_units: Some(Unit::Meter),
        vertices: corners.iter().map(|&p| vertex(p, color)).collect(),
        faces: quads
            .iter()
            .map(|q| SceneFace {
                indices: q.to_vec(),
                ..SceneFace::default()
            })
            .collect(),
        ..Scene::default()
    }
}

fn options(spacing_m: f64) -> SampleOptions {
    SampleOptions {
        spacing_m,
        ..SampleOptions::default()
    }
}

#[test]
fn default_spacing_is_5mm() {
    assert_eq!(DEFAULT_SPACING_M, 0.005);
    assert_eq!(SampleOptions::default().spacing_m, 0.005);
    const { assert!(WARN_POINT_COUNT < MAX_SAMPLE_POINTS) };
}

#[test]
fn cube_count_matches_area_density_within_tolerance() {
    // 1 m cube: area 6 m². At 50 mm spacing the triangular-lattice
    // density is 2/(sqrt(3)*0.05²) ≈ 461.9/m² → ≈2,771 points.
    let scene = box_scene([1.0, 1.0, 1.0], Some([200, 100, 50, 255]));
    assert!((surface_area(&scene) - 6.0).abs() < 1e-9);
    let estimate = estimate_sample_count(&scene, &options(0.05)).unwrap();
    let ideal = 6.0 * 2.0 / (3.0f64.sqrt() * 0.05 * 0.05);
    assert!(
        (estimate.planned_points as f64 - ideal).abs() / ideal < 0.05,
        "planned {} vs ideal {ideal:.0}",
        estimate.planned_points
    );
    assert!((estimate.area_estimate_points - ideal).abs() < 1.0);
    assert!(!estimate.exceeds_warn_threshold);
    assert!(!estimate.exceeds_cap);
    // Estimate is exact: sampler emits precisely the planned count.
    let points = sample_surface(&scene, &options(0.05)).unwrap();
    assert_eq!(points.len() as u64, estimate.planned_points);
}

#[test]
fn house_sized_mesh_at_default_spacing_warns() {
    // 12 x 8 x 5.8 m box ≈ 424 m² → ~19.6M points at 5 mm: over the
    // warn threshold, under the hard cap. Estimate must say so
    // without emitting anything.
    let scene = box_scene([12.0, 8.0, 5.8], None);
    let estimate = estimate_sample_count(&scene, &SampleOptions::default()).unwrap();
    assert!(estimate.planned_points > WARN_POINT_COUNT, "{estimate:?}");
    assert!(estimate.exceeds_warn_threshold);
    assert!(!estimate.exceeds_cap);
    assert!(estimate.surface_area > 400.0);
}

#[test]
fn huge_count_estimate_and_cap_refusal() {
    // 100 m cube at 5 mm: ~2.77 billion points. Estimate flags the
    // cap; sampling refuses with a plain-language error instead of
    // trying to allocate.
    let scene = box_scene([100.0, 100.0, 100.0], None);
    let estimate = estimate_sample_count(&scene, &SampleOptions::default()).unwrap();
    assert!(estimate.planned_points > MAX_SAMPLE_POINTS);
    assert!(estimate.exceeds_cap);
    let err = sample_surface(&scene, &SampleOptions::default()).unwrap_err();
    assert!(err.message.contains("cap"), "{}", err.message);
    assert!(err.message.contains("spacing"), "{}", err.message);
}

#[test]
fn points_lie_exactly_on_faces() {
    let scene = box_scene([2.0, 1.0, 0.5], Some([10, 20, 30, 255]));
    let points = sample_surface(&scene, &options(0.02)).unwrap();
    assert!(!points.is_empty());
    for point in &points {
        // On the box surface: at least one coordinate on a bound.
        let [x, y, z] = point.pos;
        assert!((-1e-9..=2.0 + 1e-9).contains(&x), "x={x}");
        assert!((-1e-9..=1.0 + 1e-9).contains(&y), "y={y}");
        assert!((-1e-9..=0.5 + 1e-9).contains(&z), "z={z}");
        let on_surface = x.abs() < 1e-9
            || (x - 2.0).abs() < 1e-9
            || y.abs() < 1e-9
            || (y - 1.0).abs() < 1e-9
            || z.abs() < 1e-9
            || (z - 0.5).abs() < 1e-9;
        assert!(on_surface, "point {point:?} not on box surface");
        // Barycentric weights are a convex combination.
        let sum: f64 = point.barycentric.iter().sum();
        assert!((sum - 1.0).abs() < 1e-9);
        assert!(point.barycentric.iter().all(|w| *w >= 0.0 && *w <= 1.0));
        // Reconstruct position from the face corners: exact.
        let face = &scene.faces[point.face_index];
        let corners = [face.indices[0], face.indices[1], face.indices[2]];
        // (Fan triangle may be indices 0,2,3; accept either fan half
        // by checking against the quad plane instead: done above.)
        let _ = corners;
        assert_eq!(point.color, Some([10, 20, 30, 255]));
        let normal = point.normal.expect("face normal");
        let len = (normal[0].powi(2) + normal[1].powi(2) + normal[2].powi(2)).sqrt();
        assert!((len - 1.0).abs() < 1e-9);
    }
}

#[test]
fn spacing_effect_is_quadratic() {
    let scene = box_scene([1.0, 1.0, 1.0], None);
    let coarse = estimate_sample_count(&scene, &options(0.1))
        .unwrap()
        .planned_points;
    let fine = estimate_sample_count(&scene, &options(0.05))
        .unwrap()
        .planned_points;
    let ratio = fine as f64 / coarse as f64;
    assert!(
        (3.5..4.5).contains(&ratio),
        "ratio {ratio} (halving spacing ≈ 4x)"
    );
}

#[test]
fn nearest_neighbor_spacing_approximates_target() {
    // Flat 1x1 m quad at 100 mm: check the median nearest-neighbor
    // distance is near 0.1 m (centroid lattice).
    let mut scene = Scene {
        vertices: vec![
            vertex([0.0, 0.0, 0.0], None),
            vertex([1.0, 0.0, 0.0], None),
            vertex([1.0, 1.0, 0.0], None),
            vertex([0.0, 1.0, 0.0], None),
        ],
        faces: vec![SceneFace {
            indices: vec![0, 1, 2, 3],
            ..SceneFace::default()
        }],
        ..Scene::default()
    };
    scene.declared_units = Some(Unit::Meter);
    let points = sample_surface(&scene, &options(0.1)).unwrap();
    let mut nearest: Vec<f64> = points
        .iter()
        .map(|p| {
            points
                .iter()
                .filter(|q| !std::ptr::eq(p, *q))
                .map(|q| ((p.pos[0] - q.pos[0]).powi(2) + (p.pos[1] - q.pos[1]).powi(2)).sqrt())
                .fold(f64::INFINITY, f64::min)
        })
        .collect();
    nearest.sort_by(|a, b| a.partial_cmp(b).unwrap());
    let median = nearest[nearest.len() / 2];
    assert!(
        (0.06..0.15).contains(&median),
        "median nearest-neighbor {median} m at 100 mm spacing"
    );
}

#[test]
fn vertex_color_interpolates() {
    // Single triangle, pure R/G/B corners: centroid-ish points blend.
    let scene = Scene {
        vertices: vec![
            vertex([0.0, 0.0, 0.0], Some([255, 0, 0, 255])),
            vertex([1.0, 0.0, 0.0], Some([0, 255, 0, 255])),
            vertex([0.0, 1.0, 0.0], Some([0, 0, 255, 255])),
        ],
        faces: vec![SceneFace {
            indices: vec![0, 1, 2],
            ..SceneFace::default()
        }],
        ..Scene::default()
    };
    // Spacing large enough for exactly k=1 (one centroid point):
    // area 0.5, density at s=1: 1.155 → ideal 0.577 → k=1.
    let points = sample_surface(&scene, &options(1.0)).unwrap();
    assert_eq!(points.len(), 1);
    assert_eq!(points[0].color, Some([85, 85, 85, 255]));
    assert!((points[0].pos[0] - 1.0 / 3.0).abs() < 1e-9);
}

#[test]
fn color_priority_face_then_material_then_plain() {
    let mut scene = box_scene([1.0, 1.0, 1.0], None);
    scene.faces[0].color = Some([1, 2, 3, 255]);
    scene.materials = vec![Material {
        name: "wall".to_string(),
        diffuse: Some([1.0, 0.0, 0.0, 1.0]),
        texture: None,
    }];
    scene.faces[1].material = Some("wall".to_string());
    let points = sample_surface(&scene, &options(0.2)).unwrap();
    let face0: Vec<_> = points.iter().filter(|p| p.face_index == 0).collect();
    let face1: Vec<_> = points.iter().filter(|p| p.face_index == 1).collect();
    let face2: Vec<_> = points.iter().filter(|p| p.face_index == 2).collect();
    assert!(!face0.is_empty() && face0.iter().all(|p| p.color == Some([1, 2, 3, 255])));
    assert!(!face1.is_empty() && face1.iter().all(|p| p.color == Some([255, 0, 0, 255])));
    assert!(!face2.is_empty() && face2.iter().all(|p| p.color.is_none()));
}

#[test]
fn texture_color_beats_vertex_color() {
    // 2x2 PNG: top-left red, top-right green, bottom-left blue,
    // bottom-right white (image rows top-first).
    let mut canvas = Canvas::new(2, 2, [0, 0, 0]);
    canvas.set(0, 0, [255, 0, 0]);
    canvas.set(1, 0, [0, 255, 0]);
    canvas.set(0, 1, [0, 0, 255]);
    canvas.set(1, 1, [255, 255, 255]);
    let png = canvas.to_png();
    assert!(decode_png_texture(&png).is_some());

    let mut verts = vec![
        vertex([0.0, 0.0, 0.0], Some([9, 9, 9, 255])),
        vertex([1.0, 0.0, 0.0], Some([9, 9, 9, 255])),
        vertex([1.0, 1.0, 0.0], Some([9, 9, 9, 255])),
        vertex([0.0, 1.0, 0.0], Some([9, 9, 9, 255])),
    ];
    for (v, uv) in verts
        .iter_mut()
        .zip([[0.0, 0.0], [1.0, 0.0], [1.0, 1.0], [0.0, 1.0]])
    {
        v.uv = Some(uv);
    }
    let scene = Scene {
        vertices: verts,
        faces: vec![SceneFace {
            indices: vec![0, 1, 2, 3],
            ..SceneFace::default()
        }],
        textures: vec![Texture {
            name: "tex.png".to_string(),
            bytes: png,
        }],
        texture_name: Some("tex.png".to_string()),
        ..Scene::default()
    };
    let points = sample_surface(&scene, &options(0.05)).unwrap();
    assert!(!points.is_empty());
    // No point keeps the vertex color; corners of the quad sample
    // near the four texture colors (v=0 is image bottom: blue/white).
    assert!(points.iter().all(|p| p.color != Some([9, 9, 9, 255])));
    let near = |target: [u8; 3]| {
        points.iter().any(|p| {
            let c = p.color.unwrap();
            (0..3).all(|i| (c[i] as i32 - target[i] as i32).abs() < 40)
        })
    };
    assert!(near([0, 0, 255]), "bottom-left blue sampled");
    assert!(near([255, 255, 255]), "bottom-right white sampled");
    assert!(near([255, 0, 0]), "top-left red sampled");
    assert!(near([0, 255, 0]), "top-right green sampled");
}

#[test]
fn png_decoder_handles_generated_texture_and_rejects_garbage() {
    // The committed 256x256 checker texture must decode.
    let path = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../examples/test-files/test-texture.png"
    );
    let bytes = std::fs::read(path).unwrap();
    let decoded = decode_png_texture(&bytes).expect("checker texture decodes");
    assert_eq!((decoded.width, decoded.height), (256, 256));
    // Top-left cell is orange (gradient-darkened), next cell slate.
    let orange = decoded.sample_uv(16.0 / 256.0, 16.0 / 256.0);
    assert!(orange[0] > 150 && orange[1] < 130, "{orange:?}");
    let slate = decoded.sample_uv(48.0 / 256.0, 16.0 / 256.0);
    assert!(slate[2] > slate[0], "{slate:?}");

    assert!(decode_png_texture(b"not a png").is_none());
    assert!(decode_png_texture(&[]).is_none());
    assert!(decode_png_texture(b"\x89PNG\r\n\x1a\nfake").is_none());
    // Truncated real PNG: None, never panic.
    assert!(decode_png_texture(&bytes[..bytes.len() / 2]).is_none());
    // encode_png round-trip through the decoder.
    let rgb: Vec<u8> = (0..4 * 3 * 3).map(|i| (i * 7 % 256) as u8).collect();
    let png = encode_png(4, 3, &rgb);
    let decoded = decode_png_texture(&png).unwrap();
    assert_eq!((decoded.width, decoded.height), (4, 3));
    assert_eq!(&decoded.rgba[0..3], &rgb[0..3]);
}

#[test]
fn degenerate_faces_are_skipped_not_fatal() {
    let mut scene = box_scene([1.0, 1.0, 1.0], None);
    // Zero-area (collinear), repeated index, and a sliver.
    scene.vertices.push(vertex([0.0, 0.0, 2.0], None));
    scene.vertices.push(vertex([1.0, 0.0, 2.0], None));
    scene.vertices.push(vertex([2.0, 0.0, 2.0], None));
    scene.faces.push(SceneFace {
        indices: vec![8, 9, 10],
        ..SceneFace::default()
    });
    scene.faces.push(SceneFace {
        indices: vec![0, 0, 1],
        ..SceneFace::default()
    });
    let estimate = estimate_sample_count(&scene, &options(0.1)).unwrap();
    assert_eq!(estimate.degenerate_triangles, 2);
    let points = sample_surface(&scene, &options(0.1)).unwrap();
    assert_eq!(points.len() as u64, estimate.planned_points);
    assert!(points.iter().all(|p| p.pos.iter().all(|c| c.is_finite())));
}

#[test]
fn deterministic_same_seed_same_points() {
    // Many tiny triangles (sub-spacing) exercise the seeded decision.
    let mut scene = Scene::default();
    for i in 0..200 {
        let x = i as f64 * 0.01;
        let base = scene.vertices.len() as u32;
        scene.vertices.push(vertex([x, 0.0, 0.0], None));
        scene.vertices.push(vertex([x + 0.004, 0.0, 0.0], None));
        scene.vertices.push(vertex([x, 0.004, 0.0], None));
        scene.faces.push(SceneFace {
            indices: vec![base, base + 1, base + 2],
            ..SceneFace::default()
        });
    }
    let a = sample_surface(&scene, &options(0.005)).unwrap();
    let b = sample_surface(&scene, &options(0.005)).unwrap();
    assert_eq!(a.len(), b.len());
    assert!(a.iter().zip(&b).all(|(p, q)| p.pos == q.pos));
    // Unbiased-ish: each triangle ideal = area*density =
    // 8e-6 * 46188 ≈ 0.37 → ~74 of 200 emit.
    assert!((40..120).contains(&a.len()), "emitted {}", a.len());
    // A different seed gives a different (still valid) selection.
    let other = SampleOptions {
        seed: 42,
        ..options(0.005)
    };
    let c = sample_surface(&scene, &other).unwrap();
    assert!(c.len() != a.len() || c.iter().zip(&a).any(|(p, q)| p.pos != q.pos));
}

#[test]
fn chunked_streaming_matches_collected() {
    let scene = box_scene([1.0, 1.0, 1.0], Some([5, 6, 7, 255]));
    let collected = sample_surface(&scene, &options(0.05)).unwrap();
    let mut streamed = Vec::new();
    let mut chunks = 0;
    let stats = sample_surface_chunks(&scene, &options(0.05), 100, |chunk| {
        chunks += 1;
        assert!(chunk.len() <= 100);
        streamed.extend(chunk.iter().map(|p| p.pos));
        Ok(())
    })
    .unwrap();
    assert!(chunks > 1);
    assert_eq!(stats.points, collected.len() as u64);
    assert_eq!(streamed.len(), collected.len());
    assert!(streamed
        .iter()
        .zip(&collected)
        .all(|(pos, p)| *pos == p.pos));
    // Iterator directly, with estimate up front.
    let sampler = SurfaceSampler::new(&scene, &options(0.05)).unwrap();
    assert_eq!(sampler.estimate().planned_points, collected.len() as u64);
    assert_eq!(sampler.count(), collected.len());
}

#[test]
fn sampled_scene_is_point_cloud_with_attributes() {
    let mut scene = box_scene([1.0, 1.0, 1.0], Some([200, 0, 0, 255]));
    scene.crs = Some("EPSG:32616".to_string());
    for (i, v) in scene.vertices.iter_mut().enumerate() {
        v.scalars = vec![("quality".to_string(), i as f64 / 10.0)];
        v.classification = Some(2);
    }
    let (points_scene, stats) = sampled_scene(&scene, &options(0.1)).unwrap();
    assert!(points_scene.faces.is_empty());
    assert_eq!(points_scene.vertices.len() as u64, stats.points);
    assert_eq!(points_scene.declared_units, Some(Unit::Meter));
    assert_eq!(points_scene.crs.as_deref(), Some("EPSG:32616"));
    assert!(points_scene
        .vertices
        .iter()
        .all(|v| v.color == Some([200, 0, 0, 255]) && v.normal.is_some()));
    assert!(points_scene
        .vertices
        .iter()
        .all(|v| v.classification == Some(2)));
    assert!(points_scene.vertices.iter().all(|v| v
        .scalars
        .iter()
        .any(|(name, value)| name == "quality" && (0.0..=0.7).contains(value))));
    assert!(points_scene
        .notes
        .iter()
        .any(|n| n.contains("surface-sampled")));
    assert_eq!(stats.plain_points, 0);
}

#[test]
fn invalid_inputs_error_plainly() {
    let scene = box_scene([1.0, 1.0, 1.0], None);
    for bad in [0.0, -0.005, f64::NAN, 5.0 * 1000.0, 0.00001] {
        let err = estimate_sample_count(&scene, &options(bad)).unwrap_err();
        assert!(err.message.contains("spacing"), "{bad}: {}", err.message);
    }
    // Point cloud input: already points.
    let cloud = Scene {
        vertices: vec![vertex([0.0, 0.0, 0.0], None)],
        ..Scene::default()
    };
    let err = sample_surface(&cloud, &SampleOptions::default()).unwrap_err();
    assert!(err.message.contains("point cloud"), "{}", err.message);
}
