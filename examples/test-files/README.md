# ScanForge test files

Known-size test models. All dimensions below are exact, so any
conversion or view can be checked against them in AutoCAD or by the
dimension labels ScanForge draws.

## Files

| File | Type | Units | True overall size |
|---|---|---|---|
| `test-house-mesh-meters.ply` | Mesh, colored, interior partitions + door gaps, chimney | meters | 12.0 wide × 8.0 deep × 5.8 high (walls 3.0, roof ridge 5.0) |
| `test-house-points-meters.ply` | Point cloud (200,533 points, binary), colored | meters | 12.0 × 8.0 × 5.8 |
| `test-rotated-box-meters.ply` | Mesh, one color per face, rotated 30° about Z | meters | 10.0 × 6.0 × 4.0 |
| `test-cube-10ft.ply` | Mesh cube | feet | 10 × 10 × 10 ft |
| `test-house-mesh-meters.obj` | Mesh, vertex colors (OBJ) | meters | 12.0 × 8.0 × 5.8 |
| `test-house-points-meters.e57` | Point cloud, 2,005 points, colored (E57) | meters | 12.0 × 8.0 × 5.8 |
| `test-house-points-meters.las` | Point cloud, 2,005 points, colored (LAS 1.4) | meters (not declared in file) | 12.0 × 8.0 × 5.8 |
| `test-house-points-meters.laz` | Same cloud, LASzip-compressed (LAZ) | meters (not declared in file) | 12.0 × 8.0 × 5.8 |
| `test-house-mesh-meters.glb` | Mesh, vertex colors (GLB) | meters | 12.0 × 8.0 × 5.8 |
| `test-textured-box-meters.obj` (+`.mtl`, `test-texture.png`) | Textured box, UV+normals+MTL; texture is a 256×256 orange/slate checker with diagonal gradient | meters | 2.0 × 1.0 × 1.0 |
| `meshlab-quality-mesh.ply` | MeshLab-style mesh: vertex normals+RGBA+`quality` scalar field, face `quality` | meters | 2.0 × 1.0 × 0.5 |
| `meshlab-points.ply` | MeshLab-style point cloud (20 points), normals+RGBA+`quality` | meters | 2.0 × 1.5 × 0 |
| `meshlab-groups.obj` (+`.mtl`, `meshlab-texture.png`) | MeshLab-style OBJ: `g` groups, `usemtl` materials, vt/vn, `map_Kd` texture | meters | 2.0 × 1.0 × 1.0 |
| `meshlab-mesh.glb` | Hand-built GLB (independent of ScanForge): vertex colors, UVs, material, embedded texture | meters | 2.0 × 1.0 × 0.5 |

## Conversion tests

Every conversion creates a job folder beside the input —
`<name>_scanforge/` containing the destination package files and
`scanforge-report.txt` (default: AutoCAD package = DXF + E57 + report);
views create `<name>_views/` with the view files and report.

Keep scale (label only) — DXF measures 12 × 8 × 5.8, units = meters:

    scanforge test-house-mesh-meters.ply -u m

Declared units — the house files declare `units: meters` in their
headers, so no `-u` is needed; output is unchanged (meters) and
ScanForge prints `Units: meters (declared in file) — output unchanged.`:

    scanforge test-house-mesh-meters.ply

Convert scale — DXF measures 39.37 × 26.25 × 19.03 ft, units = feet
(an explicit `-u` overrides the file's declaration):

    scanforge test-house-mesh-meters.ply -u m:ft

Point cloud, same expectations (POINT entities in the DXF):

    scanforge test-house-points-meters.ply -u m:ft

Feet to meters — DXF measures 3.048 × 3.048 × 3.048 m:

    scanforge test-cube-10ft.ply -u ft:m

Reduce test — roughly half the points/faces kept:

    scanforge test-house-points-meters.ply -u m -r 50%

## Views tests

Six views + section, dimensions in feet. Expect overall exactly
39.37 ft wide × 26.25 ft deep × 19.03 ft high (12.0 × 8.0 × 5.8 m;
the colored marker panels sit flush in the wall planes, so they do
not enlarge the bounding box). Title, dimension lines, and scale
bar sit in margin bands around the house, never over it. The section at 4 ft
should show the interior partitions and door gaps as a floor plan;
the top view should show the roof and chimney (roof plan):

    scanforge views test-house-mesh-meters.ply -u m:ft --section 4

Same in meters, section at 1.2 m:

    scanforge views test-house-mesh-meters.ply -u m --section 1.2

Point-cloud views (projected points, no edges):

    scanforge views test-house-points-meters.ply -u m:ft --section 4

Auto-align test — the box is rotated 30°, so this proves PCA
alignment. Expect dimensions 10 × 6 × 4 m
(32.81 × 19.69 × 13.12 ft with `-u m:ft`), faces square to the
page, one color per face so front/back/left/right are identifiable:

    scanforge views test-rotated-box-meters.ply -u m

## Help / error tests

    scanforge -?
    scanforge views -?
    scanforge test-house-mesh-meters.ply            (declared units: meters, output unchanged)
    scanforge some-undeclared.ply                   (missing --units error; every file here declares units)
    scanforge test-house-mesh-meters.ply --unit m   (did-you-mean --units)
    scanforge test-house-mesh-meters.ply -u furlongs (invalid unit error)

## Identifying the six views (house files)

Each view has a unique colored marker, so all six can be told apart
and checked against the file name:

| View | Marker |
|---|---|
| Front | Red door + red square panel left of the door |
| Back | Two blue window panels, no door |
| Left | Green triangle window in the gable |
| Right | Yellow square gable window + yellow garage panel |
| Top | Roof with purple dormer (front slope) + chimney near the right end |
| Bottom | Orange X across the floor |

Note: ScanForge auto-aligns and cannot know which facade you call
"front" — if front/back (or left/right) come out swapped versus this
table, the markers make that immediately visible; that is the known
PCA ambiguity, not a rendering error. The rotated box is color-coded
per face for the same check.

## Hub / destination tests (Stage B)

    scanforge inspect test-house-mesh-meters.obj
    scanforge convert test-house-mesh-meters.obj --to 3dsmax -u m
    scanforge convert test-house-points-meters.e57 --to recap
    scanforge convert test-house-points-meters.las --to autocad -u m
    scanforge convert test-house-mesh-meters.ply -f dxf,obj,glb,e57,las

Expect each job folder to contain the package files plus
`scanforge-report.txt` naming anything not convertible.

## Thorough all-input tests

See [TEST-GUIDE.md](TEST-GUIDE.md): every input format × every
destination package, per-format expectations (LAS/E57 points-only
with 5 mm-default surface sampling of meshes, AutoCAD DXF/RCP
only, OBJ unitless vs GLB meters, attributes CSV sidecar meaning),
MeshLab source files, views from every format, help-button
checks, units, reduce, batch, and error cases, with expected
results and rough output sizes.

## Regenerating these fixtures

`python3 scripts/generate-test-fixtures.py` rebuilds the texture
and the MeshLab reference fixtures deterministically (stdlib
only). `--derived --scanforge <binary>` also regenerates the
house OBJ/MTL/GLB/E57/LAS fixtures from ScanForge itself (LAZ via
laspy) — only from a build that passes the independent-reader
validation (`tests/independent/validate_outputs.py`, also a CI
job): ezdxf, pye57/libE57Format, laspy/lazrs, pygltflib, and
trimesh read the outputs back and assert counts/bounds/colors.
