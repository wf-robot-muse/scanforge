//! The one help content source shared by every ScanForge front-end.
//!
//! Wade's rule (2026-12-21): the CLI `-?`/`-h`/`--help` output, the
//! desktop GUI's primary help modal and per-section ⓘ modals, and the
//! web version's identical modals must never drift apart. So the help
//! lives here exactly once, as structured topics:
//!
//! * [`HELP_TOPICS`] — every topic, grouped (Tasks / Options / Command
//!   line / About), each with a stable `id` the front-ends use to open
//!   the right section modal.
//! * [`help_text`] — the plain-text rendering the CLI prints.
//! * [`help_topics_json`] — the same topics as JSON for the GUI/web
//!   modals (hand-rolled escaping; the core has zero dependencies).
//!
//! Adding an option means adding its topic here; the CLI help, both
//! help modals, and the completeness tests all pick it up.

/// One help topic: a titled explanation in a group.
///
/// `id` is the stable key front-ends attach to a section's ⓘ button
/// (e.g. the Units field carries `data-help="units"`). `body` is plain
/// text; paragraphs are separated by blank lines and command examples
/// are indented four spaces. The token `{VERSION}` in a body is
/// replaced with the running version when rendered.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HelpTopic {
    /// Stable section key (`convert`, `units`, `views-section`, ...).
    pub id: &'static str,
    /// Modal group heading (`Tasks`, `Options`, ...).
    pub group: &'static str,
    /// Topic title shown in modals and CLI help.
    pub title: &'static str,
    /// Plain-text explanation (see type docs for conventions).
    pub body: &'static str,
}

/// Every help topic, in display order. This is the complete list —
/// the primary help modal and CLI `-?` show all of it.
pub const HELP_TOPICS: &[HelpTopic] = &[
    HelpTopic {
        id: "convert",
        group: "Tasks",
        title: "Convert",
        body: "Convert between the formats photogrammetry and scanning tools \
               use. Inputs: PLY and OBJ+MTL+textures (mesh or point cloud, \
               detected automatically), E57 and LAS point clouds, and GLB \
               meshes. Outputs: DXF, OBJ+MTL+textures, GLB, E57, and LAS. LAZ \
               (LASzip-compressed LAS) input is decompressed point-by-point \
               in a bounded-memory stream, so large .laz files convert \
               without loading into RAM.\n\n\
               Destination-first: pick where the result is going and \
               ScanForge writes that application's package — AutoCAD (DXF + \
               E57 + texture sidecar), ReCap (E57 + LAS), or 3ds Max (GLB + \
               OBJ). With no destination and no explicit formats, the AutoCAD \
               package is the default. Or name explicit formats instead of a \
               destination (see Destination / package). Everything \
               convertible is converted per format — geometry, color, alpha, \
               classification, GPS, scalar fields, UVs, materials/texture — \
               and anything a format cannot carry is named in the report with \
               the reason, with sidecars (texture image, attributes CSV) \
               where they preserve the data.\n\n\
               Every conversion creates a job folder — <name>_scanforge/ \
               containing the package files, any sidecars, and \
               scanforge-report.txt — even for a single file. PLY to DXF \
               streams with \
               bounded memory and resumes after interruption; other formats \
               convert in memory. The convert subcommand is optional: the \
               bare form converts too.\n\n\
               E57 and LAS hold points only, so a mesh converted to them \
               is surface-sampled: points placed exactly on the faces at \
               a target spacing, 5 mm by default, colored from the \
               texture where UVs+texture exist, else vertex/face/material \
               color (see Sample spacing). Point-cloud inputs are never \
               resampled.\n\n\
               scanforge scan.ply -u m\n\
               scanforge convert house.ply --to autocad -u m\n\
               scanforge convert house.ply --to recap -u m --sample-spacing 50mm\n\
               scanforge convert scan.e57 --to recap -u m\n\
               scanforge mesh.obj -u m -f dxf,obj,glb",
    },
    HelpTopic {
        id: "views",
        group: "Tasks",
        title: "Views",
        body: "Generate the six principal orthogonal views — front, back, left, \
               right, top, bottom — from any input Convert accepts: PLY, OBJ \
               (+MTL and textures beside it), E57, LAS, LAZ, and GLB, mixed \
               freely in one batch. Each file gets its own <name>_views/ folder \
               with <name>_front.png, <name>_front.dxf, and so on, plus \
               scanforge-report.txt. The model is auto-aligned to its principal \
               axes (PCA: up follows the file's +Z, front is the long facade). \
               Multi-scan E57 and multi-mesh GLB files produce one combined \
               view set.\n\n\
               Mesh inputs render shaded faces in PNG — full texture by \
               default, else material, face, or vertex color. Point inputs \
               render colored points: RGB where present, else classification \
               colors automatically, else intensity shading, else plain. DXFs \
               are true-scale vector linework (visible edges for meshes, \
               show-through acceptable; projected points for point clouds) on \
               GEOMETRY / DIMENSIONS / TEXT layers. Each view carries a scale \
               bar and overall dimensions unless dimensions are turned off. \
               Units: an explicit -u wins, else units declared in the file \
               (E57/GLB declare meters by spec), else a missing-units error \
               for that file only.\n\n\
               Honest limits: PCA cannot know which long side is a building's \
               real front, so front/back may be swapped versus intent. The top \
               view is a roof plan; use the section cut for a floor plan. Mesh \
               DXF linework is a visible-edge approximation, not full \
               hidden-line removal; the PNG is the exact-visibility reference. \
               A missing OBJ .mtl/texture is not an error — the report notes \
               the plain-shading fallback.\n\n\
                   scanforge views house.ply -u m\n\
                   scanforge views house.obj -u m\n\
                   scanforge views scan.e57\n\
                   scanforge views cloud.las -u m\n\
                   scanforge views cloud.laz -u m\n\
                   scanforge views model.glb\n\
                   scanforge views house.obj scan.e57 cloud.laz model.glb -u m --views front,top -f png",
    },
    HelpTopic {
        id: "destination",
        group: "Options",
        title: "Destination / package",
        body: "Where is the result going? The destination picks a package of \
               formats that application works best with, so you do not have \
               to know the format matrix: AutoCAD gets DXF (the drawing) + \
               E57 (the full point data) + the texture image as a sidecar; \
               ReCap gets E57 + LAS (its two native point formats); 3ds Max \
               gets GLB (materials/texture embedded) + OBJ+MTL. The job \
               report names what each format in the package converted and \
               what it could not carry.\n\n\
               No destination and no explicit formats means the AutoCAD \
               package. Explicit formats (-f on the command line, the format \
               picker in the GUI/web) replace the package entirely — use them \
               for a single format (-f dxf is the old DXF-only behavior) or a \
               custom set. Destination and explicit formats together are \
               refused as ambiguous: choose one.\n\n\
               Units per format: E57 and GLB store meters by \
               specification, so ScanForge scales their coordinates to \
               true meters whatever output unit you chose, and the report \
               says so. LAS declares its unit in the file (GeoKey linear \
               units), so LAS follows the output unit. OBJ is unitless: \
               coordinates are written as-is with a units comment, and the \
               importing application unit setting decides the size. DXF \
               declares its unit in the header (INSUNITS).\n\n\
               --to autocad|recap|3dsmax      destination package (convert)\n\
               -f, --format dxf,obj,glb,e57,las   explicit formats instead",
    },
    HelpTopic {
        id: "file",
        group: "Options",
        title: "File / type",
        body: "Inputs: PLY (.ply, ASCII or binary), OBJ+MTL+textures (.obj), \
               E57 (.e57), LAS/LAZ (.las/.laz), and GLB (.glb) — the exports \
               Metashape, Geomagic, Blender, and ZBrush produce. Mesh or \
               point cloud is detected automatically from the file: faces \
               mean mesh, vertices/points only means point cloud. Forcing the \
               wrong mode is an error, never a silent conversion — a mesh \
               converted as points would lose all its faces.\n\n\
               Every file shows a compact metadata line — kind, vertex/face \
               counts, dimensions, declared units, color/normals/UV+texture, \
               classification, CRS/GPS, lighting — so what the file carries \
               is visible before converting. The full inventory (fields, \
               bounds, materials, comments, notes) is in the job report and \
               from the inspect command. Absent texture/GPS/lighting are \
               stated, not hidden.\n\n\
               LAZ (.laz) is LASzip-compressed LAS: it is decompressed \
               point-by-point in a bounded-memory stream (resume restarts \
               at chunk boundaries) and otherwise behaves exactly like \
               LAS. Views accept the same inputs as Convert — PLY, OBJ, \
               E57, LAS, LAZ, and GLB — and the metadata line names the \
               view render type (shaded faces, textured faces, or points); \
               a LAZ/LAS file with no declared units says so, so units can \
               be chosen below.\n\n\
               Wildcards (*, ?) are expanded by ScanForge itself, so they \
               work the same on Windows, macOS, and Linux. In a batch, one \
               bad file does not stop the rest; the summary lists failures \
               with reasons.\n\n\
               -m, --mode <auto|mesh|point>    (default: auto)\n\
               scanforge inspect house.ply\n\
               scanforge inspect scan.e57 cloud.las -q",
    },
    HelpTopic {
        id: "units",
        group: "Options",
        title: "Units in file / output units",
        body: "Required — ScanForge never guesses. Most of these formats \
               carry no reliable unit information, so a coordinate of 1.0 \
               could be a meter, a foot, or a millimeter, and guessing wrong \
               would silently produce output at the wrong size. Conversion \
               refuses to run until the units are declared.\n\n\
               Declared in the file: some files declare their units — a PLY \
               or OBJ header comment (for example \"units: meters\"); E57 and \
               GLB declare meters by specification, and LAS declares its \
               unit in GeoKey metadata when present (ScanForge always \
               writes that declaration). When \
               a file declares units, ScanForge uses that unit as-is — output \
               unchanged — and says so: \"Units: meters (declared in file) — \
               output unchanged.\" That applies per file in a batch. An \
               explicit units choice always overrides the file's declaration, \
               and conflicting declarations are trusted neither way: \
               ScanForge asks instead. Units are never guessed from the size \
               of the coordinates.\n\n\
               Same unit (label only): coordinates are copied unchanged and \
               the outputs are labelled with that unit (AutoCAD INSUNITS in \
               DXF, GeoKey units in LAS, a units comment in OBJ; E57 and GLB \
               are always true meters). Insert a DXF into a \
               drawing in another unit and AutoCAD rescales on insert, \
               because the label tells it to.\n\n\
               Different output unit: coordinates are scaled during \
               conversion and the outputs (and view dimensions) are labelled \
               with the output unit. Scaling only happens when you explicitly \
               name a different target, so there is no silent double-scaling \
               risk. E57 and GLB are the exception: they store meters by \
               specification, so ScanForge scales them to true meters \
               whatever output unit you chose (a feet job still gets a \
               meters E57/GLB at true size) and the report says so. LAS \
               follows the output unit and declares it (GeoKey); OBJ is \
               unitless and follows it by comment only.\n\n\
               Supported units: mm, cm, m, km, in, ft, yd, mi — full names \
               work too (meters, feet).\n\n\
               -u, --units <unit>            label only, e.g. -u m\n\
               -u, --units <source:target>   scale, e.g. -u m:ft",
    },
    HelpTopic {
        id: "reduce",
        group: "Options",
        title: "Reduce",
        body: "Reduce detail to shrink the output — DXF is a text format, and \
               AutoCAD slows down hard with millions of POINT entities or mesh \
               faces. Off by default; without it, everything is preserved.\n\n\
               Two forms: a percentage kept (25% keeps a quarter) or a target \
               count (500000 aims for about half a million faces/points, \
               whatever the input size). Point clouds are thinned evenly with \
               an exact count. Meshes are simplified by vertex clustering \
               (approximate count; the summary reports what was actually \
               achieved). Asking to reduce to more than the input has is an \
               error with an explanation, not a no-op.\n\n\
                   -r, --reduce <percent%|count>   e.g. -r 25%  or  -r 500000",
    },
    HelpTopic {
        id: "sample-spacing",
        group: "Options",
        title: "Sample spacing (mesh to points)",
        body: "E57 and LAS hold points only. When a mesh is converted to \
               them — directly, or as the point outputs inside the AutoCAD \
               (E57) and ReCap (E57 + LAS) packages — ScanForge samples \
               points exactly on the mesh faces at a target spacing, 5 mm \
               by default, instead of writing only the mesh vertices. Each \
               point is colored from the texture where UVs and a texture \
               image exist, else interpolated vertex color, else face or \
               material color; classification, normals, and scalar fields \
               carry over too. Mesh formats (DXF, OBJ, GLB) always keep \
               the mesh, and point-cloud inputs are never resampled.\n\n\
               Spacing is a physical length, independent of the source and \
               output units: 5 mm spacing is 5 mm whether the file is in \
               meters or feet. Point count falls with the square of the \
               spacing (double the spacing, quarter the points) and grows \
               with surface area: a house-sized mesh at 5 mm is roughly \
               20 million points and hundreds of megabytes per point file. \
               The report states the spacing, the point count, and the \
               estimated file sizes; over 10 million points it warns \
               plainly and proceeds, and over 100 million it refuses and \
               asks for a larger spacing. Reduce, when set, applies after \
               sampling (it thins the sampled points).\n\n\
               Values: a length with a unit suffix (5mm, 1cm, 0.005m, \
               0.25in, 0.1ft), a bare number meaning millimeters (50 = \
               50 mm), or off to write the mesh vertices only (the \
               pre-v1.3.0 behavior). Empty means the 5 mm default.\n\n\
                   --sample-spacing <length|off>   e.g. --sample-spacing 50mm\n\
                   scanforge convert house.ply --to recap -u m --sample-spacing 50mm",
    },
    HelpTopic {
        id: "output",
        group: "Options",
        title: "Output folder",
        body: "The output root: every job creates its own folder under it — \
               <name>_scanforge/ for conversions and <name>_views/ for views \
               (view files + report). Default root: beside each input file. A \
               root given here is created if missing. -o names the root \
               folder, never a single file. In the web version the job folder \
               downloads as one ZIP (<name>_scanforge.zip / \
               <name>_views.zip).\n\n\
               Conversion job folder contents follow the destination package: \
               AutoCAD — <name>.dxf, <name>.e57, texture image sidecar when \
               the source declares one, scanforge-report.txt. ReCap — \
               <name>.e57, <name>.las, report. 3ds Max — <name>.glb, \
               <name>.obj (plus <name>.mtl and texture when materials exist), \
               report. Explicit formats write exactly those files. An \
               attributes sidecar (<name>-attributes.csv) is added when \
               classification/intensity/GPS/scalar fields need preserving for \
               a format that cannot carry them. The report always lists every \
               file written, what converted, and what could not, per format.\n\n\
               -o, --output <folder>    output root for job folders",
    },
    HelpTopic {
        id: "resume",
        group: "Options",
        title: "Resume / restart",
        body: "The DXF part of a conversion writes to <output>.partial with a \
               checkpoint file beside it. If a conversion is interrupted \
               (crash, cancel, power loss, disk full), running the same \
               conversion again resumes the DXF automatically from the last \
               checkpoint; the other package formats simply restart. If the \
               input or options changed since the interruption, ScanForge \
               refuses to resume and explains exactly what changed — resuming \
               would splice two different conversions into one DXF. Restart \
               discards the checkpoint and converts from scratch. Views have \
               no checkpoint; re-running regenerates the set. The web version \
               converts in one pass (a browser tab has nowhere durable to \
               keep a checkpoint).\n\n\
               --restart    discard checkpoint, convert from scratch",
    },
    HelpTopic {
        id: "views-which",
        group: "Options",
        title: "Views: which views",
        body: "Which of the six principal views to generate. All six by \
               default (front, back, left, right, top, bottom), each as its \
               own file — not a contact sheet. Tap a chip to toggle a view.\n\n\
                   --views <front,back,left,right,top,bottom>\n\
                   scanforge views scan.ply -u ft --views top,front -f dxf",
    },
    HelpTopic {
        id: "views-format",
        group: "Options",
        title: "Views: formats",
        body: "PNG renders and DXF linework, both by default. PNG is the \
               shaded orthographic render with title, dimension lines, and \
               scale bar drawn on. DXF is true-scale vector linework in the \
               output unit, ready to measure in AutoCAD, with annotations on \
               their own layers so they can be toggled there.\n\n\
               -f, --format <png|dxf|png,dxf>   (views; default png,dxf)\n\
               -f, --format dxf,obj,glb,e57,las   (convert; explicit formats instead of a destination package)",
    },
    HelpTopic {
        id: "views-section",
        group: "Options",
        title: "Views: section cut",
        body: "Add a section-cut plan at a chosen height above the model's \
               bottom, in output units — the floor plan the top view cannot \
               give (the top view is a roof plan). Meshes are cut exactly \
               (triangle/plane intersection segments); point clouds gather \
               points in a slab around the cut. Writes \
               <name>_section.png/.dxf. Leave empty for no section. The \
               section slab thickness sets the total slab thickness \
               centered on the cut (default: a thin slab, 2% of the model \
               height); meshes also draw the slab-bound cuts faintly.\n\n\
                   --section <height>   e.g. --section 4 with -u m:ft cuts \
               4 feet up\n\
                   --section-thickness <thickness>   e.g. --section 1.2 \
               --section-thickness 0.3",
    },
    HelpTopic {
        id: "views-size",
        group: "Options",
        title: "Views: image size",
        body: "PNG long-edge size in pixels. Default 2048; range 64 to 16384. \
               Larger images show finer detail and take longer to render.\n\n\
                   --size <pixels>   e.g. --size 4096",
    },
    HelpTopic {
        id: "views-dimensions",
        group: "Options",
        title: "Views: scale + dimensions",
        body: "On by default: each view carries a round-number scale bar and \
               the model's overall dimensions, labelled in the output unit. In \
               DXF they sit on DIMENSIONS / TEXT layers; in PNG they are drawn \
               on the image. Title, dimensions, and scale bar sit in margin \
               bands around the model — never over it — and the model is \
               scaled to fit the remaining area. Turn off for clean \
               linework/renders only.\n\n\
                   --no-dimensions",
    },
    HelpTopic {
        id: "views-appearance",
        group: "Options",
        title: "Views: appearance",
        body: "How PNG views are colored. Color / texture (the default) renders \
               the file as it is: full texture on mesh faces, else material, \
               face, or vertex color; points in RGB, else classification \
               colors, else intensity shading. Plain ignores file color and \
               texture: flat-shaded faces and depth-shaded points, so form \
               reads without a busy texture. Line is linework only: visible \
               mesh edges and ink points on white. DXF views are always \
               true-scale linework, whatever the appearance.\n\n\
                   -a, --appearance <color|plain|line>   (views; default color)",
    },
    HelpTopic {
        id: "views-point-size",
        group: "Options",
        title: "Views: point size",
        body: "Point rendering size in PNG views. Auto (the default) sizes \
               points by density: sparse clouds get large points so the \
               surface reads, dense clouds get single pixels. Small, medium, \
               and large force a size — large helps a sparse scan print, \
               small keeps a dense cloud crisp. DXF point entities have no \
               size; this affects PNGs only.\n\n\
                   -p, --point-size <auto|small|medium|large>   (views; \
               default auto)",
    },
    HelpTopic {
        id: "progress",
        group: "Options",
        title: "Progress",
        body: "The progress bar shows file n of total, the current stage, \
               percent, records processed of total, throughput, ETA, and \
               output size — in the GUI and on the command line. On the \
               command line it is a single updating line on stderr, suppressed \
               by --quiet and when stderr is not a terminal, so scripts and \
               logs stay clean. Cancel keeps the checkpoint; converting again \
               resumes.\n\n\
                   -q, --quiet    suppress progress and summaries (errors \
               still print)",
    },
    HelpTopic {
        id: "output-history",
        group: "Options",
        title: "Output history",
        body: "The Output button opens the execution history: every Convert / Generate Views run, newest first, with its task, file, time, status, and duration. Select a run to see its full output log; the current run is pinned at the top and updates live. History persists across restarts (desktop: app data, 8 MiB cap; web: browser storage, 2 MiB cap; at most 500 runs, oldest pruned first) and stores the text log only, never file contents or thumbnails. Clear history wipes it without disturbing a running job. After a file succeeds it is removed from the upload box and its memory released — the run stays in history; failed or cancelled files stay loaded so you can retry.",
    },
    HelpTopic {
        id: "errors",
        group: "Options",
        title: "Errors",
        body: "Every failure explains what ScanForge was doing, why it \
               failed, and what to do about it — including the record index \
               and byte offset for corrupt files, and the correct form plus \
               an example for command-line mistakes. Command-line exit codes \
               are stable per category so scripts can react to the kind of \
               failure: 0 success, 2 usage, 3 units not declared, 4 invalid \
               option, 5 input unreadable, 6 invalid PLY, 7 truncated PLY, 8 \
               unsupported PLY feature, 9 mode mismatch, 10 output \
               unwritable, 11 disk full, 12 checkpoint mismatch, 13 reduce \
               target too large, 14 cancelled, 15 internal error, 16 invalid \
               input (non-PLY), 17 truncated input (non-PLY), 18 unsupported \
               input feature (for example an unrecognized file \
               format). In a batch, the exit code is that of the first \
               failure.",
    },
    HelpTopic {
        id: "cli",
        group: "Command line",
        title: "All switches",
        body: "The same ScanForge file is the GUI and the CLI: open it with \
               no arguments for the window, run it with arguments for the \
               command line. Every switch has short and long forms that do \
               exactly the same thing (except --to, which is long-only), and \
               accepts --name value or --name=value. The convert subcommand \
               is optional; inspect prints file metadata without converting.\n\n\
               scanforge [convert] [OPTIONS] <input> [...]   convert (PLY/OBJ/E57/LAS/GLB)\n\
               scanforge views [OPTIONS] <input> [...]       views (PLY/OBJ/E57/LAS/LAZ/GLB)\n\
               scanforge inspect <file> [...]                metadata only (-q: one line each)\n\n\
               -u, --units <unit|source:target>   declared units (required unless the file declares them)\n\
               --to <autocad|recap|3dsmax>        destination package (convert; default autocad)\n\
               -f, --format <list>                dxf,obj,glb,e57,las (convert) / png,dxf (views)\n\
               -o, --output <folder>              output root for job folders\n\
               -m, --mode <auto|mesh|point>       geometry kind (convert)\n\
               -r, --reduce <percent%|count>      reduce detail\n\
               --sample-spacing <length|off>      mesh-to-points spacing (convert; default 5mm)\n\
               --views <list>                     which views (views)\n\
               --section <height>                 section cut (views)\n\
               --section-thickness <thickness>    section slab thickness (views)\n\
               --size <pixels>                    PNG size (views)\n\
               -a, --appearance <color|plain|line>   PNG coloring (views)\n\
               -p, --point-size <auto|small|medium|large>   point size (views)\n\
               --no-dimensions                    no scale/dimensions (views)\n\
               --restart                          discard checkpoint (convert)\n\
               -q, --quiet                        suppress progress/summaries (inspect: one line per file)\n\
               -h, -?, --help                     show this help\n\
               -V, --version                      show version",
    },
    HelpTopic {
        id: "examples",
        group: "Command line",
        title: "Examples",
        body: "scanforge scan.ply -u m\n\
               Convert scan.ply (meters) into scan_scanforge/ — the default \
               AutoCAD package (scan.dxf + scan.e57 + report), labelled \
               meters, coordinates unchanged.\n\n\
               scanforge convert house.ply --to autocad -u m\n\
               The same AutoCAD package, with the destination named \
               explicitly.\n\n\
               scanforge convert scan.e57 --to recap -u m\n\
               ReCap package: scan.e57 + scan.las + report in \
               scan_scanforge/.\n\n\
               scanforge convert mesh.obj --to 3dsmax -u m:ft\n\
               3ds Max package (mesh.glb + mesh.obj/.mtl), scaled meters to \
               feet.\n\n\
               scanforge mesh.ply -u m -f dxf\n\
               DXF only — explicit formats replace the destination package.\n\n\
               scanforge convert house.ply --to recap -u m --sample-spacing 50mm\n\
               ReCap package from a mesh: E57 + LAS surface-sampled at \
               50 mm spacing (the default is 5 mm, roughly 100x the \
               points). --sample-spacing off writes mesh vertices only.\n\n\
               scanforge cloud.las -u m -f e57,las -r 500000\n\
               Thin a LAS point cloud to about 500,000 points, written as E57 \
               + LAS.\n\n\
               scanforge scan.ply -u m:ft -o converted/\n\
               Convert meters to feet (coordinates scaled), job folder under \
               converted/.\n\n\
               scanforge *.ply -u m -o converted/\n\
               Batch-convert every PLY into job folders under converted/. One \
               bad file does not stop the batch.\n\n\
               scanforge inspect house.ply\n\
               Print the metadata line plus the full inventory (format, \
               counts, dimensions, units, color, classification, CRS/GPS, \
               lighting).\n\n\
               scanforge inspect scan.e57 cloud.las -q\n\
               One metadata line per file, nothing else.\n\n\
               scanforge views house.ply -u m\n\
               Six views, PNG + DXF, dimensions in meters.\n\n\
               scanforge views house.ply -u m:ft --section 4 -o views/\n\
               Views scaled to feet, plus a floor-plan section 4 ft up.\n\n\
               scanforge views scan.ply -u ft --views top,front -f dxf\n\
               Just the top and front DXF linework.\n\n\
               scanforge views house.obj -u m\n\
               OBJ mesh views; house.mtl and its textures are read from \
               beside the OBJ and render in full. No MTL means plain \
               shading, noted in the report.\n\n\
               scanforge views scan.e57\n\
               E57 point-cloud views; no -u needed (E57 declares meters). \
               Points render in RGB, else classification colors, else \
               intensity shading.\n\n\
               scanforge views cloud.las -u m\n\
               scanforge views cloud.laz -u m\n\
               LAS/LAZ point-cloud views. Units must be given unless the \
               file declares them.\n\n\
               scanforge views model.glb\n\
               GLB mesh (or points) views; no -u needed (GLB declares \
               meters). Texture/material/vertex color render as in the \
               file.\n\n\
               scanforge views house.obj scan.e57 -u m --appearance plain \
               -p large\n\
               Mixed batch, plain shading, large points; each file gets its \
               own <name>_views/ folder and one bad file does not stop the \
               batch.",
    },
    HelpTopic {
        id: "about",
        group: "About",
        title: "Version / license",
        body: "ScanForge {VERSION} — © Wade Feltman. Licensed under the Apache \
               License, Version 2.0: you may use, copy, modify, and share this \
               code, including in commercial products, as long as you keep the \
               copyright and license notices and state what you changed. The \
               license includes an express patent grant and comes with no \
               warranty.\n\n\
               One file, both jobs: open ScanForge with no arguments for the \
               GUI; run it with arguments for the CLI. Windows needs the \
               Microsoft WebView2 runtime for the GUI (preinstalled on Windows \
               11 and current Windows 10). Linux is an AppImage (chmod +x \
               once; needs FUSE or --appimage-extract-and-run). On macOS the \
               CLI is the executable inside ScanForge.app \
               (Contents/MacOS/ScanForge) — symlink it as scanforge for \
               convenience. The web version converts locally in your browser; \
               nothing is uploaded.",
    },
];

/// Render one topic body with the version token substituted.
///
/// Command/example lines are (re)indented with four spaces here:
/// Rust string line-continuation strips leading whitespace in the
/// topic literals above, and the GUI/web modal renderer treats
/// 4-space lines as code blocks — so the indent is restored in the
/// one shared rendering path both JSON and CLI text use.
fn render_body(body: &str) -> String {
    let body = body.replace("{VERSION}", crate::VERSION);
    body.lines()
        .map(|line| {
            let trimmed = line.trim_start();
            let is_command = trimmed.starts_with("scanforge ")
                || trimmed.starts_with("--")
                || (trimmed.starts_with('-')
                    && trimmed[1..2]
                        .chars()
                        .all(|c| c.is_ascii_alphabetic() || c == '?'));
            if is_command && !line.starts_with("    ") {
                format!("    {trimmed}")
            } else {
                line.to_string()
            }
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// The full plain-text help the CLI prints for `-?` / `-h` / `--help`:
/// header, usage, then every topic in group order. Generated from
/// [`HELP_TOPICS`] so it can never miss a topic the modals show.
pub fn help_text() -> String {
    let mut out = String::new();
    out.push_str(
        "ScanForge — convert PLY, OBJ, E57, LAS, and GLB files into destination\n\
         packages for AutoCAD, ReCap, and 3ds Max (or explicit DXF/OBJ/GLB/E57/\n\
         LAS formats), inspect file metadata, and generate six principal\n\
         orthogonal views (PNG + DXF) from PLY, OBJ, E57, LAS, LAZ, or GLB.\n\n\
         USAGE:\n    \
             scanforge [convert] [OPTIONS] <input> [...]   convert (default: AutoCAD package)\n    \
             scanforge views [OPTIONS] <input> [...]       orthogonal views (all inputs)\n    \
             scanforge inspect <file> [...]                print metadata (-q: one line each)\n\n    \
             Open ScanForge with no arguments for the GUI window; run it with\n    \
             arguments for the command line. Mesh vs. point cloud is detected\n    \
             automatically from the file.\n",
    );
    let mut group = "";
    for topic in HELP_TOPICS {
        if topic.group != group {
            group = topic.group;
            out.push_str(&format!("\n{}:\n", group.to_uppercase()));
        }
        out.push_str(&format!("\n{}:\n", topic.title));
        for line in render_body(topic.body).lines() {
            if line.is_empty() {
                out.push('\n');
            } else if line.starts_with("    ") {
                // Command/example lines keep their shape (extra indent).
                out.push_str("    ");
                out.push_str(line.trim_end());
                out.push('\n');
            } else {
                // Prose wraps at 76 columns so `-?` stays readable in
                // an 80-column terminal.
                for wrapped in wrap_line(line.trim(), 72) {
                    out.push_str("    ");
                    out.push_str(&wrapped);
                    out.push('\n');
                }
            }
        }
    }
    out
}

/// Greedy word-wrap one prose line to `width` columns.
fn wrap_line(line: &str, width: usize) -> Vec<String> {
    let mut lines = Vec::new();
    let mut current = String::new();
    for word in line.split_whitespace() {
        if !current.is_empty() && current.len() + 1 + word.len() > width {
            lines.push(std::mem::take(&mut current));
        }
        if !current.is_empty() {
            current.push(' ');
        }
        current.push_str(word);
    }
    if !current.is_empty() {
        lines.push(current);
    }
    if lines.is_empty() {
        lines.push(String::new());
    }
    lines
}

/// Escape a string for inclusion in JSON (quotes, backslashes, and
/// control characters; everything else passes through as UTF-8).
fn json_escape(text: &str) -> String {
    let mut out = String::with_capacity(text.len() + 2);
    for ch in text.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => out.push_str(&format!("\\u{:04x}", c as u32)),
            c => out.push(c),
        }
    }
    out
}

/// All help topics as a JSON array —
/// `[{"id":..,"group":..,"title":..,"body":..}, ...]` — for the GUI and
/// web help modals. Same content as [`help_text`], structured.
pub fn help_topics_json() -> String {
    let mut out = String::from("[");
    for (index, topic) in HELP_TOPICS.iter().enumerate() {
        if index > 0 {
            out.push(',');
        }
        out.push_str(&format!(
            "{{\"id\":\"{}\",\"group\":\"{}\",\"title\":\"{}\",\"body\":\"{}\"}}",
            json_escape(topic.id),
            json_escape(topic.group),
            json_escape(topic.title),
            json_escape(&render_body(topic.body)),
        ));
    }
    out.push(']');
    out
}

/// Look up one topic by its stable id (section-modal content).
pub fn help_topic(id: &str) -> Option<&'static HelpTopic> {
    HELP_TOPICS.iter().find(|topic| topic.id == id)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Every switch the CLI accepts must appear in the shared help, so
    /// `-?`, the GUI modal, and the web modal all document it.
    #[test]
    fn help_covers_every_switch_and_topic() {
        let text = help_text();
        for switch in [
            "--to",
            "--units",
            "--output",
            "--format",
            "--mode",
            "--reduce",
            "--sample-spacing",
            "--views",
            "--section",
            "--section-thickness",
            "--size",
            "--appearance",
            "--point-size",
            "-a",
            "-p",
            "--no-dimensions",
            "--restart",
            "--quiet",
            "--help",
            "-?",
            "--version",
            "-u",
            "-o",
            "-f",
            "-m",
            "-r",
            "-q",
            "-h",
            "-V",
        ] {
            assert!(text.contains(switch), "help text missing {switch}");
        }
        for id in [
            "convert",
            "destination",
            "views",
            "file",
            "units",
            "reduce",
            "sample-spacing",
            "output",
            "resume",
            "views-which",
            "views-format",
            "views-section",
            "views-size",
            "views-dimensions",
            "views-appearance",
            "views-point-size",
            "progress",
            "errors",
            "cli",
            "examples",
            "about",
        ] {
            let topic = help_topic(id).unwrap_or_else(|| panic!("missing topic {id}"));
            assert!(
                text.contains(topic.title),
                "help text missing {}",
                topic.title
            );
        }
        // Groups appear in order.
        let tasks = text.find("TASKS:").unwrap();
        let options = text.find("OPTIONS:").unwrap();
        let cli = text.find("COMMAND LINE:").unwrap();
        let about = text.find("ABOUT:").unwrap();
        assert!(tasks < options && options < cli && cli < about);
        assert!(text.contains("scanforge convert house.ply --to autocad -u m"));
        assert!(text.contains("scanforge inspect house.ply"));
        assert!(text.contains("Destination / package"));
        assert!(text.contains(crate::VERSION));
        assert!(!text.contains("{VERSION}"));
    }

    #[test]
    fn topics_json_is_well_formed_and_complete() {
        let json = help_topics_json();
        assert!(json.starts_with('[') && json.ends_with(']'));
        assert_eq!(json.matches("\"id\":").count(), HELP_TOPICS.len());
        for topic in HELP_TOPICS {
            assert!(json.contains(&format!("\"id\":\"{}\"", topic.id)));
            assert!(json.contains(&json_escape(topic.title)));
        }
        // Command lines carry the 4-space code indent for modals.
        assert!(json.contains("\\n    scanforge scan.ply -u m"), "{json}");
        // No unescaped control characters inside the JSON text.
        assert!(!json.chars().any(|c| (c as u32) < 0x20));
    }

    #[test]
    fn topic_ids_are_unique() {
        let mut ids: Vec<&str> = HELP_TOPICS.iter().map(|t| t.id).collect();
        ids.sort_unstable();
        ids.dedup();
        assert_eq!(ids.len(), HELP_TOPICS.len());
    }
}
