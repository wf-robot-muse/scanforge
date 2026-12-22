<img src="assets/logo-1024.png" alt="ScanForge logo" width="72" align="left">

# ScanForge

**Convert scan data — mesh & point cloud — between the formats of
Metashape, Geomagic Wrap, Blender, ZBrush, and MeshLab and destination packages
for AutoCAD, ReCap, and 3ds Max, and generate the six principal
orthogonal views (front / back / left / right / top / bottom) as PNG
renders + DXF linework.**

<br clear="left">

One dual-mode file per platform — open it for the GUI, run it with
arguments for the CLI — plus a web version, all sharing one Rust engine. Large-file conversion streams with bounded
memory, interrupted conversions resume automatically, and every failure
explains why it happened and what to do about it.

- **Web version:** https://wf-robot-muse.github.io/scanforge/ — files convert
  locally in your browser; nothing is uploaded.
- **Desktop + CLI downloads:** [GitHub Releases](https://github.com/wf-robot-muse/scanforge/releases)

---

## Why ScanForge exists

PLY is the interchange format photogrammetry and scanning tools export
(Metashape, CloudCompare, MeshLab, …). AutoCAD does not read PLY. The usual
workarounds — a heavyweight GIS suite, a Python script that loads the whole
file into RAM, or a web converter you upload client data to — are all worse
than they need to be, especially when a scan is hundreds of megabytes and
millions of faces.

ScanForge does one job carefully:

- **Conversion hub:** inputs PLY, OBJ+MTL+textures, E57, LAS, LAZ;
  outputs DXF, OBJ+MTL+textures, GLB, E57, LAS. Destination packages
  retain maximum data with sidecars: AutoCAD = DXF + texture + E57 +
  report, ReCap = E57 + LAS + report, 3ds Max = GLB +
  OBJ/MTL/textures + report. All conversion code is hand-written,
  with one approved exception: LAZ (LASzip) decompression uses the
  `laz` crate (Apache-2.0), streamed point-by-point with bounded
  memory. FBX/DWG are excluded (proprietary SDKs).
- **Surface sampling:** E57/LAS hold points only, so a mesh
  converted to them is sampled on its faces at a target spacing
  (5 mm default, deterministic), colored from texture where
  UVs+texture exist, else vertex/face/material color. Set it with
  `--sample-spacing <length|off>` (e.g. `--sample-spacing 50mm`;
  a bare number means millimeters, `off` writes mesh vertices
  only) or the Sample spacing field in More options. The report
  states the spacing, point count, and estimated file sizes, and
  warns plainly over 10 million points — count falls with the
  square of spacing.
- **Independent-reader validation:** CI reads generated outputs
  back with independent libraries (ezdxf, pye57/libE57Format,
  laspy/lazrs, pygltflib, trimesh) and asserts counts, bounds, and
  colors. ScanForge's own round-trip tests are not treated as
  proof a file opens elsewhere.
- **Metadata on load:** every file shows a compact one-line inventory
  (geometry, dims, units, color, normals/shading, UV/texture,
  classification/fields, GPS/CRS, lighting present or absent); full
  detail is in the job report and `scanforge inspect <file>`.
- **Mesh PLY → DXF polyface mesh** (or per-face 3DFACE when faces carry
  their own data), **point-cloud PLY → DXF POINT entities**, detected
  automatically from the file.
- **Everything DXF can carry is converted:** geometry, vertex and face
  true color, alpha/transparency, classification/material layers, scalar
  fields and IDs as XDATA, UVs, the `edge` element as LINEs, texture via
  a MATERIAL object with the image copied alongside, and header metadata
  in the report. Anything not convertible is named in the report.
- **Always a job folder:** `<name>_scanforge/` (DXF + texture +
  `scanforge-report.txt`) for conversions, `<name>_views/` for views —
  even for a single file. The web version downloads the folder as a ZIP.
- **Streaming, bounded memory.** Records are processed in chunks; vertices
  spill to a temporary file during mesh conversion. A multi-gigabyte scan
  converts in roughly the same RAM as a kilobyte test file.
- **Resumable.** Interrupted conversions (crash, cancel, power loss, disk
  full) resume automatically on re-run from a checkpoint. The finished
  `.dxf` only appears when conversion completes — a partial file is never
  mistaken for a finished drawing.
- **Units are never guessed** (see below).
- **Descriptive errors.** Every failure says what ScanForge was doing, why it
  failed, and what to do — including the record index and byte offset for
  corrupt files.
- **Progress everywhere:** bar + stage, counts, throughput, ETA, and output
  size in both the GUI and the CLI.
- **Orthogonal views:** auto-align to principal axes (PCA) and produce the
  six principal views plus an optional section cut — shaded PNG renders and
  true-scale DXF linework, each annotated with a scale bar and overall
  dimensions (see [Orthogonal views](#orthogonal-views-scanforge-views)).

DXF is the output because it is AutoCAD's open interchange format: AutoCAD
opens it natively and can save-as DWG from there. DWG itself is proprietary
and would require a commercial or GPL SDK, so ScanForge does not write it.

ScanForge writes a **complete AC1024 (AutoCAD 2010) DXF drawing** — the
full 250-variable header, classes, all symbol tables, model/paper-space
blocks, entities with handles/owners/subclass markers, and the objects
dictionary — with the drawing extents, limits, and active viewport
framed on the model, so the file opens in AutoCAD with the geometry
filling the view. (History, plainly: early versions wrote a minimal
skeleton that AutoCAD 2027 opened as a black screen; 0.4.1 completed
the skeleton but its 34-variable header still opened black for mesh and
view DXFs, while identical entities in a reference library's skeleton
opened. 0.4.2 aligned the skeleton with that reference template
comprehensively, but mesh/view DXFs still opened black; diffing
against the working reference files isolated three entity-level
defects — polyface vertices owned by model space instead of their
polyline, an extra subclass marker on face records, and the views
LAYER table missing layer 0 (plus a missing second TEXT subclass
marker) — all fixed in 0.4.3. CI audits generated DXFs with the
ezdxf reference library — zero errors, zero repairs — on every
push. Final proof is opening the retest files in AutoCAD itself;
that retest is pending.)

## Install

There is **no installer**. Each release is one file per platform, and
that file is both the GUI and the CLI: open it with no arguments for
the window, run it with arguments for the command line.

- **Windows:** `ScanForge.exe` — double-click for the GUI;
  `ScanForge.exe scan.ply -u m:ft` converts from a terminal. Signed
  with the author's self-signed certificate (tamper evidence;
  SmartScreen may still warn because the certificate is not from a
  commercial CA). The GUI needs the Microsoft **WebView2 runtime**,
  preinstalled on Windows 11 and current Windows 10. No Start-menu
  shortcut or uninstaller: put the file where you want it, delete it
  to uninstall, download the new file over the old to update. The
  ScanForge logo is embedded as the file's icon, with version info.
- **Linux:** `ScanForge.AppImage` — `chmod +x ScanForge.AppImage` once,
  then double-click for the GUI or
  `./ScanForge.AppImage views house.ply -u m` for the CLI. The
  AppImage bundles its GUI libraries (WebKitGTK/GTK) and carries the
  logo icon; it needs FUSE, or run it with
  `--appimage-extract-and-run`. It requires a glibc at least as new
  as the build machine's (Ubuntu 22.04-era or newer is fine).
- **macOS:** `ScanForge_1.3.0_aarch64.dmg` (Apple Silicon) containing
  `ScanForge.app` — drag to Applications, double-click for the GUI.
  macOS GUI apps must be `.app` bundles, so there is no single-file
  executable; the CLI is the executable inside the bundle:
  `ScanForge.app/Contents/MacOS/ScanForge scan.ply -u m` (symlink it as
  `scanforge` on your PATH for convenience). Not notarized; on first
  launch, right-click → Open if Gatekeeper objects.
- **Web:** https://wf-robot-muse.github.io/scanforge/ — no install.
  The engine runs as WebAssembly in your tab; files never leave your
  machine. Both Convert and Views work on the web (views download as
  one `<name>_views.zip` containing the individual PNG/DXF files,
  with a thumbnail grid on the page), with the same adaptive layout
  and help modals as the desktop GUI. The one desktop-only feature
  is checkpoint/resume for conversion (a browser tab has nowhere
  durable to keep a checkpoint), and very large files run faster in
  the desktop app.

Downloads: [GitHub Releases](https://github.com/wf-robot-muse/scanforge/releases)

## Using the GUI (desktop and web)

The layout adapts to the window: a side rail (Convert / Views / Help)
on wide windows, collapsing to a top switch and single column on
narrow windows or large platform fonts. Type sizes are relative, rows
wrap or stack, and nothing clips or scrolls sideways. The web version
honors the same adaptive layout.

1. **Drop scan files** (`.ply`, `.obj`, `.e57`, `.las`, `.laz`,
   `.glb`) onto the window (or click to choose). Each file shows its
   one-line metadata inventory. A file that cannot be read says why,
   right in the list.
2. **Pick the destination** — AutoCAD, ReCap, 3ds Max, or Custom
   formats — and check the package preview.
3. **Declare the units** (see [Units](#units-the-part-ply-leaves-out)).
   If the file declares its units in PLY header comments, they are
   shown in the file metadata and pre-filled, with output staying
   "Same". Otherwise the action button stays disabled until you
   declare them.
4. Everything else lives under **More options**: mode, reduce, sample
   spacing (mesh to E57/LAS, default 5mm), output
   folder, restart (desktop), and in Views mode the view chips,
   section-cut height, image size, and PNG / DXF / scale+dimensions
   toggles.
5. **Convert / Generate Views.** Progress and output open in an
   overlay over the app: progress bar (file *n* of total, stage,
   percent, records, throughput, ETA, output size), output log, and
   results with a thumbnail grid after views generation. Closing the
   overlay does not cancel the job. The **Output** button opens the
   **execution history**: every run, newest first (task, file, time,
   status, duration), current run pinned at the top updating live,
   full output log per run. History persists across restarts —
   desktop app data (8 MiB cap), web browser storage (2 MiB cap), at
   most 500 runs, oldest pruned first, text log only — and **Clear
   history** wipes it without disturbing a running job. After a file
   succeeds it is removed from the upload box and its memory
   released (the run stays in history); failed or cancelled files
   stay loaded for retry. Cancel keeps the checkpoint; converting
   again resumes.

No explanatory paragraphs clutter the main screen: every section label
has an **ⓘ** — click or tap it (never hover) for that section's explanation
modal — and the **?** / Help button opens one closable modal with
*all* help topics (tasks, every option, the complete CLI switch list
with examples, version/license). That help content is a single source
in the engine, shared identically by the GUI modal, the web modal,
and `scanforge -?` on the command line.

## Using the command line

```
scanforge [OPTIONS] <input.ply> [more.ply ...]   (no arguments = GUI)
```

Every switch has a short and long form that do exactly the same thing, and
accepts `--name value` or `--name=value`.

| Switch | Meaning |
|---|---|
| `-o, --output <folder>` | Output root: each job creates its `<name>_scanforge/` folder under it. Default: beside each input. Created if missing. |
| `-f, --format <format>` | Output format. Conversion writes `dxf` (default and currently only choice); the switch exists so future formats don't break scripts. |
| `-m, --mode <auto\|mesh\|point>` | Geometry kind. `auto` (default) detects from the file. Forcing the wrong mode is an error, not a silent conversion. |
| `-r, --reduce <percent%\|count>` | Reduce detail: `-r 25%` keeps a quarter; `-r 500000` targets ~500k faces/points. |
| `--sample-spacing <length\|off>` | Mesh-to-E57/LAS surface-sampling spacing (default `5mm`): `50mm`, `1cm`, `0.005m`, bare number = mm, `off` = mesh vertices only. |
| `-u, --units <unit\|source:target>` | Declared units. Required unless the file declares units in its PLY header comments (then output stays the same and the CLI says so). See below. |
| `--restart` | Discard any checkpoint and convert from scratch. |
| `-q, --quiet` | Suppress progress bar and summaries. Errors still print. |
| `-h, -?, --help` | Full help with examples (same content as the GUI help modal). |
| `-V, --version` | Version. |

### Examples

```sh
# Convert scan.ply (meters) into scan_scanforge/ (scan.dxf + report), labelled meters
scanforge scan.ply -u m

# Convert meters to feet (coordinates scaled), job folder under converted/
scanforge scan.ply -u m:ft -o converted/

# Keep 25% of the mesh faces for a lighter DXF
scanforge mesh.ply -u ft -r 25%

# Thin a point cloud to about 500,000 points
scanforge cloud.ply -u m -r 500000

# Batch-convert every PLY into converted/ (one bad file doesn't stop the batch)
scanforge *.ply -u m -o converted/
```

`scanforge -?` (or `-h` / `--help`, also after `views`) prints the full
help. Command-line mistakes — missing required switch, unknown switch
(with a "Did you mean --units?" suggestion), invalid value (valid
values listed), missing value, no input, nonexistent input — print one
formatted block: what was wrong, the correct usage, a working example,
and a pointer to `-?` help, on stderr with the documented exit code.

Wildcards (`*`, `?`) are expanded by ScanForge itself, so they behave the
same on Windows, macOS, and Linux. Output defaults to a job folder beside
the input.

Progress is a single updating line on stderr (suppressed by `-q` and when
stderr is not a terminal, so scripts and logs stay clean):

```
[2/5] scan.ply writing mesh [########------------] 42% 1,234,567/2,940,000 850,000/s ETA 2s out 48.2 MB elapsed 3.1s
```

## Orthogonal views (`scanforge views`)

```
scanforge views house.ply -u m
```

That one line auto-aligns the model to its principal axes and writes six
PNG renders + six DXF drawings into `house_views/` beside the input —
`house_front.png/.dxf`, `house_back.*`, `house_left.*`, `house_right.*`,
`house_top.*`, `house_bottom.*` — each annotated with a scale bar and the
overall dimensions. It works for meshes and point clouds, detected
automatically.

| Switch | Meaning |
|---|---|
| `-u, --units <unit\|source:target>` | Declared units, same rules as conversion: `-u m` labels dimensions meters; `-u m:ft` scales to feet first. May be omitted when the file declares its units. |
| `-o, --output <folder>` | Output root: the `<name>_views/` job folder is created under it. Default: beside each input. |
| `--views <front,back,left,right,top,bottom>` | Which views to generate. Default: all six. |
| `-f, --format <png,dxf>` | `png`, `dxf`, or `png,dxf` (default both). |
| `--section <height>` | Add a section-cut plan at this height above the model's bottom, in target units: `--section 4` with `-u m:ft` cuts 4 ft up and writes `house_section.png/.dxf`. |
| `--size <pixels>` | PNG long-edge size. Default 2048. |
| `--no-dimensions` | Omit the scale bar and overall dimensions. |
| `-r, --reduce <percent%\|count>` | Reduce detail before rendering (same forms as conversion). |
| `-q, --quiet` | Suppress progress and summaries. Errors still print. |

```sh
# Six views, PNG + DXF, dimensions in meters
scanforge views house.ply -u m

# Scaled to feet, plus a floor-plan section cut 4 ft up, into views/
scanforge views house.ply -u m:ft --section 4 -o views/

# Just the top and front DXF linework
scanforge views scan.ply -u ft --views top,front -f dxf
```

How orientation is decided (deterministic — same file, same views):
PCA of the vertices, then a bounding-box refinement pass (small
rotations minimizing the aligned bounding-box volume) so sparse-vertex
meshes snap to their true faces instead of tilting several degrees.

- **Up** is the principal axis (PCA eigenvector) most aligned with the
  file's +Z, so a model that was upright in the PLY stays upright.
- **Width** is the remaining principal axis with the larger extent, so
  front/back are the long facades; signs are chosen to agree with the
  file's +X/+Z where unambiguous.
- **Honest limit:** PCA cannot know which long side is a building's real
  front, so front/back (and left/right) may be swapped versus intent.
  The summary and the GUI thumbnail grid make this easy to spot; rename
  or mirror in CAD if needed.
- The **top view is a roof plan**. For a floor plan, use `--section`:
  meshes are cut exactly (triangle/plane intersection segments); point
  clouds gather points in a thin slab (1% of height) around the cut.
  Section height is measured from the aligned model's bottom, in target
  units.

What each output is:

- **PNG** — orthographic shaded render (z-buffered; vertex/face colors
  when the PLY carries them, slate/orange flat shading by face angle
  otherwise; point clouds as depth-shaded splats). Title, dimension
  lines, and the round-number scale bar sit in reserved margin bands
  around the drawing — annotations never overlay the object. The DXF
  annotations follow the same rule.
- **DXF** — true-scale vector linework in target units (`INSUNITS` set),
  on `GEOMETRY` / `DIMENSIONS` / `TEXT` layers so annotations toggle in
  AutoCAD. Meshes draw *visible edges* (boundary, silhouette, and crease
  edges sharper than ~30° on viewer-facing surfaces). That is an honest
  approximation, not full hidden-line removal: an edge behind the model
  on a front-facing surface (the far side of a concave notch) can still
  appear. The PNG is the exact-visibility reference. Point clouds draw
  projected `POINT` entities with true color; sections draw `LINE`
  segments (mesh) or slab `POINT`s (cloud).

Memory honesty: conversion streams, but views must hold geometry to
project it six times — positions as `f32` (12 bytes/vertex), packed
colors (4 bytes), triangles (12 bytes each). `--reduce` bounds this
(point clouds thin while loading; meshes vertex-cluster to the target
before faces are stored), and absurd inputs without `--reduce` are
refused with an explanation instead of exhausting RAM. View files are
written via `.partial` + rename, like conversion output. There is no
checkpoint/resume for views; re-running regenerates the set.

## Units: the part PLY leaves out

**PLY has no standard unit field.** A coordinate of `1.0` might be a
meter, a foot, or a millimeter. Guessing wrong produces a drawing at
the wrong size with no warning — the worst kind of error in CAD work.
So ScanForge never guesses from coordinate magnitude. One exception:
some exporters declare units in PLY header comments (e.g.
`comment units: meters`). ScanForge reads that declaration — the GUI
shows it in the file metadata and pre-fills the source dropdown with
output staying "Same", and the CLI accepts a missing `-u`, keeps the
output unit unchanged, and prints
`Units: meters (declared in file) — output unchanged`. An explicit
`-u` always overrides the declaration; ambiguous or conflicting
declarations are ignored. With no declaration, you must declare the
units yourself. Two forms:

- **`-u m`** — "the PLY coordinates are meters." Coordinates are copied
  **unchanged** and the DXF header declares meters (AutoCAD `INSUNITS`).
  This is *label only*: insert that DXF into a feet-based drawing and
  AutoCAD rescales on insert, because the label tells it to. Nothing is
  lost and the numbers stay exactly as the PLY had them.
- **`-u m:ft`** — "the PLY is meters; give me feet." Coordinates are
  **scaled** during conversion (×3.28084) and the DXF is labelled feet.

Scaling only ever happens when you explicitly name a different target unit,
so there is no silent double-scaling risk. If source and target are the
same, the two forms are identical.

Supported units: `mm`, `cm`, `m`, `km`, `in`, `ft`, `yd`, `mi` — full names
work too (`-u meters`, `-u feet`, `-u meters:feet`). Feet and miles use the
exact international definitions (1 ft = 0.3048 m, 1 mi = 1609.344 m).

In the GUI/web version the same choice is two dropdowns: source
(pre-filled when the file declares units) → target (default "same" =
label only).

## Reduction (`--reduce`)

Reduction deliberately lowers detail to shrink the output — important
because DXF is a text format (much larger than binary PLY) and because
AutoCAD slows down hard with millions of POINT entities or mesh faces.

Two forms, both accepted everywhere:

- **Percent kept:** `-r 25%` keeps a quarter of the faces/points.
- **Target count:** `-r 500000` aims for about half a million, whatever the
  input size. Better when you know what your CAD session can handle.

How it works, honestly:

- **Point clouds** are thinned by even-spread stride selection. The kept
  count is exact, the spread is uniform, and it streams.
- **Meshes** are simplified by **vertex clustering**: vertices falling in
  the same grid cell merge to their centroid (colors averaged), faces that
  collapse to a line or point drop out, and exact duplicate faces are
  removed. The grid size is derived from your target, memory is
  proportional to the *target* cluster count (not the input size), and the
  summary reports the face count actually achieved — clustering is
  approximate by nature, and ScanForge says so rather than pretending
  otherwise.

Asking to reduce to more than the input has is an error with an explanation,
not a no-op. `-r 100%` is an explicit no-op.

## Resume: interrupted conversions finish themselves

Conversions write to `<output>.partial` with a
`<output>.scanforge-checkpoint.json` beside it recording the input identity
(path, size, modification time, header hash), the options, the next record
index, the input byte offset, and the durable output byte count.
Checkpoints are written at chunk boundaries after flushing.

- **Re-running the same conversion resumes automatically** — the partial
  file is truncated to the last durable byte (anything beyond it may be
  torn) and conversion continues. The summary notes the resume.
- **`--restart`** (or the GUI checkbox) discards the checkpoint and starts
  fresh.
- **If the input or options changed** since the interruption, ScanForge
  refuses to resume and explains exactly what changed — resuming would
  splice two different conversions into one DXF.
- **The finished `.dxf` only appears via rename of a complete file.** A
  crash, cancel, or disk-full never leaves a corrupt file that looks
  finished.
- Batch mode: each file checkpoints independently; one bad file does not
  stop the batch, and the final summary lists failures with reasons.

Temporary spill files (`*.scanforge-spill`, `*.scanforge-remap`) may appear
beside the output during mesh conversion; they are rebuildable scratch and
are removed on completion.

## What is preserved, and the honest limits

Preserved / converted:

- Geometry (vertex positions; face winding; quads stay quads, n-gons are
  fan-triangulated because DXF faces hold at most 4 vertices).
- True color: vertex colors and per-face colors (3DFACE), group code 420.
- Alpha/transparency as DXF entity transparency (group code 440).
- Classification/material index as one DXF layer per value
  (`CLASSIFICATION_2`, `MATERIAL_7`, …); edges on the `EDGES` layer.
- Scalar fields (intensity, confidence, curvature, GPS time, IDs, …) and
  UVs as XDATA under the registered `SCANFORGE` APPID.
- Texture: a `ScanForgeTexture` MATERIAL object whose diffuse map names
  the image, copied into the job folder. Honest limit: AutoCAD texture
  display on DXF mesh is fragile — the image and UVs are preserved, but
  AutoCAD may not render the texture without manual material setup.
- Header comments/obj_info in `scanforge-report.txt`; declared units in
  the DXF header (`INSUNITS` + `MEASUREMENT`).

Not convertible (named in the report with the reason):

- Vertex normals (DXF derives shading normals from geometry).
- Non-geometry PLY elements other than `edge` (no DXF equivalent).

Other limits worth knowing:

- **Large meshes split into multiple polyface entities** of at most 30,000
  vertices each, because some DXF readers treat polyface vertex indices as
  16-bit. AutoCAD shows them as one continuous mesh; boundary vertices
  repeat between entities.
- **Point clouds become individual POINT entities.** AutoCAD's native point
  cloud format (Recap RCP/RCS) is proprietary. Millions of POINTs make
  AutoCAD crawl — use `--reduce` for very large clouds.
- **DXF is text**, so output is typically much larger than binary PLY input.
  Plan disk space accordingly; if the disk fills, the error says so and the
  checkpoint lets you resume after freeing space.
- Input PLY may be ASCII or binary (little- or big-endian), with the classic
  (`uchar`, `float`) or sized (`uint8`, `float32`) property type names.
  Colors may be byte or float (0.0–1.0), `red/green/blue` or
  `diffuse_red/...`.

## Errors and exit codes

Every failure explains what ScanForge was doing, **why** it failed, and what
to do about it. Examples:

```
Error: "scan.ply" is truncated: the header declares 4,200,000 "vertex"
records but the file ends after 3,871,204 (byte 58,234,112). The file is
likely an incomplete export or download. Re-export or re-download it and
try again; no output was finalized.
```

```
Error: Units not declared, so ScanForge will not convert. PLY files carry
no unit information — a coordinate of 1.0 could be a meter, a foot, or a
millimeter, and guessing wrong would silently produce a drawing at the
wrong size. Declare the units: -u m labels the output meters without
changing coordinates; -u m:ft converts meters to feet. ...
```

CLI exit codes are stable and per-category, so scripts can react to the
*kind* of failure. In a batch, the exit code is that of the first failure.

| Code | Meaning |
|---|---|
| 0 | Success |
| 2 | Usage error (unknown switch, missing value, …) |
| 3 | Units not declared |
| 4 | Invalid option value |
| 5 | Input unreadable (missing, permission, folder given, …) |
| 6 | Invalid PLY (corrupt structure, bad indices, non-finite coordinates, …) |
| 7 | Truncated PLY |
| 8 | Unsupported PLY feature (named in the message) |
| 9 | Mode mismatch (`--mode` disagrees with the file) |
| 10 | Output unwritable (permission, locked/open in AutoCAD, bad path) |
| 11 | Disk full |
| 12 | Checkpoint mismatch (input/options changed; use `--restart`) |
| 13 | Reduce target too large |
| 14 | Cancelled (checkpoint kept; re-run resumes) |
| 15 | Internal error |

## Test files

Known-size models live in
[`examples/test-files/`](examples/test-files/README.md) so any
conversion or view can be checked against exact dimensions in AutoCAD
or by the dimension labels ScanForge draws:

| File | Type | Units | True overall size |
|---|---|---|---|
| `test-house-mesh-meters.ply` | Mesh, colored, interior partitions + door gaps, chimney | meters | 12.0 × 8.0 × 5.8 |
| `test-house-points-meters.ply` | Point cloud (200,533 points, binary), colored | meters | 12.0 × 8.0 × 5.8 |
| `test-rotated-box-meters.ply` | Mesh, one color per face, rotated 30° about Z | meters | 10.0 × 6.0 × 4.0 |
| `test-cube-10ft.ply` | Mesh cube | feet | 10 × 10 × 10 ft |
| `meshlab-quality-mesh.ply` | MeshLab-style mesh, `quality` scalar fields | meters | 2.0 × 1.0 × 0.5 |
| `meshlab-groups.obj` | MeshLab-style OBJ groups/materials/texture | meters | 2.0 × 1.0 × 1.0 |

Each house view has a unique colored marker (front red door/panel,
back blue windows, left green triangle, right yellow window/garage,
top purple dormer + chimney, bottom orange X) so all six views can be
identified and checked against their file names. The
[test-files README](examples/test-files/README.md) lists conversion
and views commands with expected results, including the section-cut
floor plan and the PCA auto-align check on the rotated box.

## Architecture

One Rust engine, three front-ends. The architecture is multi-format from
the start — importer/exporter modules around a streaming core. Conversion
exports DXF; views export PNG + DXF linework.

```
crates/
  scanforge-core/    The engine. Zero external dependencies.
    src/ply.rs      Streaming PLY reader (ASCII + binary LE/BE),
                    untrusted-input validation, exact byte offsets.
    src/dxf.rs      Streaming DXF writer (POINT, polyface, INSUNITS).
    src/convert.rs  Pipeline: units, reduction, checkpoint/resume,
                    progress, summaries.
    src/views.rs    Six principal orthogonal views: PCA alignment
                    (Jacobi eigensolver), PNG renders, DXF linework,
                    section cut, scale bar + dimensions, ZIP bundle.
    src/image.rs    RGB canvas, 5x7 bitmap font, PNG encoder with a
                    fixed-Huffman DEFLATE/LZ77 compressor (zero deps).
    src/units.rs    Unit declaration, labelling, scaling.
    src/error.rs    Descriptive error categories + exit codes.
    src/help.rs     The one help content source (structured topics)
                    shared by CLI -?, GUI modals, and web modals.
  scanforge-cli/     The CLI as a library (convert + `views`
                    subcommand, switch parsing with -? help and
                    formatted errors, wildcard expansion, progress
                    bar, batch, dual-mode dispatch decision) plus a
                    standalone test binary (not published).
  scanforge-wasm/    WebAssembly bindings for the web version.
src-tauri/          Dual-mode desktop binary (Tauri 2): no args =
                    GUI, args = CLI (Windows console attach preserves
                    redirected stdout/stderr). Command layer over core.
gui/                Desktop frontend: adaptive layout, help modals
                    (dependency-free HTML/CSS/JS).
web/                Web frontend, same adaptive layout + modals;
                    pkg/ (WASM) is generated in CI.
examples/           Sample PLYs, incl. test-files/ (known-size models).
assets/             Logo master (SVG) and renders.
signing/            Encrypted Windows signing certificate (password is a
                    CI secret; see build.yml).
.github/workflows/  CI, platform builds, macOS, Pages deploy.
```

Design rules the code follows:

- **Bounded memory.** Chunked records, spill files for mesh vertices,
  reduction memory proportional to the target. The core has zero
  dependencies so it builds identically for desktop and WebAssembly.
- **Untrusted input.** Every count, length, and index from a file is
  range-checked before it sizes an allocation or an offset; header size,
  line length, list lengths, and face indices all have hard caps. Front-ends
  render file-derived text as text, never HTML.
- **Fully documented code.** Module docs explain *why*, doc comments cover
  public items, and non-obvious logic carries plain-language comments.
  `cargo doc --open` renders the engine docs.

### Building from source

Prerequisites: Rust (stable), Node 22 (Tauri CLI only — the frontend itself
has no dependencies).

```sh
# Core + CLI + tests
cargo test --workspace --exclude scanforge-wasm
cargo build --release -p scanforge-cli        # target/release/scanforge

# Desktop dual-mode app (needs platform webview libraries; see Tauri prerequisites)
npm install
npx tauri build --no-bundle                  # single binary: src-tauri/target/release/ScanForge
npx tauri build --bundles appimage           # Linux single-file AppImage
npx tauri build --bundles app,dmg            # macOS .app + DMG

# Web version
cargo install wasm-pack   # or use a prebuilt wasm-pack binary
wasm-pack build crates/scanforge-wasm --target web --release --out-dir ../../web/pkg
# then serve web/ with any static file server
```

### CI and releases

GitHub Actions, push-triggered (no manual dispatch dependency):

- **`ci.yml`** — every push/PR: `cargo fmt --check`, clippy with warnings
  denied, unit + integration tests, WebAssembly build, frontend JS syntax
  check, CLI smoke tests (`-?` help, formatted errors with exit codes,
  units gate, conversion, views generation), responsive-CSS gate.
- **`build.yml`** — Windows single-file `ScanForge.exe` (icon + version
  info verified in CI, signed with certificate fingerprint
  verification; the job **fails** rather than ship unsigned if the
  `WINDOWS_CERT_PASSWORD` secret is missing) and Linux single-file
  `ScanForge.AppImage` (icon/desktop entry verified). Both are
  smoke-tested in CLI mode (`-?`, `--version`, error exit codes).
  Pushing a `v*` tag publishes a GitHub Release with exactly those
  artifacts.
- **`macos.yml`** — macOS Apple Silicon DMG (dual-mode `.app` inside;
  bundle executable smoke-tested as CLI) on `macos-15`, decoupled
  so a scarce macOS runner never holds a release hostage; the DMG attaches
  to the release when it lands.
- **`pages.yml`** — builds the WASM package and deploys `web/` to GitHub
  Pages. (Pages is enabled once by hand in Settings → Pages; a failed
  deploy job is never re-run — a fresh push replaces it, because re-running
  duplicates the Pages artifact and wedges the deploy.)

Version numbers live in the workspace `Cargo.toml`, `src-tauri/Cargo.toml`,
`src-tauri/tauri.conf.json`, and `package.json`, and are kept in agreement.

## License

ScanForge is licensed under the **Apache License, Version 2.0** — see
[LICENSE](LICENSE) and [NOTICE](NOTICE).

In plain language: you may use, copy, modify, and share this code, including
in commercial products, as long as you keep the copyright and license
notices and state what you changed. The license includes an express patent
grant from contributors, and it comes with no warranty. Copyright © 2026
Wade Feltman.

Third-party notices: LAZ decompression uses the `laz` crate by Thomas
Montaigu (Apache-2.0), with `byteorder` (MIT OR Unlicense) and
`num-traits` (MIT OR Apache-2.0). See [NOTICE](NOTICE).
