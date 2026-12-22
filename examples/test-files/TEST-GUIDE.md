# ScanForge thorough test guide — all input options (v1.2.0)

Test everything at once. Every house file is the same known model:
**12.0 × 8.0 × 5.8 m** (walls 3.0, ridge 5.0, chimney top 5.8).
In feet: **39.37 × 26.25 × 19.03 ft**. Any conversion that does not
measure that in the destination app is a failure — report it.

## 0. Help buttons first (GUI + web)

1. Open ScanForge (double-click `ScanForge.exe`, or the web version).
2. Click **? Help** (side rail, or top-right **?** in a narrow
   window). Expect: Help modal opens, all topics listed, × and
   Close both dismiss it, Esc dismisses it.
3. Click every **ⓘ** beside File, Destination, Units, and in
   More options. Expect: a modal with that section's topic.
   Hovering must NOT open anything (click/tap only).
4. CLI: `scanforge -?` prints the same help with examples;
   `scanforge -V` prints the version.

## 1. Input inventory — metadata line per file

GUI/web: drop each file in and read the one-line metadata under
the File card. CLI equivalent: `scanforge inspect <file>`.
Expected (counts/dims exact; wording may vary slightly):

| File | Expected metadata |
|---|---|
| `test-house-mesh-meters.ply` | mesh · 12.0 × 8.0 × 5.8 m · units: meters · vertex color · no lighting |
| `test-house-points-meters.ply` | point cloud · 200,533 vertices · 12.0 × 8.0 × 5.8 m · units: meters · vertex color |
| `test-rotated-box-meters.ply` | mesh · 10 × 6 × 4 m box (rotated 30°) |
| `test-cube-10ft.ply` | mesh · 10 ft cube |
| `test-house-mesh-meters.obj` | mesh · 12.0 × 8.0 × 5.8 m · units: meters · vertex color |
| `test-textured-box-meters.obj` (+`.mtl`, `test-texture.png`) | mesh · 2.0 × 1.0 × 1.0 m · normals · UV + texture |
| `test-house-mesh-meters.glb` | mesh · 12.0 × 8.0 × 5.8 m · vertex color |
| `test-house-points-meters.e57` | point cloud · 2,005 points · 12.0 × 8.0 × 5.8 m · vertex color · GPS |
| `test-house-points-meters.las` | point cloud · 2,005 points · 12.0 × 8.0 × 5.8 · vertex color · classification · GPS |
| `test-house-points-meters.laz` | **identical to the .las line** (LAZ decompresses to the same points) |

Batch inspect, all at once:

    scanforge inspect test-house-mesh-meters.ply test-house-points-meters.ply test-house-mesh-meters.obj test-textured-box-meters.obj test-house-mesh-meters.glb test-house-points-meters.e57 test-house-points-meters.las test-house-points-meters.laz

## 2. Every input × every destination (CLI)

Run each; every job must create `<name>_scanforge/` with
`scanforge-report.txt` plus the package files, and the report must
name anything not convertible. GUI equivalent: drop file, pick
Destination (AutoCAD / ReCap / 3ds Max / Custom formats), Convert;
web downloads the folder as one ZIP.

AutoCAD package (DXF + E57 + texture sidecar + report):

    scanforge convert test-house-mesh-meters.ply --to autocad
    scanforge convert test-house-points-meters.ply --to autocad
    scanforge convert test-house-mesh-meters.obj --to autocad -u m
    scanforge convert test-textured-box-meters.obj --to autocad -u m
    scanforge convert test-house-mesh-meters.glb --to autocad -u m
    scanforge convert test-house-points-meters.e57 --to autocad
    scanforge convert test-house-points-meters.las --to autocad -u m
    scanforge convert test-house-points-meters.laz --to autocad -u m

ReCap package (E57 + LAS + report):

    scanforge convert test-house-mesh-meters.ply --to recap
    scanforge convert test-house-points-meters.e57 --to recap
    scanforge convert test-house-points-meters.las --to recap -u m
    scanforge convert test-house-points-meters.laz --to recap -u m
    scanforge convert test-house-mesh-meters.obj --to recap -u m
    scanforge convert test-house-mesh-meters.glb --to recap -u m

3ds Max package (GLB + OBJ/MTL/textures + report):

    scanforge convert test-house-mesh-meters.ply --to 3dsmax
    scanforge convert test-house-mesh-meters.obj --to 3dsmax -u m
    scanforge convert test-textured-box-meters.obj --to 3dsmax -u m
    scanforge convert test-house-mesh-meters.glb --to 3dsmax -u m
    scanforge convert test-house-points-meters.laz --to 3dsmax -u m
    scanforge convert test-house-points-meters.e57 --to 3dsmax

Explicit formats (all five outputs in one job folder):

    scanforge convert test-house-mesh-meters.ply -f dxf,obj,glb,e57,las
    scanforge convert test-house-points-meters.laz -f dxf,obj,glb,e57,las -u m

## 3. Destination-app checks

- **AutoCAD 2027:** open the DXF from any AutoCAD package. Expect:
  house at 12 × 8 × 5.8 (meters) or 39.37 × 26.25 × 19.03 (feet
  runs below), vertex/face colors visible, classification on
  layers where present, texture via MATERIAL for the textured box
  (known fragile — report what you see). Points DXF: POINT
  entities. Double-open on double-click is the known Windows
  association issue, not the file.
- **ReCap:** import the E57 (or LAS) from a ReCap package, then
  attach in AutoCAD via POINTCLOUDATTACH. Expect 2,005 points
  (house points files), 12 × 8 × 5.8 m, RGB color.
- **3ds Max:** import the GLB (and separately the OBJ) from a
  3ds Max package. Expect house 12 × 8 × 5.8 m, vertex colors;
  textured box shows the orange/slate checker texture.

## 4. Units

    scanforge test-house-mesh-meters.ply            (declared meters, unchanged)
    scanforge test-house-mesh-meters.ply -u m:ft    (39.37 × 26.25 × 19.03 ft)
    scanforge test-cube-10ft.ply -u ft:m            (3.048 m cube)
    scanforge test-house-points-meters.laz          (missing-units error: LAS/LAZ declare none)
    scanforge test-house-points-meters.laz -u m     (works, label only)

## 5. Views (PLY only)

    scanforge views test-house-mesh-meters.ply -u m:ft --section 4
    scanforge views test-house-points-meters.ply -u m:ft --section 4
    scanforge views test-rotated-box-meters.ply -u m

Expect `<name>_views/` with six PNG+DXF views + report; dims
39.37 × 26.25 × 19.03 ft (house) / 10 × 6 × 4 m (box, auto-aligned);
annotations in margin bands, never over the model; section shows
floor plan with partitions/door gaps. Markers: Front red door,
Back two blue windows, Left green triangle, Right yellow square,
Top purple dormer + chimney, Bottom orange X.

## 6. Reduce, batch, errors

    scanforge test-house-points-meters.ply -u m -r 50%
    scanforge convert test-house-points-meters.laz test-house-points-meters.las --to recap -u m
    scanforge test-house-mesh-meters.ply --unit m     (did-you-mean --units)
    scanforge test-house-mesh-meters.ply -u furlongs  (invalid unit)
    scanforge views test-house-points-meters.laz -u m (formatted PLY-only error)

Batch: both job folders created. Errors: formatted explanation +
example, no partial/corrupt output folder left looking finished.

## 7. Output history (GUI/web)

After several conversions, open **Output**: newest run on top,
click a run to see its full log, Clear history empties it.
Successful files clear from the upload box; failed ones stay.
