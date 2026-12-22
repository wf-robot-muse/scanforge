# ScanForge thorough test guide — all input options (v1.3.0)

Test everything at once. Every house file is the same known model:
**12.0 × 8.0 × 5.8 m** (walls 3.0, ridge 5.0, chimney top 5.8).
In feet: **39.37 × 26.25 × 19.03 ft**. Any conversion that does not
measure that in the destination app is a failure — report it.

New in v1.3.0, specifically to test: **surface sampling** (mesh →
point cloud at 5 mm default spacing for E57/LAS), **MeshLab source
files** (`meshlab-*`, quality scalar fields / groups / materials),
**views from every input format** (not just PLY), and outputs
validated by independent readers (ezdxf / libE57Format / laspy /
pygltflib / trimesh in CI — the E57 file ReCap rejected in v1.2.0
is the reason that gate exists).

## 0. Help buttons first (GUI + web)

1. Open ScanForge (double-click `ScanForge.exe`, or the web version).
2. Click **? Help** (side rail, or top-right **?** in a narrow
   window). Expect: Help modal opens, all topics listed, × and
   Close both dismiss it, Esc dismisses it.
3. Click every **ⓘ** beside File, Destination, Units, and in
   More options. Expect: a modal with that section's topic.
   Hovering must NOT open anything (click/tap only).
4. CLI: `scanforge -?` prints the same help with examples;
   `scanforge -V` prints the version (expect 1.3.0).

## 1. Input inventory — metadata line per file

GUI/web: drop each file in and read the one-line metadata under
the File card. CLI equivalent: `scanforge inspect <file>`.
Expected (counts/dims exact; wording may vary slightly):

| File | Expected metadata |
|---|---|
| `test-house-mesh-meters.ply` | mesh · 133 vertices · 65 faces · 12.0 × 8.0 × 5.8 m · units: meters · vertex color · no lighting |
| `test-house-points-meters.ply` | point cloud · 200,533 vertices · 12.0 × 8.0 × 5.8 m · units: meters · vertex color |
| `test-rotated-box-meters.ply` | mesh · 10 × 6 × 4 m box (rotated 30°) |
| `test-cube-10ft.ply` | mesh · 10 ft cube |
| `test-house-mesh-meters.obj` (+`.mtl`) | mesh · 12.0 × 8.0 × 5.8 m · units: meters · vertex color + materials |
| `test-textured-box-meters.obj` (+`.mtl`, `test-texture.png`) | mesh · 2.0 × 1.0 × 1.0 m · normals · UV + texture (256×256 orange/slate checker) |
| `test-house-mesh-meters.glb` | mesh · 12.0 × 8.0 × 5.8 m · vertex color |
| `test-house-points-meters.e57` | point cloud · 2,005 points · 12.0 × 8.0 × 5.8 m · vertex color · GPS |
| `test-house-points-meters.las` | point cloud · 2,005 points · 12.0 × 8.0 × 5.8 · vertex color · classification · GPS |
| `test-house-points-meters.laz` | **identical to the .las line** (LAZ decompresses to the same points) |
| `meshlab-quality-mesh.ply` | mesh · 8 vertices · 12 faces · 2.0 × 1.0 × 0.5 m · vertex color · normals · fields include `vertex.quality` and `face.quality` |
| `meshlab-points.ply` | point cloud · 20 points · 2.0 × 1.5 × 0 m · vertex color · normals · `quality` field |
| `meshlab-groups.obj` (+`.mtl`, `meshlab-texture.png`) | mesh · 2 faces · UV + texture · 2 materials (wall/roof) |
| `meshlab-mesh.glb` | mesh · 8 vertices · 12 faces · 2.0 × 1.0 × 0.5 m · vertex color · UV + texture |

Batch inspect, all at once:

    scanforge inspect test-house-mesh-meters.ply test-house-points-meters.ply test-house-mesh-meters.obj test-textured-box-meters.obj test-house-mesh-meters.glb test-house-points-meters.e57 test-house-points-meters.las test-house-points-meters.laz meshlab-quality-mesh.ply meshlab-points.ply meshlab-groups.obj meshlab-mesh.glb

## 2. What each output format actually contains (read first)

Plain expectations per format — most "failures" are format limits,
and the job report (`scanforge-report.txt`) must name each one:

- **DXF** — mesh stays a mesh (polyface/3DFACE, true color,
  classification layers, scalar fields as XDATA); point cloud
  becomes POINT entities. Texture via a MATERIAL object + image
  sidecar (fragile in AutoCAD — report what you see). Units are
  declared in the header (INSUNITS): a meters DXF measures
  12 × 8 × 5.8, a feet DXF 39.37 × 26.25 × 19.03.
- **E57** — **points only, never faces.** A mesh input is
  surface-sampled into points (section 4). Color, classification,
  intensity, GPS, and scalar fields (e.g. MeshLab `quality`, as a
  custom prototype field) are carried. Always meters (E57 has no
  unit declaration; ScanForge scales to meters and says so).
- **LAS** — **points only, never faces** (mesh sampled as above).
  Color, classification, intensity, GPS carried; arbitrary scalar
  fields go to the attributes CSV sidecar (below), not into the
  LAS. LAS declares its units in the file (GeoKey linear units):
  coordinates are written in the job's output units and declared
  as such — check the destination app reads the declaration.
- **LAZ** — input only. ScanForge reads LAZ (streaming LASzip
  decompression) but writes LAS; compress afterwards if needed.
- **OBJ (+MTL+texture)** — **mesh only in practice**: faces,
  materials, UVs, normals, vertex colors in the `v` lines.
  A point-cloud input becomes `p` point elements, which most
  mesh apps (3ds Max included) ignore or import as helpers —
  for points in Max use the LAS/E57 instead (Max Point Cloud
  object). **OBJ is unitless**: coordinates are written as-is;
  the importing app's unit setting decides the size. ScanForge
  writes a `# units:` comment and the report states the units —
  set Max's import units to match or the house will be 12 units
  of whatever Max assumes.
- **GLB** — mesh (or points) with vertex color, normals, UVs,
  materials, embedded texture. **GLB is always meters** by
  specification: ScanForge scales to meters regardless of job
  units, and the report says so. 3ds Max imports it at true size.
- **Attributes CSV sidecar** (`<name>-attributes.csv`) — appears
  when a chosen format cannot carry per-vertex attributes
  (classification/intensity/GPS/scalar fields like `quality`):
  OBJ and LAS always, GLB for scalar fields. One row per vertex,
  in vertex order, columns named by field. It is the retention
  record for those fields — keep it with the job folder; deleting
  it deletes the only copy of e.g. the `quality` values for that
  output. The report names the sidecar whenever one is written.
- **Report** (`scanforge-report.txt`) — every job: metadata
  inventory, what converted, what could not convert and why,
  per format. If something is missing in a destination app and
  the report does not name it, that is a bug — report it.

Rough output sizes (house files): DXF mesh ~50–150 KB text;
OBJ ~10 KB + MTL; GLB ~5 KB; E57/LAS from the 2,005-point files
~60–75 KB; LAZ fixture ~9 KB. Point formats scale with point
count: LAS ≈ 36 bytes/point, E57 ≈ 30 bytes/point before
compression — a 5 mm-sampled house mesh (~19.6M points, section
4) is roughly **700 MB LAS / 600 MB E57**. That is expected at
5 mm, not a bug; use a larger spacing for test runs.

## 3. Every input × every destination (CLI)

Run each; every job must create `<name>_scanforge/` with
`scanforge-report.txt` plus the package files, and the report must
name anything not convertible. GUI equivalent: drop file, pick
Destination (AutoCAD / ReCap / 3ds Max / Custom formats), Convert;
web downloads the folder as one ZIP.

AutoCAD package (DXF + E57 + texture sidecar + report). **AutoCAD
itself opens DXF and ReCap point clouds (RCP) only — it does not
open LAS/E57 directly.** The E57 in this package is for ReCap:
import it there, save as RCP, then POINTCLOUDATTACH in AutoCAD.

    scanforge convert test-house-mesh-meters.ply --to autocad
    scanforge convert test-house-points-meters.ply --to autocad
    scanforge convert test-house-mesh-meters.obj --to autocad -u m
    scanforge convert test-textured-box-meters.obj --to autocad -u m
    scanforge convert test-house-mesh-meters.glb --to autocad -u m
    scanforge convert test-house-points-meters.e57 --to autocad
    scanforge convert test-house-points-meters.las --to autocad -u m
    scanforge convert test-house-points-meters.laz --to autocad -u m
    scanforge convert meshlab-quality-mesh.ply --to autocad
    scanforge convert meshlab-groups.obj --to autocad -u m

ReCap package (E57 + LAS + report):

    scanforge convert test-house-mesh-meters.ply --to recap
    scanforge convert test-house-points-meters.e57 --to recap
    scanforge convert test-house-points-meters.las --to recap -u m
    scanforge convert test-house-points-meters.laz --to recap -u m
    scanforge convert test-house-mesh-meters.obj --to recap -u m
    scanforge convert test-house-mesh-meters.glb --to recap -u m
    scanforge convert meshlab-points.ply --to recap

3ds Max package (GLB + OBJ/MTL/textures + report). In Max: GLB
imports at true meter size; OBJ needs Max's import units set to
meters. Point-cloud inputs: use LAS via Max's Point Cloud object,
not the OBJ `p` elements.

    scanforge convert test-house-mesh-meters.ply --to 3dsmax
    scanforge convert test-house-mesh-meters.obj --to 3dsmax -u m
    scanforge convert test-textured-box-meters.obj --to 3dsmax -u m
    scanforge convert test-house-mesh-meters.glb --to 3dsmax -u m
    scanforge convert test-house-points-meters.laz --to 3dsmax -u m
    scanforge convert test-house-points-meters.e57 --to 3dsmax
    scanforge convert meshlab-mesh.glb --to 3dsmax -u m

Explicit formats (all five outputs in one job folder):

    scanforge convert test-house-mesh-meters.ply -f dxf,obj,glb,e57,las
    scanforge convert test-house-points-meters.laz -f dxf,obj,glb,e57,las -u m
    scanforge convert meshlab-quality-mesh.ply -f dxf,obj,glb,e57,las

MeshLab checks in those jobs: `quality` must appear in the report
and in the `-attributes.csv` sidecar (OBJ/GLB/LAS jobs), as XDATA
in the DXF, and as a custom field in the E57. The groups OBJ job
must keep both materials and the `meshlab-texture.png` reference
(MTL `map_Kd` + sidecar image). Known limit, stated plainly:
original OBJ group names (`g walls`/`g roof`) are not retained
separately from materials — output groups by material.

## 4. Surface sampling: mesh → points (new in v1.3.0)

E57 and LAS hold points only, so a mesh converted to them is
**surface-sampled**: points placed exactly on the faces at a
target spacing, **5 mm by default**, colored from the texture
where UVs+texture exist, else interpolated vertex color, else
face/material color. Point-cloud inputs are never resampled —
their points pass through at the original count.

The house mesh has ~424 m² of surface (interior partitions
included), so at 5 mm it samples to **~19.6 million points** —
the estimate/warning must appear before converting, and the
report must state spacing + point count. For quick tests use a
larger spacing with `--sample-spacing` (e.g.
`--sample-spacing 50mm`; a bare number means millimeters, and
`--sample-spacing off` writes mesh vertices only): 20 mm ≈ 1.22M
points, 50 mm ≈ 196k points. Count falls
with the square of spacing (double spacing → quarter points).

Checks:

1. Convert `test-house-mesh-meters.ply --to recap
   --sample-spacing 50mm`. Expect ~196k points in both E57 and
   LAS, bounds still 12 × 8 × 5.8 m, RGB color present, report
   naming the sampling spacing and count.
2. Import that E57 into ReCap: house surfaces covered evenly,
   no striping/gaps at face boundaries, colors match the mesh
   (red door, blue windows, purple dormer).
3. Convert `test-textured-box-meters.obj --to recap -u m`:
   sampled points carry the orange/slate checker colors from the
   texture (not a flat material color) — zoom in ReCap/Max Point
   Cloud and confirm checker squares on the box faces.
4. Convert `test-house-points-meters.las --to recap -u m`:
   exactly 2,005 points out — no sampling of a point cloud.
5. A spacing that would produce an absurd count must warn/refuse
   with a plain explanation, not run for hours or fill the disk.

## 5. Destination-app checks

- **AutoCAD 2027:** open the DXF from any AutoCAD package. Expect:
  house at 12 × 8 × 5.8 (meters) or 39.37 × 26.25 × 19.03 (feet
  runs below), vertex/face colors visible, classification on
  layers where present, texture via MATERIAL for the textured box
  (known fragile — report what you see). Points DXF: POINT
  entities. AutoCAD does **not** open the LAS/E57 in the package
  directly — point clouds come in as ReCap RCP via
  POINTCLOUDATTACH. Double-open on double-click is the known
  Windows association issue, not the file.
- **ReCap:** import the E57 (or LAS) from a ReCap package, then
  attach in AutoCAD via POINTCLOUDATTACH. Expect 2,005 points
  (house points files) or the sampled count (mesh files,
  section 4), 12 × 8 × 5.8 m, RGB color. The v1.3.0 E57 must
  import cleanly — v1.2.0's was rejected; this is the regression
  test that matters most.
- **3ds Max:** import the GLB (meters, true size) and separately
  the OBJ (set import units to meters — OBJ is unitless). Expect
  house 12 × 8 × 5.8 m, vertex/material colors; textured box
  shows the 256×256 orange/slate checker, squares aligned to the
  faces, gradient brightening toward one corner. Points: LAS via
  the Point Cloud object, colored.

## 6. Units

    scanforge test-house-mesh-meters.ply            (declared meters, unchanged)
    scanforge test-house-mesh-meters.ply -u m:ft    (39.37 × 26.25 × 19.03 ft)
    scanforge test-cube-10ft.ply -u ft:m            (3.048 m cube)
    scanforge test-house-points-meters.laz          (declared meters via GeoKey, unchanged)
    scanforge test-house-points-meters.laz -u m:ft  (explicit units win: scaled to feet)

GLB and E57 outputs are always true meters even in a feet job
(the report says so); DXF and LAS follow the job's output units
and declare them (INSUNITS / GeoKey); OBJ is unitless and follows
by comment only. Note the section 3 mesh commands that include
E57/LAS sample at the 5 mm default (~19.6M points for the house
mesh) — add `--sample-spacing 50mm` for quick test runs.

## 7. Views (every input format)

Views accept **all** input formats in v1.3.0 — PLY, OBJ, GLB,
E57, LAS, LAZ, mesh or point cloud:

    scanforge views test-house-mesh-meters.ply -u m:ft --section 4
    scanforge views test-house-points-meters.ply -u m:ft --section 4
    scanforge views test-rotated-box-meters.ply -u m
    scanforge views test-house-mesh-meters.obj -u m
    scanforge views test-house-mesh-meters.glb -u m
    scanforge views test-house-points-meters.e57
    scanforge views test-house-points-meters.las -u m
    scanforge views test-house-points-meters.laz -u m
    scanforge views meshlab-quality-mesh.ply

Expect `<name>_views/` with six PNG+DXF views + report; dims
39.37 × 26.25 × 19.03 ft (house, feet run) / 12 × 8 × 5.8 m
(meter runs) / 10 × 6 × 4 m (box, auto-aligned) / 2 × 1 × 0.5 m
(MeshLab box); annotations in margin bands, never over the model;
section shows floor plan with partitions/door gaps. Markers:
Front red door, Back two blue windows, Left green triangle,
Right yellow square, Top purple dormer + chimney, Bottom
orange X. The same house from OBJ/GLB/E57/LAS/LAZ must produce
the same six views as from PLY (point versions: projected
points, no edges).

## 8. Reduce, batch, errors

    scanforge test-house-points-meters.ply -u m -r 50%
    scanforge convert test-house-points-meters.laz test-house-points-meters.las --to recap -u m
    scanforge test-house-mesh-meters.ply --unit m     (did-you-mean --units)
    scanforge test-house-mesh-meters.ply -u furlongs  (invalid unit)

Batch: both job folders created. Errors: formatted explanation +
example, no partial/corrupt output folder left looking finished.

## 9. Output history (GUI/web)

After several conversions, open **Output**: newest run on top,
click a run to see its full log, Clear history empties it.
Successful files clear from the upload box; failed ones stay.
