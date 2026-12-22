//! Surface sampling: mesh -> point cloud at a target point spacing.
//!
//! Photogrammetry meshes (Metashape, MeshLab, Geomagic) often need to
//! become point clouds for the point-only destinations (ReCap E57/LAS,
//! AutoCAD point clouds via RCP). This module samples points directly
//! on the mesh surface — every emitted point lies exactly on a face
//! (barycentric interpolation, never projected or snapped) — at an
//! approximately uniform spacing, carrying per-point color.
//!
//! ## Method (deterministic, no RNG stream to drift)
//!
//! Each face is fan-triangulated. For a triangle of area `A` and
//! target spacing `s` (meters; the caller scales the scene to meters
//! first — the hub does), the ideal point count for a triangular
//! lattice with nearest-neighbor spacing `s` is
//! `n = A * 2 / (sqrt(3) * s^2)`. The triangle is subdivided into
//! `k^2` congruent sub-triangles and one point is emitted at each
//! upward sub-triangle centroid (`k(k+1)/2` points, `k` chosen so
//! the count matches `n`). Those centroids form a triangular
//! lattice with spacing `edge / k` — exactly `s` for an equilateral
//! triangle — and are strictly inside the face, so adjacent faces
//! never duplicate points along shared edges/vertices. Density
//! therefore honors the spacing on average for any triangle shape;
//! skinny triangles get the right count with less uniform local
//! spacing (a known, documented trade).
//!
//! Triangles much smaller than the spacing (`n < 0.5`, common in
//! dense photogrammetry meshes at 5 mm) emit their centroid with
//! probability `n`, decided by a seeded hash of the face index —
//! deterministic for a given [`SampleOptions::seed`], unbiased in
//! total, and stable across runs/platforms (integer hash only).
//!
//! ## Color priority (per point)
//!
//! 1. Texture sample (UV interpolated, image bilinearly sampled)
//!    when the face/vertices carry UVs and a decodable PNG texture
//!    is present in the scene;
//! 2. Vertex color, barycentrically interpolated;
//! 3. Face color;
//! 4. Material diffuse color;
//! 5. `None` (plain point; writers use their default).
//!
//! JPEG textures are not decoded (the core crate is zero-dependency;
//! a JPEG decoder is out of scope) — such faces fall through to
//! vertex/face/material color and the caller should note it. PNG
//! decoding here covers 8/16-bit gray, RGB, RGBA, gray+alpha, and
//! palette, non-interlaced; anything else also falls through.
//!
//! ## Memory
//!
//! [`SurfaceSampler`] is a lazy iterator: it precomputes one small
//! plan record per triangle (plus decoded textures) and yields points
//! one at a time, so a caller can stream millions of points into a
//! writer with bounded memory. [`sample_surface_chunks`] wraps it
//! with a chunk callback; [`sample_surface`] collects into a `Vec`
//! for small jobs; [`sampled_scene`] builds a point-cloud [`Scene`]
//! the hub writers consume directly.
//!
//! ## Counts, warnings, caps
//!
//! [`estimate_sample_count`] runs the exact planning pass (no points
//! emitted) so a front-end can show the count before converting —
//! at the 5 mm default a house-sized mesh is ~14 million points, so
//! the estimate is not optional UX. Estimates flag
//! [`WARN_POINT_COUNT`] (show a warning / confirm) and the hard cap
//! [`MAX_SAMPLE_POINTS`] (sampling refuses beyond it; raise
//! [`SampleOptions::max_points`] explicitly to override).

use std::collections::HashMap;

use crate::error::{PlyError, Result};
use crate::model::{basename, Scene, SceneVertex};

/// Default surface-sampling spacing: 5 mm.
pub const DEFAULT_SPACING_M: f64 = 0.005;
/// Point count above which front-ends should warn/confirm before
/// sampling (at 5 mm this is roughly 22 m² of surface; LAS/E57
/// outputs run to hundreds of MB beyond it).
pub const WARN_POINT_COUNT: u64 = 10_000_000;
/// Hard cap on sampled points unless the caller raises
/// [`SampleOptions::max_points`]. Refusing beats an accidental
/// multi-gigabyte output / OOM.
pub const MAX_SAMPLE_POINTS: u64 = 100_000_000;
/// Smallest accepted spacing (0.1 mm). Below this the count explodes
/// quadratically and the spacing is under scanner noise anyway.
pub const MIN_SPACING_M: f64 = 0.0001;
/// Largest accepted spacing (10 m). Above this "sampling" a building
/// yields a handful of points; almost certainly a unit mistake.
pub const MAX_SPACING_M: f64 = 10.0;

/// Options for surface sampling.
#[derive(Debug, Clone)]
pub struct SampleOptions {
    /// Target nearest-neighbor point spacing, in meters. The scene
    /// must already be in meters (hub unit scaling happens before
    /// sampling; this module never guesses units).
    pub spacing_m: f64,
    /// Seed for the deterministic sub-spacing-triangle decision.
    /// Same seed + same mesh = identical points, every run.
    pub seed: u64,
    /// Refuse to sample when the planned count exceeds this.
    pub max_points: u64,
    /// Texture V convention: `true` (default) means UV `v = 0` is
    /// the bottom of the image (OBJ/PLY convention). Set `false`
    /// for glTF/GLB-sourced UVs, where `v = 0` is the top.
    pub flip_texture_v: bool,
}

impl Default for SampleOptions {
    fn default() -> Self {
        SampleOptions {
            spacing_m: DEFAULT_SPACING_M,
            seed: 0x5CA1_F09E,
            max_points: MAX_SAMPLE_POINTS,
            flip_texture_v: true,
        }
    }
}

/// One sampled point, exactly on its source face.
#[derive(Debug, Clone)]
pub struct SampledPoint {
    /// Position (scene units — meters when the caller scaled first).
    pub pos: [f64; 3],
    /// RGBA color per the module priority list, or `None` (plain).
    pub color: Option<[u8; 4]>,
    /// Unit normal: interpolated vertex normals when present, else
    /// the face normal.
    pub normal: Option<[f64; 3]>,
    /// Index of the source face in `scene.faces`.
    pub face_index: usize,
    /// Barycentric weights within the (fan) triangle, summing to 1.
    pub barycentric: [f64; 3],
    /// Classification: face value, else the dominant corner's.
    pub classification: Option<i64>,
    /// Interpolated per-vertex scalar fields (e.g. MeshLab
    /// `quality`), in first-seen name order.
    pub scalars: Vec<(String, f64)>,
}

/// Pre-flight count estimate (exact plan, no points emitted).
#[derive(Debug, Clone)]
pub struct SampleEstimate {
    /// Exact number of points the sampler will emit for these
    /// options (deterministic, seed included).
    pub planned_points: u64,
    /// Area-formula approximation `area * 2/(sqrt(3) s^2)`, for
    /// explaining the count; differs from `planned_points` by the
    /// per-triangle subdivision quantization.
    pub area_estimate_points: f64,
    /// Total mesh surface area (m² when the scene is in meters).
    pub surface_area: f64,
    /// Fan triangles considered (polygons count per fan triangle).
    pub triangle_count: usize,
    /// Degenerate (zero-area / repeated-index) triangles skipped.
    pub degenerate_triangles: usize,
    /// `planned_points > WARN_POINT_COUNT` — warn/confirm in UI.
    pub exceeds_warn_threshold: bool,
    /// `planned_points > options.max_points` — sampling will refuse.
    pub exceeds_cap: bool,
}

/// Outcome counters from a sampling run.
#[derive(Debug, Clone, Default)]
pub struct SampleStats {
    /// Points emitted.
    pub points: u64,
    /// Fan triangles sampled from.
    pub triangle_count: usize,
    /// Degenerate triangles skipped.
    pub degenerate_triangles: usize,
    /// Total mesh surface area.
    pub surface_area: f64,
    /// Points that got texture color (priority 1).
    pub textured_points: u64,
    /// Points with no color at all (plain).
    pub plain_points: u64,
}

/// Validate spacing/options and scene shape shared by all entries.
fn validate_options(scene: &Scene, options: &SampleOptions) -> Result<()> {
    if !options.spacing_m.is_finite()
        || options.spacing_m < MIN_SPACING_M
        || options.spacing_m > MAX_SPACING_M
    {
        return Err(PlyError::invalid_option(format!(
            "Surface sampling spacing must be between {} mm and {} m \
             (got {} m). The default is 5 mm; spacing is in meters, so \
             check for a unit mix-up (5 means 5 m, not 5 mm).",
            MIN_SPACING_M * 1000.0,
            MAX_SPACING_M,
            options.spacing_m
        )));
    }
    if scene.faces.is_empty() {
        return Err(PlyError::invalid_input(
            "Surface sampling needs a mesh, but this input is a point \
             cloud (no faces). It is already points — convert it \
             directly without sampling."
                .to_string(),
        ));
    }
    scene.validate("mesh")
}

/// One planned fan triangle.
struct TriPlan {
    face_index: usize,
    /// Corner vertex indices.
    corners: [usize; 3],
    /// Subdivision `k`: emit `k(k+1)/2` upward-centroid points.
    /// `k == 0` means
    /// emit the single centroid only when `emit_centroid` (the
    /// seeded sub-spacing decision), else emit nothing.
    k: u64,
    emit_centroid: bool,
}

/// Planning pass shared by estimate + sampler: exact counts, area,
/// degenerate tally. Pure arithmetic over faces — no allocation
/// beyond the plan vector (skipped when `keep_plans` is false).
fn plan(
    scene: &Scene,
    options: &SampleOptions,
    keep_plans: bool,
) -> (Vec<TriPlan>, SampleEstimate) {
    let density = 2.0 / (3.0f64.sqrt() * options.spacing_m * options.spacing_m);
    let mut plans: Vec<TriPlan> = Vec::new();
    let mut planned: u64 = 0;
    let mut area_total = 0.0f64;
    let mut triangles = 0usize;
    let mut degenerate = 0usize;

    for (face_index, face) in scene.faces.iter().enumerate() {
        if face.indices.len() < 3 {
            degenerate += 1;
            continue;
        }
        // Fan triangulation: (0, i, i+1).
        for i in 1..face.indices.len() - 1 {
            triangles += 1;
            let corners = [
                face.indices[0] as usize,
                face.indices[i] as usize,
                face.indices[i + 1] as usize,
            ];
            if corners[0] == corners[1] || corners[1] == corners[2] || corners[0] == corners[2] {
                degenerate += 1;
                continue;
            }
            let a = scene.vertices[corners[0]].pos;
            let b = scene.vertices[corners[1]].pos;
            let c = scene.vertices[corners[2]].pos;
            let area = triangle_area(a, b, c);
            if area.partial_cmp(&0.0) != Some(std::cmp::Ordering::Greater) || !area.is_finite() {
                degenerate += 1;
                continue;
            }
            area_total += area;
            let ideal = area * density;
            let (k, emit_centroid, count) = if ideal < 0.5 {
                // Sub-spacing triangle: seeded stochastic rounding.
                let emit = hash_unit(options.seed, face_index as u64, i as u64) < ideal;
                (0, emit, u64::from(emit))
            } else {
                // Solve k(k+1)/2 = ideal for k.
                let k = (((8.0 * ideal + 1.0).sqrt() - 1.0) / 2.0).round().max(1.0) as u64;
                (k, false, k.saturating_mul(k + 1) / 2)
            };
            planned = planned.saturating_add(count);
            if keep_plans && count > 0 {
                plans.push(TriPlan {
                    face_index,
                    corners,
                    k,
                    emit_centroid,
                });
            }
        }
    }

    let estimate = SampleEstimate {
        planned_points: planned,
        area_estimate_points: area_total * density,
        surface_area: area_total,
        triangle_count: triangles,
        degenerate_triangles: degenerate,
        exceeds_warn_threshold: planned > WARN_POINT_COUNT,
        exceeds_cap: planned > options.max_points,
    };
    (plans, estimate)
}

/// Estimate the sampled point count without emitting points. This is
/// the exact planned count (same deterministic plan the sampler
/// follows), so a UI can quote it and warn above
/// [`WARN_POINT_COUNT`] before any work happens.
pub fn estimate_sample_count(scene: &Scene, options: &SampleOptions) -> Result<SampleEstimate> {
    validate_options(scene, options)?;
    Ok(plan(scene, options, false).1)
}

/// Total mesh surface area (fan-triangulated; degenerate faces
/// contribute 0). Scene units squared — m² for a meter scene.
pub fn surface_area(scene: &Scene) -> f64 {
    let mut total = 0.0;
    for face in &scene.faces {
        if face.indices.len() < 3 {
            continue;
        }
        for i in 1..face.indices.len() - 1 {
            let (a, b, c) = (
                scene.vertices.get(face.indices[0] as usize),
                scene.vertices.get(face.indices[i] as usize),
                scene.vertices.get(face.indices[i + 1] as usize),
            );
            if let (Some(a), Some(b), Some(c)) = (a, b, c) {
                let area = triangle_area(a.pos, b.pos, c.pos);
                if area.is_finite() {
                    total += area;
                }
            }
        }
    }
    total
}

fn triangle_area(a: [f64; 3], b: [f64; 3], c: [f64; 3]) -> f64 {
    let u = [b[0] - a[0], b[1] - a[1], b[2] - a[2]];
    let v = [c[0] - a[0], c[1] - a[1], c[2] - a[2]];
    let cross = [
        u[1] * v[2] - u[2] * v[1],
        u[2] * v[0] - u[0] * v[2],
        u[0] * v[1] - u[1] * v[0],
    ];
    0.5 * (cross[0] * cross[0] + cross[1] * cross[1] + cross[2] * cross[2]).sqrt()
}

fn face_normal(a: [f64; 3], b: [f64; 3], c: [f64; 3]) -> Option<[f64; 3]> {
    let u = [b[0] - a[0], b[1] - a[1], b[2] - a[2]];
    let v = [c[0] - a[0], c[1] - a[1], c[2] - a[2]];
    let cross = [
        u[1] * v[2] - u[2] * v[1],
        u[2] * v[0] - u[0] * v[2],
        u[0] * v[1] - u[1] * v[0],
    ];
    normalize(cross)
}

fn normalize(v: [f64; 3]) -> Option<[f64; 3]> {
    let len = (v[0] * v[0] + v[1] * v[1] + v[2] * v[2]).sqrt();
    if len > 0.0 && len.is_finite() {
        Some([v[0] / len, v[1] / len, v[2] / len])
    } else {
        None
    }
}

/// Deterministic hash -> [0, 1). SplitMix64 finalizer over the seed
/// and indices; integer-only, identical on every platform.
fn hash_unit(seed: u64, face_index: u64, fan_index: u64) -> f64 {
    let mut z = seed
        ^ face_index.wrapping_mul(0x9E37_79B9_7F4A_7C15)
        ^ fan_index.wrapping_mul(0xBF58_476D_1CE4_E5B9);
    z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
    z ^= z >> 31;
    // Top 53 bits -> [0, 1).
    (z >> 11) as f64 / (1u64 << 53) as f64
}

/// Lazy surface-sampling iterator (bounded memory: one plan record
/// per emitting triangle plus decoded textures).
///
/// Construct with [`SurfaceSampler::new`] (validates + plans +
/// enforces the cap), then iterate. [`SurfaceSampler::estimate`]
/// gives the exact count before iterating.
pub struct SurfaceSampler<'a> {
    scene: &'a Scene,
    options: SampleOptions,
    plans: Vec<TriPlan>,
    estimate: SampleEstimate,
    /// Decoded PNG textures by basename.
    textures: HashMap<String, DecodedTexture>,
    /// Fallback texture (scene-declared / first decodable).
    default_texture: Option<String>,
    // Iteration state.
    plan_idx: usize,
    /// Sub-triangle lattice coordinates within the current plan.
    i: u64,
    j: u64,
    centroid_done: bool,
    emitted: u64,
    textured: u64,
    plain: u64,
}

impl<'a> SurfaceSampler<'a> {
    /// Validate, plan, decode textures, and enforce the point cap.
    pub fn new(scene: &'a Scene, options: &SampleOptions) -> Result<SurfaceSampler<'a>> {
        validate_options(scene, options)?;
        let (plans, estimate) = plan(scene, options, true);
        if estimate.exceeds_cap {
            return Err(PlyError::invalid_option(format!(
                "Sampling at {} mm spacing would produce about {} points, \
                 beyond the {} point cap. Increase the spacing (count \
                 falls with the square: double the spacing, quarter the \
                 points) or raise the cap explicitly.",
                options.spacing_m * 1000.0,
                crate::convert::thousands(estimate.planned_points),
                crate::convert::thousands(options.max_points)
            )));
        }
        // Decode every PNG texture once; JPEG/other bytes simply do
        // not decode and color falls through the priority list.
        let mut textures: HashMap<String, DecodedTexture> = HashMap::new();
        for texture in &scene.textures {
            if let Some(decoded) = decode_png_texture(&texture.bytes) {
                textures.insert(basename(&texture.name), decoded);
            }
        }
        let default_texture = scene
            .texture_name
            .as_ref()
            .map(|n| basename(n))
            .filter(|n| textures.contains_key(n))
            .or_else(|| {
                // Single-texture scenes: use it for UV faces even
                // when no material names it.
                if textures.len() == 1 {
                    textures.keys().next().cloned()
                } else {
                    None
                }
            });
        Ok(SurfaceSampler {
            scene,
            options: options.clone(),
            plans,
            estimate,
            textures,
            default_texture,
            plan_idx: 0,
            i: 0,
            j: 0,
            centroid_done: false,
            emitted: 0,
            textured: 0,
            plain: 0,
        })
    }

    /// Exact planned count / area / thresholds for this sampler.
    pub fn estimate(&self) -> &SampleEstimate {
        &self.estimate
    }

    /// Counters so far (complete once the iterator is exhausted).
    pub fn stats(&self) -> SampleStats {
        SampleStats {
            points: self.emitted,
            triangle_count: self.estimate.triangle_count,
            degenerate_triangles: self.estimate.degenerate_triangles,
            surface_area: self.estimate.surface_area,
            textured_points: self.textured,
            plain_points: self.plain,
        }
    }

    /// Texture for a face: its material's texture if decodable,
    /// else the scene default.
    fn texture_for(&self, face_index: usize) -> Option<&DecodedTexture> {
        let face = &self.scene.faces[face_index];
        if let Some(material_name) = &face.material {
            if let Some(material) = self
                .scene
                .materials
                .iter()
                .find(|m| &m.name == material_name)
            {
                if let Some(texture) = &material.texture {
                    if let Some(decoded) = self.textures.get(&basename(texture)) {
                        return Some(decoded);
                    }
                }
            }
        }
        self.default_texture
            .as_ref()
            .and_then(|name| self.textures.get(name))
    }

    /// Build the point at barycentric weights `w` on a planned
    /// triangle: position, color (priority list), normal,
    /// classification, interpolated scalars.
    fn point_at(&mut self, plan_idx: usize, w: [f64; 3]) -> SampledPoint {
        let plan = &self.plans[plan_idx];
        let face_index = plan.face_index;
        let corners = plan.corners;
        let face = &self.scene.faces[face_index];
        let verts: [&SceneVertex; 3] = [
            &self.scene.vertices[corners[0]],
            &self.scene.vertices[corners[1]],
            &self.scene.vertices[corners[2]],
        ];
        let mut pos = [0.0; 3];
        for axis in 0..3 {
            pos[axis] =
                w[0] * verts[0].pos[axis] + w[1] * verts[1].pos[axis] + w[2] * verts[2].pos[axis];
        }

        // 1. Texture. UVs: per-corner face texcoords (mapped
        // through the fan: corner 0, then face positions) win over
        // per-vertex UVs.
        let mut color: Option<[u8; 4]> = None;
        let uv = self.corner_uvs(face_index, corners).map(|uvs| {
            [
                w[0] * uvs[0][0] + w[1] * uvs[1][0] + w[2] * uvs[2][0],
                w[0] * uvs[0][1] + w[1] * uvs[1][1] + w[2] * uvs[2][1],
            ]
        });
        if let (Some(uv), Some(texture)) = (uv, self.texture_for(face_index)) {
            let v = if self.options.flip_texture_v {
                1.0 - uv[1]
            } else {
                uv[1]
            };
            color = Some(texture.sample_uv(uv[0], v));
            self.textured += 1;
        }
        // 2. Vertex color interpolated (all three corners colored;
        // a partially colored triangle falls through rather than
        // inventing the missing corners).
        if color.is_none() {
            if let (Some(c0), Some(c1), Some(c2)) = (verts[0].color, verts[1].color, verts[2].color)
            {
                color = Some(interp_color([c0, c1, c2], w));
            }
        }
        // 3. Face color. 4. Material diffuse. 5. Plain (None).
        if color.is_none() {
            color = face.color;
        }
        if color.is_none() {
            if let Some(material_name) = &face.material {
                if let Some(material) = self
                    .scene
                    .materials
                    .iter()
                    .find(|m| &m.name == material_name)
                {
                    if let Some(diffuse) = material.diffuse {
                        color = Some([
                            channel(diffuse[0]),
                            channel(diffuse[1]),
                            channel(diffuse[2]),
                            channel(diffuse[3]),
                        ]);
                    }
                }
            }
        }
        if color.is_none() {
            self.plain += 1;
        }

        // Normal: interpolated vertex normals, else face normal.
        let normal = match (verts[0].normal, verts[1].normal, verts[2].normal) {
            (Some(n0), Some(n1), Some(n2)) => normalize([
                w[0] * n0[0] + w[1] * n1[0] + w[2] * n2[0],
                w[0] * n0[1] + w[1] * n1[1] + w[2] * n2[1],
                w[0] * n0[2] + w[1] * n1[2] + w[2] * n2[2],
            ])
            .or_else(|| face_normal(verts[0].pos, verts[1].pos, verts[2].pos)),
            _ => face_normal(verts[0].pos, verts[1].pos, verts[2].pos),
        };

        // Classification: face value, else dominant corner's.
        let dominant = if w[0] >= w[1] && w[0] >= w[2] {
            0
        } else if w[1] >= w[2] {
            1
        } else {
            2
        };
        let classification = face.classification.or(verts[dominant].classification);

        // Scalar fields interpolated (union of corner names).
        let mut scalars: Vec<(String, f64)> = Vec::new();
        for (ci, vert) in verts.iter().enumerate() {
            for (name, _) in &vert.scalars {
                if !scalars.iter().any(|(n, _)| n == name) {
                    let value = (0..3)
                        .map(|k| {
                            w[k] * verts[k]
                                .scalars
                                .iter()
                                .find(|(n, _)| n == name)
                                .map(|(_, v)| *v)
                                .unwrap_or(0.0)
                        })
                        .sum();
                    let _ = ci;
                    scalars.push((name.clone(), value));
                }
            }
        }

        SampledPoint {
            pos,
            color,
            normal,
            face_index,
            barycentric: w,
            classification,
            scalars,
        }
    }

    /// UVs for the three fan corners, if the face/vertices carry
    /// them. Face texcoords are indexed by face position: corner 0
    /// is face position 0; the other corners are found by matching
    /// vertex index (first match — exact for triangles, the common
    /// case; quad fans share the diagonal correctly).
    fn corner_uvs(&self, face_index: usize, corners: [usize; 3]) -> Option<[[f64; 2]; 3]> {
        let face = &self.scene.faces[face_index];
        if face.texcoords.len() == face.indices.len() && !face.texcoords.is_empty() {
            let mut uvs = [[0.0; 2]; 3];
            for (slot, &vertex) in corners.iter().enumerate() {
                let position = face
                    .indices
                    .iter()
                    .position(|&idx| idx as usize == vertex)?;
                uvs[slot] = face.texcoords[position];
            }
            return Some(uvs);
        }
        let uvs = [
            self.scene.vertices[corners[0]].uv?,
            self.scene.vertices[corners[1]].uv?,
            self.scene.vertices[corners[2]].uv?,
        ];
        Some(uvs)
    }
}

impl Iterator for SurfaceSampler<'_> {
    type Item = SampledPoint;

    fn next(&mut self) -> Option<SampledPoint> {
        loop {
            let plan = self.plans.get(self.plan_idx)?;
            if plan.k == 0 {
                // Seeded centroid of a sub-spacing triangle (plans
                // only exist when the seeded decision said emit).
                debug_assert!(plan.emit_centroid);
                if self.centroid_done {
                    self.plan_idx += 1;
                    self.centroid_done = false;
                    continue;
                }
                self.centroid_done = true;
                self.emitted += 1;
                let idx = self.plan_idx;
                return Some(self.point_at(idx, [1.0 / 3.0; 3]));
            }
            let k = plan.k as f64;
            // Upward sub-triangles: i + j <= k - 1, centroid at
            // u = (3i+1)/3k, v = (3j+1)/3k (triangular lattice).
            if self.i + self.j < plan.k {
                let (i, j) = (self.i as f64, self.j as f64);
                let u = (3.0 * i + 1.0) / (3.0 * k);
                let v = (3.0 * j + 1.0) / (3.0 * k);
                self.j += 1;
                if self.i + self.j >= plan.k {
                    self.i += 1;
                    self.j = 0;
                }
                self.emitted += 1;
                let idx = self.plan_idx;
                return Some(self.point_at(idx, [1.0 - u - v, u, v]));
            }
            // Plan exhausted.
            self.plan_idx += 1;
            self.i = 0;
            self.j = 0;
        }
    }
}

fn interp_color(colors: [[u8; 4]; 3], w: [f64; 3]) -> [u8; 4] {
    let mut out = [0u8; 4];
    for ch in 0..4 {
        let value =
            w[0] * colors[0][ch] as f64 + w[1] * colors[1][ch] as f64 + w[2] * colors[2][ch] as f64;
        out[ch] = value.round().clamp(0.0, 255.0) as u8;
    }
    out
}

fn channel(value: f64) -> u8 {
    (value.clamp(0.0, 1.0) * 255.0).round() as u8
}

/// Sample into a `Vec` (small/medium jobs; the cap still applies).
pub fn sample_surface(scene: &Scene, options: &SampleOptions) -> Result<Vec<SampledPoint>> {
    let sampler = SurfaceSampler::new(scene, options)?;
    let mut points = Vec::with_capacity(
        usize::try_from(sampler.estimate().planned_points).unwrap_or(usize::MAX),
    );
    points.extend(sampler);
    Ok(points)
}

/// Sample in chunks through a callback (bounded memory streaming
/// into a writer). `chunk_size` 0 means 8192. The callback may
/// return an error to abort.
pub fn sample_surface_chunks<F>(
    scene: &Scene,
    options: &SampleOptions,
    chunk_size: usize,
    mut sink: F,
) -> Result<SampleStats>
where
    F: FnMut(&[SampledPoint]) -> Result<()>,
{
    let mut sampler = SurfaceSampler::new(scene, options)?;
    let chunk_size = if chunk_size == 0 { 8192 } else { chunk_size };
    let mut chunk: Vec<SampledPoint> = Vec::with_capacity(chunk_size);
    for point in &mut sampler {
        chunk.push(point);
        if chunk.len() >= chunk_size {
            sink(&chunk)?;
            chunk.clear();
        }
    }
    if !chunk.is_empty() {
        sink(&chunk)?;
    }
    Ok(sampler.stats())
}

/// Sample into a point-cloud [`Scene`] the hub writers consume
/// directly (E57/LAS/DXF points/GLB points/OBJ `p`). Carries color,
/// normal, classification, interpolated scalar fields, and the
/// source scene's units/CRS/comments; faces/materials/textures are
/// dropped (points have none) and a note records the sampling.
pub fn sampled_scene(scene: &Scene, options: &SampleOptions) -> Result<(Scene, SampleStats)> {
    let mut sampler = SurfaceSampler::new(scene, options)?;
    let mut out = Scene {
        source_format: scene.source_format.clone(),
        declared_units: scene.declared_units,
        crs: scene.crs.clone(),
        comments: scene.comments.clone(),
        fields: scene.fields.clone(),
        ..Scene::default()
    };
    out.vertices
        .reserve(usize::try_from(sampler.estimate().planned_points).unwrap_or(usize::MAX));
    for point in &mut sampler {
        out.vertices.push(SceneVertex {
            pos: point.pos,
            color: point.color,
            normal: point.normal,
            classification: point.classification,
            scalars: point.scalars,
            ..SceneVertex::default()
        });
    }
    let stats = sampler.stats();
    out.notes.push(format!(
        "surface-sampled from mesh at {} mm spacing: {} points on {} \
         triangles ({} degenerate skipped), surface area {:.3} m²",
        options.spacing_m * 1000.0,
        crate::convert::thousands(stats.points),
        crate::convert::thousands(stats.triangle_count as u64),
        stats.degenerate_triangles,
        stats.surface_area
    ));
    Ok((out, stats))
}

// ---------------------------------------------------------------------------
// Minimal PNG decoder (texture color sampling only).
//
// The core crate is zero-dependency, so sampling a texture needs a
// hand-written decoder. Scope: non-interlaced PNG, bit depth 8 or 16,
// color types gray / RGB / palette / gray+alpha / RGBA, all five
// scanline filters, DEFLATE (stored / fixed / dynamic Huffman).
// Anything outside that returns None and color falls through the
// priority list — never an error, never a panic on hostile bytes
// (dimension/pixel caps, checked lengths throughout).
// ---------------------------------------------------------------------------

/// A decoded texture image (RGBA8, row-major, row 0 = image top).
#[derive(Debug, Clone)]
pub struct DecodedTexture {
    /// Width in pixels.
    pub width: u32,
    /// Height in pixels.
    pub height: u32,
    /// RGBA bytes, `width * height * 4`.
    pub rgba: Vec<u8>,
}

impl DecodedTexture {
    /// Bilinear sample at UV. `u` wraps (repeat), `v` is measured
    /// from the image top here — callers flip for their convention
    /// (see [`SampleOptions::flip_texture_v`]). Out-of-range and
    /// non-finite coordinates are clamped/wrapped safely.
    pub fn sample_uv(&self, u: f64, v_from_top: f64) -> [u8; 4] {
        if self.width == 0 || self.height == 0 {
            return [255, 255, 255, 255];
        }
        let u = if u.is_finite() {
            u.rem_euclid(1.0)
        } else {
            0.0
        };
        let v = if v_from_top.is_finite() {
            v_from_top.rem_euclid(1.0)
        } else {
            0.0
        };
        let x = u * self.width as f64 - 0.5;
        let y = v * self.height as f64 - 0.5;
        let x0 = x.floor();
        let y0 = y.floor();
        let fx = x - x0;
        let fy = y - y0;
        let wrap =
            |value: f64, size: u32| -> usize { (value as i64).rem_euclid(size as i64) as usize };
        let (xa, xb) = (wrap(x0, self.width), wrap(x0 + 1.0, self.width));
        let (ya, yb) = (wrap(y0, self.height), wrap(y0 + 1.0, self.height));
        let px = |xx: usize, yy: usize| -> [f64; 4] {
            let i = (yy * self.width as usize + xx) * 4;
            [
                self.rgba[i] as f64,
                self.rgba[i + 1] as f64,
                self.rgba[i + 2] as f64,
                self.rgba[i + 3] as f64,
            ]
        };
        let (p00, p10, p01, p11) = (px(xa, ya), px(xb, ya), px(xa, yb), px(xb, yb));
        let mut out = [0u8; 4];
        for ch in 0..4 {
            let top = p00[ch] * (1.0 - fx) + p10[ch] * fx;
            let bottom = p01[ch] * (1.0 - fx) + p11[ch] * fx;
            out[ch] = (top * (1.0 - fy) + bottom * fy).round().clamp(0.0, 255.0) as u8;
        }
        out
    }
}

/// Decode PNG bytes to RGBA, or `None` when the image is outside the
/// supported subset / corrupt / not PNG. Never panics.
pub fn decode_png_texture(bytes: &[u8]) -> Option<DecodedTexture> {
    const SIGNATURE: &[u8; 8] = b"\x89PNG\r\n\x1a\n";
    if bytes.len() < 8 || &bytes[..8] != SIGNATURE {
        return None;
    }
    let mut pos = 8usize;
    let (mut width, mut height) = (0u32, 0u32);
    let (mut bit_depth, mut color_type, mut interlace) = (0u8, 0u8, 0u8);
    let mut palette: Vec<[u8; 3]> = Vec::new();
    let mut trns: Vec<u8> = Vec::new();
    let mut idat: Vec<u8> = Vec::new();
    let mut seen_ihdr = false;
    while pos + 8 <= bytes.len() {
        let len = u32::from_be_bytes(bytes[pos..pos + 4].try_into().ok()?) as usize;
        let kind = &bytes[pos + 4..pos + 8];
        let data_start = pos + 8;
        let data_end = data_start.checked_add(len)?;
        if data_end + 4 > bytes.len() {
            return None;
        }
        let data = &bytes[data_start..data_end];
        match kind {
            b"IHDR" => {
                if len != 13 {
                    return None;
                }
                width = u32::from_be_bytes(data[0..4].try_into().ok()?);
                height = u32::from_be_bytes(data[4..8].try_into().ok()?);
                bit_depth = data[8];
                color_type = data[9];
                interlace = data[12];
                seen_ihdr = true;
            }
            b"PLTE" => {
                palette = data.as_chunks::<3>().0.to_vec();
            }
            b"tRNS" => trns = data.to_vec(),
            b"IDAT" => {
                if idat.len().saturating_add(len) > 512 * 1024 * 1024 {
                    return None;
                }
                idat.extend_from_slice(data);
            }
            b"IEND" => break,
            _ => {}
        }
        pos = data_end + 4; // skip CRC (sampling tolerates; not verified)
    }
    if !seen_ihdr || interlace != 0 {
        return None;
    }
    // Caps: textures beyond 16k / 64 Mpx are not sampled (memory).
    if width == 0 || height == 0 || width > 16384 || height > 16384 {
        return None;
    }
    let pixels = (width as u64).checked_mul(height as u64)?;
    if pixels > 64 * 1024 * 1024 {
        return None;
    }
    let channels: usize = match color_type {
        0 => 1, // gray
        2 => 3, // RGB
        3 => 1, // palette index
        4 => 2, // gray + alpha
        6 => 4, // RGBA
        _ => return None,
    };
    if bit_depth != 8 && bit_depth != 16 {
        return None;
    }
    if color_type == 3 && (palette.is_empty() || bit_depth != 8) {
        return None;
    }
    let bytes_per_sample = (bit_depth / 8) as usize;
    let bpp = channels * bytes_per_sample; // bytes per pixel (filter unit)
    let row_bytes = width as usize * bpp;
    let expected = (row_bytes + 1).checked_mul(height as usize)?;
    let raw = inflate_zlib(&idat, expected)?;
    if raw.len() < expected {
        return None;
    }
    // Un-filter scanlines.
    let mut rows: Vec<u8> = Vec::with_capacity(row_bytes * height as usize);
    for y in 0..height as usize {
        let src = &raw[y * (row_bytes + 1)..(y + 1) * (row_bytes + 1)];
        let filter = src[0];
        let line = &src[1..];
        let prev_start = rows.len().saturating_sub(row_bytes);
        let mut row = vec![0u8; row_bytes];
        for x in 0..row_bytes {
            let left = if x >= bpp { row[x - bpp] } else { 0 };
            let up = if y > 0 { rows[prev_start + x] } else { 0 };
            let up_left = if y > 0 && x >= bpp {
                rows[prev_start + x - bpp]
            } else {
                0
            };
            let value = match filter {
                0 => line[x],
                1 => line[x].wrapping_add(left),
                2 => line[x].wrapping_add(up),
                3 => line[x].wrapping_add(((left as u16 + up as u16) / 2) as u8),
                4 => line[x].wrapping_add(paeth(left, up, up_left)),
                _ => return None,
            };
            row[x] = value;
        }
        rows.extend_from_slice(&row);
    }
    // Expand to RGBA8 (16-bit: high byte).
    let sample = |row: &[u8], pixel: usize, channel: usize| -> u8 {
        row[(pixel * channels + channel) * bytes_per_sample]
    };
    let mut rgba = Vec::with_capacity(pixels as usize * 4);
    for y in 0..height as usize {
        let row = &rows[y * row_bytes..(y + 1) * row_bytes];
        for x in 0..width as usize {
            let pixel: [u8; 4] = match color_type {
                0 => {
                    let g = sample(row, x, 0);
                    [g, g, g, 255]
                }
                2 => [sample(row, x, 0), sample(row, x, 1), sample(row, x, 2), 255],
                3 => {
                    let index = sample(row, x, 0) as usize;
                    let rgb = palette.get(index).copied().unwrap_or([0, 0, 0]);
                    let alpha = trns.get(index).copied().unwrap_or(255);
                    [rgb[0], rgb[1], rgb[2], alpha]
                }
                4 => {
                    let g = sample(row, x, 0);
                    [g, g, g, sample(row, x, 1)]
                }
                _ => [
                    sample(row, x, 0),
                    sample(row, x, 1),
                    sample(row, x, 2),
                    sample(row, x, 3),
                ],
            };
            rgba.extend_from_slice(&pixel);
        }
    }
    Some(DecodedTexture {
        width,
        height,
        rgba,
    })
}

fn paeth(a: u8, b: u8, c: u8) -> u8 {
    let (a, b, c) = (a as i32, b as i32, c as i32);
    let p = a + b - c;
    let (pa, pb, pc) = ((p - a).abs(), (p - b).abs(), (p - c).abs());
    if pa <= pb && pa <= pc {
        a as u8
    } else if pb <= pc {
        b as u8
    } else {
        c as u8
    }
}

/// Inflate a zlib stream (2-byte header + DEFLATE + Adler32, the
/// Adler is not verified — sampling tolerates). Output is capped at
/// `expected` (+ slack); `None` on any structural problem.
fn inflate_zlib(data: &[u8], expected: usize) -> Option<Vec<u8>> {
    if data.len() < 2 {
        return None;
    }
    let mut reader = BitReader::new(&data[2..]);
    let mut out: Vec<u8> = Vec::with_capacity(expected.min(64 * 1024 * 1024));
    let cap = expected.saturating_add(1024);
    loop {
        let final_block = reader.bits(1)?;
        let block_type = reader.bits(2)?;
        match block_type {
            0 => {
                reader.align_byte();
                let len = reader.bytes(2)? as usize;
                let nlen = reader.bytes(2)? as usize;
                if len != (!nlen & 0xFFFF) {
                    return None;
                }
                for _ in 0..len {
                    out.push(reader.bytes(1)? as u8);
                    if out.len() > cap {
                        return None;
                    }
                }
            }
            1 | 2 => {
                let (literal, distance) = if block_type == 1 {
                    (fixed_huffman(), fixed_distance())
                } else {
                    dynamic_huffman(&mut reader)?
                };
                loop {
                    let symbol = literal.decode(&mut reader)?;
                    match symbol {
                        0..=255 => {
                            out.push(symbol as u8);
                            if out.len() > cap {
                                return None;
                            }
                        }
                        256 => break,
                        257..=285 => {
                            let (base, extra) = LENGTH_TABLE[(symbol - 257) as usize];
                            let length = base as usize + reader.bits(extra)? as usize;
                            let dist_symbol = distance.decode(&mut reader)?;
                            if dist_symbol > 29 {
                                return None;
                            }
                            let (dbase, dextra) = DISTANCE_TABLE[dist_symbol as usize];
                            let dist = dbase as usize + reader.bits(dextra)? as usize;
                            if dist == 0 || dist > out.len() {
                                return None;
                            }
                            let start = out.len() - dist;
                            for i in 0..length {
                                let byte = out[start + i];
                                out.push(byte);
                                if out.len() > cap {
                                    return None;
                                }
                            }
                        }
                        _ => return None,
                    }
                }
            }
            _ => return None,
        }
        if final_block == 1 {
            break;
        }
    }
    Some(out)
}

const LENGTH_TABLE: [(u16, u32); 29] = [
    (3, 0),
    (4, 0),
    (5, 0),
    (6, 0),
    (7, 0),
    (8, 0),
    (9, 0),
    (10, 0),
    (11, 1),
    (13, 1),
    (15, 1),
    (17, 1),
    (19, 2),
    (23, 2),
    (27, 2),
    (31, 2),
    (35, 3),
    (43, 3),
    (51, 3),
    (59, 3),
    (67, 4),
    (83, 4),
    (99, 4),
    (115, 4),
    (131, 5),
    (163, 5),
    (195, 5),
    (227, 5),
    (258, 0),
];
const DISTANCE_TABLE: [(u16, u32); 30] = [
    (1, 0),
    (2, 0),
    (3, 0),
    (4, 0),
    (5, 1),
    (7, 1),
    (9, 2),
    (13, 2),
    (17, 3),
    (25, 3),
    (33, 4),
    (49, 4),
    (65, 5),
    (97, 5),
    (129, 6),
    (193, 6),
    (257, 7),
    (385, 7),
    (513, 8),
    (769, 8),
    (1025, 9),
    (1537, 9),
    (2049, 10),
    (3073, 10),
    (4097, 11),
    (6145, 11),
    (8193, 12),
    (12289, 12),
    (16385, 13),
    (24577, 13),
];

struct BitReader<'a> {
    data: &'a [u8],
    pos: usize,
    bit_buf: u32,
    bit_len: u32,
}

impl<'a> BitReader<'a> {
    fn new(data: &'a [u8]) -> Self {
        BitReader {
            data,
            pos: 0,
            bit_buf: 0,
            bit_len: 0,
        }
    }
    fn bits(&mut self, count: u32) -> Option<u32> {
        while self.bit_len < count {
            let byte = *self.data.get(self.pos)?;
            self.pos += 1;
            self.bit_buf |= (byte as u32) << self.bit_len;
            self.bit_len += 8;
        }
        let value = if count == 0 {
            0
        } else {
            self.bit_buf & ((1u32 << count) - 1)
        };
        self.bit_buf >>= count;
        self.bit_len -= count;
        Some(value)
    }
    fn align_byte(&mut self) {
        let drop = self.bit_len % 8;
        self.bit_buf >>= drop;
        self.bit_len -= drop;
    }
    /// Read whole bytes (after alignment; drains the bit buffer
    /// first so stored blocks work mid-stream).
    fn bytes(&mut self, count: usize) -> Option<u32> {
        let mut value = 0u32;
        for i in 0..count {
            let byte = self.bits(8)?;
            value |= byte << (8 * i);
        }
        Some(value)
    }
}

/// Canonical Huffman decoder built from code lengths.
struct Huffman {
    /// (code, length, symbol) sorted by (length, code).
    entries: Vec<(u32, u32, u16)>,
    max_len: u32,
}

impl Huffman {
    fn from_lengths(lengths: &[u8]) -> Option<Huffman> {
        let max_len = *lengths.iter().max().unwrap_or(&0) as u32;
        if max_len == 0 || max_len > 15 {
            return None;
        }
        // Canonical assignment (RFC 1951 §3.2.2).
        let mut bl_count = [0u32; 16];
        for &len in lengths {
            if len > 0 {
                bl_count[len as usize] += 1;
            }
        }
        let mut next_code = [0u32; 16];
        let mut code = 0u32;
        for bits in 1..16 {
            code = (code + bl_count[bits - 1]) << 1;
            next_code[bits] = code;
        }
        let mut entries = Vec::new();
        for (symbol, &len) in lengths.iter().enumerate() {
            if len > 0 {
                entries.push((next_code[len as usize], len as u32, symbol as u16));
                next_code[len as usize] += 1;
            }
        }
        entries.sort_by_key(|&(c, l, _)| (l, c));
        Some(Huffman { entries, max_len })
    }

    fn decode(&self, reader: &mut BitReader) -> Option<u16> {
        let mut code = 0u32;
        for len in 1..=self.max_len {
            code = (code << 1) | reader.bits(1)?;
            // Entries are sorted by (length, code); binary search
            // the slice of this length via partition points.
            let start = self.entries.partition_point(|&(_, l, _)| l < len);
            let end = self.entries.partition_point(|&(_, l, _)| l <= len);
            if let Ok(found) = self.entries[start..end].binary_search_by_key(&code, |&(c, _, _)| c)
            {
                return Some(self.entries[start + found].2);
            }
        }
        None
    }
}

fn fixed_huffman() -> Huffman {
    let mut lengths = [0u8; 288];
    lengths[0..144].fill(8);
    lengths[144..256].fill(9);
    lengths[256..280].fill(7);
    lengths[280..288].fill(8);
    Huffman::from_lengths(&lengths).expect("fixed table is valid")
}

fn fixed_distance() -> Huffman {
    Huffman::from_lengths(&[5u8; 30]).expect("fixed table is valid")
}

fn dynamic_huffman(reader: &mut BitReader) -> Option<(Huffman, Huffman)> {
    let hlit = reader.bits(5)? as usize + 257;
    let hdist = reader.bits(5)? as usize + 1;
    let hclen = reader.bits(4)? as usize + 4;
    if hlit > 288 || hdist > 32 {
        return None;
    }
    const ORDER: [usize; 19] = [
        16, 17, 18, 0, 8, 7, 9, 6, 10, 5, 11, 4, 12, 3, 13, 2, 14, 1, 15,
    ];
    let mut code_lengths = [0u8; 19];
    for &index in ORDER.iter().take(hclen) {
        code_lengths[index] = reader.bits(3)? as u8;
    }
    let code_huffman = Huffman::from_lengths(&code_lengths)?;
    let total = hlit + hdist;
    let mut lengths: Vec<u8> = Vec::with_capacity(total);
    while lengths.len() < total {
        let symbol = code_huffman.decode(reader)?;
        match symbol {
            0..=15 => lengths.push(symbol as u8),
            16 => {
                let repeat = reader.bits(2)? as usize + 3;
                let last = *lengths.last()?;
                if lengths.len() + repeat > total {
                    return None;
                }
                lengths.extend(std::iter::repeat_n(last, repeat));
            }
            17 => {
                let repeat = reader.bits(3)? as usize + 3;
                if lengths.len() + repeat > total {
                    return None;
                }
                lengths.extend(std::iter::repeat_n(0, repeat));
            }
            18 => {
                let repeat = reader.bits(7)? as usize + 11;
                if lengths.len() + repeat > total {
                    return None;
                }
                lengths.extend(std::iter::repeat_n(0, repeat));
            }
            _ => return None,
        }
    }
    let literal = Huffman::from_lengths(&lengths[..hlit])?;
    let distance = Huffman::from_lengths(&lengths[hlit..])?;
    Some((literal, distance))
}
