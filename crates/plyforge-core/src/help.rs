//! The one help text shared by the CLI (`--help`), the desktop GUI help
//! dialog, and the web version, so every front-end explains PlyForge
//! identically — including the worked examples.

/// Full help text (plain text, 80-column friendly).
pub const HELP_TEXT: &str = "\
PlyForge — convert PLY files (mesh or point cloud) to AutoCAD DXF,
and generate six principal orthogonal views (PNG + DXF).

USAGE:
    plyforge [OPTIONS] <input.ply> [more.ply ...]     convert to DXF
    plyforge views [OPTIONS] <input.ply> [...]        orthogonal views

    The desktop app and web version offer the same options in a window.
    Mesh vs. point cloud is detected automatically from the file.

UNITS (required — PlyForge never guesses):
    PLY files carry no unit information, so you must declare what the
    coordinates mean. Conversion refuses to run until you do.

    -u m        The PLY is in meters. Coordinates are copied unchanged
                and the DXF is labelled meters (AutoCAD INSUNITS). If
                the DXF is inserted into a feet-based drawing, AutoCAD
                rescales it on insert because the label tells it to.
    -u m:ft     The PLY is in meters; convert to feet. Coordinates are
                scaled and the DXF is labelled feet.

    Supported units: mm, cm, m, km, in, ft, yd, mi
    (full names work too: -u meters, -u feet, -u meters:feet)

OPTIONS:
    -o, --output <file|folder>
                Where to write the DXF. Default: beside each input,
                same name with a .dxf extension. With multiple inputs,
                give a folder. A single input may name the exact file.
    -f, --format <format>
                Output format. Conversion writes dxf (the default and
                currently only choice); the switch exists so future
                formats slot in without changing scripts.
    -m, --mode <auto|mesh|point>
                Geometry kind. Default auto detects from the file: a
                face element means mesh, vertices only means point
                cloud. Forcing the wrong mode is an error, not a
                silent conversion — a mesh converted as points would
                lose all its faces.
    -r, --reduce <percent%|count>
                Reduce detail to shrink the output. Two forms:
                  -r 25%      keep 25% of the faces/points
                  -r 500000   aim for about 500,000 faces/points
                Point clouds are thinned evenly (exact count). Meshes
                are simplified by vertex clustering (approximate count;
                the summary reports what was actually achieved).
                Without --reduce, everything is preserved.
    -u, --units <unit|source:target>
                Declared units, as explained above. Required.
        --restart
                Discard any checkpoint from an interrupted conversion
                and start over. Without this, re-running the same
                conversion resumes automatically where it stopped.
    -q, --quiet
                Suppress the progress bar and summaries. Errors are
                still printed.
    -h, --help  Show this help.
    -V, --version
                Show the PlyForge version.

    Every switch accepts --name value and --name=value forms. Short and
    long forms do exactly the same thing.

VIEWS (plyforge views ...):
    Auto-aligns the model to its principal axes (PCA: up follows the
    file's +Z, front is the long facade) and writes the six principal
    orthogonal views — front, back, left, right, top, bottom — as
    individual files: <name>_front.png, <name>_front.dxf, and so on.
    PNGs are shaded orthographic renders; DXFs are true-scale vector
    linework (visible edges for meshes, projected points for point
    clouds) on GEOMETRY / DIMENSIONS / TEXT layers. Each view carries
    a scale bar and overall dimensions unless --no-dimensions is given.
    Units are required here too (-u m labels, -u m:ft scales), and
    dimensions are labelled in the target unit. Note: PCA cannot know
    which long side is a building's real front, so front/back may be
    swapped versus intent. The top view is a roof plan; use --section
    for a floor plan.

    plyforge views <input.ply> [more.ply ...] -u <units> [OPTIONS]
    -o, --output <folder>
                Where to write the view files. Default: beside each
                input. Created if missing.
        --views <front,back,left,right,top,bottom>
                Which views to generate (comma-separated). Default:
                all six.
    -f, --format <png,dxf>
                Output formats: png, dxf, or png,dxf (default both).
        --section <height>
                Add a section-cut plan at this height above the
                model's bottom, in target units (e.g. --section 4
                with -u m:ft cuts 4 feet up). Writes
                <name>_section.png/.dxf.
        --size <pixels>
                PNG long-edge size. Default 2048 (range 64..=16384).
        --no-dimensions
                Omit the scale bar and overall dimensions.
    -r, --reduce <percent%|count>
                Reduce detail before rendering (same forms as
                conversion). Useful for very large models: views hold
                geometry in memory to project it six times, and
                --reduce bounds that memory by the target.
    -q, --quiet Suppress progress and summaries. Errors still print.

EXAMPLES:
    plyforge scan.ply -u m
        Convert scan.ply (meters) to scan.dxf, labelled meters,
        coordinates unchanged.

    plyforge scan.ply -u m:ft -o site.dxf
        Convert meters to feet (coordinates scaled), write site.dxf.

    plyforge mesh.ply -u ft -r 25%
        Keep 25% of the mesh faces for a lighter DXF.

    plyforge cloud.ply -u m -r 500000
        Thin a point cloud to about 500,000 points.

    plyforge *.ply -u m -o converted/
        Batch-convert every PLY into the converted/ folder. One bad
        file does not stop the batch; the summary lists failures with
        reasons.

    plyforge views house.ply -u m
        Six views, PNG + DXF, dimensions in meters, beside house.ply.

    plyforge views house.ply -u m:ft --section 4 -o views/
        Views scaled to feet, plus a floor-plan section cut 4 ft up,
        written into views/.

    plyforge views scan.ply -u ft --views top,front -f dxf
        Just the top and front DXF linework.

RESUME:
    Conversions write to <output>.partial with a checkpoint file beside
    it. If a conversion is interrupted (crash, cancel, power loss,
    disk full), running the same command again resumes automatically
    from the last checkpoint. The finished .dxf only appears when the
    conversion completes, so a partial file is never mistaken for a
    finished drawing. If the input or options changed since the
    interruption, PlyForge refuses to resume and explains why; add
    --restart to convert from scratch.

WHAT IS PRESERVED:
    Geometry and true color (vertex colors, and face colors when the
    PLY has them) are preserved exactly. DXF mesh/point entities cannot
    store vertex normals, UV texture coordinates, or transparency, so
    those are reported in the summary and dropped. Large meshes are
    split into multiple polyface entities of at most 30,000 vertices
    (some DXF readers treat polyface indices as 16-bit); AutoCAD shows
    them as one continuous mesh. Point clouds become individual POINT
    entities — millions of points make AutoCAD slow, so consider
    --reduce for very large clouds.

ERRORS AND EXIT CODES:
    Every failure explains what PlyForge was doing, why it failed, and
    what to do about it. Exit codes: 0 success, 2 usage, 3 units not
    declared, 4 invalid option, 5 input unreadable, 6 invalid PLY,
    7 truncated PLY, 8 unsupported PLY feature, 9 mode mismatch,
    10 output unwritable, 11 disk full, 12 checkpoint mismatch,
    13 reduce target too large, 14 cancelled, 15 internal error.
    In a batch, the exit code is that of the first failure.
";
