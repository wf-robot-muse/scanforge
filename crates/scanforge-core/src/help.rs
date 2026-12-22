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
        body: "Convert a PLY file (mesh or point cloud, detected automatically) \
               to an AutoCAD-compatible DXF, converting everything DXF can \
               carry: geometry, vertex and face true color, alpha/\
               transparency, classification/material layers, scalar fields \
               and IDs as XDATA, UVs, the edge element as LINEs, texture \
               via a MATERIAL object with the image copied alongside, and \
               header metadata in the report. Vertex normals are the main \
               exception (DXF derives shading normals); anything not \
               convertible is named in the report with the reason.\n\n\
               Every conversion creates a job folder — <name>_scanforge/ \
               containing the DXF, any texture image, and \
               scanforge-report.txt — even for a single file. Large files \
               stream with bounded memory, and interrupted conversions \
               resume automatically (see Resume / restart).\n\n\
                   scanforge scan.ply -u m\n\
                   scanforge scan.ply -u m:ft -o converted/",
    },
    HelpTopic {
        id: "views",
        group: "Tasks",
        title: "Views",
        body: "Generate the six principal orthogonal views — front, back, left, \
               right, top, bottom — as individual files: <name>_front.png, \
               <name>_front.dxf, and so on. The model is auto-aligned to its \
               principal axes (PCA: up follows the file's +Z, front is the long \
               facade). PNGs are shaded orthographic renders; DXFs are \
               true-scale vector linework (visible edges for meshes, projected \
               points for point clouds) on GEOMETRY / DIMENSIONS / TEXT layers. \
               Each view carries a scale bar and overall dimensions unless \
               dimensions are turned off.\n\n\
               Honest limits: PCA cannot know which long side is a building's \
               real front, so front/back may be swapped versus intent. The top \
               view is a roof plan; use the section cut for a floor plan. Mesh \
               DXF linework is a visible-edge approximation, not full \
               hidden-line removal; the PNG is the exact-visibility reference.\n\n\
                   scanforge views house.ply -u m\n\
                   scanforge views house.ply -u m:ft --section 4 -o views/",
    },
    HelpTopic {
        id: "file",
        group: "Options",
        title: "File / type",
        body: "Mesh or point cloud is detected automatically from the file: a \
               face element means mesh, vertices only means point cloud. The \
               file list shows what was detected (counts, format, colors). \
               Forcing the wrong mode is an error, never a silent conversion — \
               a mesh converted as points would lose all its faces.\n\n\
               Input PLY may be ASCII or binary (little- or big-endian). \
               Wildcards (*, ?) are expanded by ScanForge itself, so they work \
               the same on Windows, macOS, and Linux. In a batch, one bad file \
               does not stop the rest; the summary lists failures with reasons.\n\n\
                   -m, --mode <auto|mesh|point>    (default: auto)",
    },
    HelpTopic {
        id: "units",
        group: "Options",
        title: "Units in file / output units",
        body: "Required — ScanForge never guesses. The PLY format carries no \
               unit information, so a coordinate of 1.0 could be a meter, a \
               foot, or a millimeter, and guessing wrong would silently \
               produce a drawing at the wrong size. Conversion refuses to run \
               until the units are declared.\n\n\
               Declared in the file: some PLY files declare their units in a \
               header comment (for example \"units: meters\"). When a file \
               does, ScanForge uses that unit as-is — output unchanged — and \
               says so: \"Units: meters (declared in file) — output \
               unchanged.\" That applies per file in a batch. An explicit \
               units choice always overrides the file's declaration, and \
               conflicting declarations in a header are trusted neither way: \
               ScanForge asks instead. Units are never guessed from the size \
               of the coordinates.\n\n\
               Same unit (label only): coordinates are copied unchanged and \
               the DXF is labelled with that unit (AutoCAD INSUNITS). Insert \
               it into a drawing in another unit and AutoCAD rescales on \
               insert, because the label tells it to.\n\n\
               Different output unit: coordinates are scaled during conversion \
               and the DXF (and view dimensions) are labelled with the output \
               unit. Scaling only happens when you explicitly name a different \
               target, so there is no silent double-scaling risk.\n\n\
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
        id: "output",
        group: "Options",
        title: "Output folder",
        body: "The output root: every job creates its own folder under it — \
               <name>_scanforge/ for conversions (DXF + texture image + \
               scanforge-report.txt) and <name>_views/ for views (view \
               files + report). Default root: beside each input file. A \
               root given here is created if missing. -o names the root \
               folder, never a single file. In the web version the job \
               folder downloads as one ZIP (<name>_scanforge.zip / \
               <name>_views.zip).\n\n\
                   -o, --output <folder>    output root for job folders",
    },
    HelpTopic {
        id: "resume",
        group: "Options",
        title: "Resume / restart",
        body: "Conversions write to <output>.partial with a checkpoint file \
               beside it. If a conversion is interrupted (crash, cancel, power \
               loss, disk full), running the same conversion again resumes \
               automatically from the last checkpoint. If the input or options \
               changed since the interruption, ScanForge refuses to resume and \
               explains exactly what changed — resuming would splice two \
               different conversions into one DXF. Restart discards the \
               checkpoint and converts from scratch. Views have no checkpoint; \
               re-running regenerates the set. The web version converts in one \
               pass (a browser tab has nowhere durable to keep a checkpoint).\n\n\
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
                   -f, --format dxf                  (convert; dxf is the \
               only conversion format)",
    },
    HelpTopic {
        id: "views-section",
        group: "Options",
        title: "Views: section cut",
        body: "Add a section-cut plan at a chosen height above the model's \
               bottom, in output units — the floor plan the top view cannot \
               give (the top view is a roof plan). Meshes are cut exactly \
               (triangle/plane intersection segments); point clouds gather \
               points in a thin slab around the cut. Writes \
               <name>_section.png/.dxf. Leave empty for no section.\n\n\
                   --section <height>   e.g. --section 4 with -u m:ft cuts \
               4 feet up",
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
        body: "Every failure explains what ScanForge was doing, why it failed, \
               and what to do about it — including the record index and byte \
               offset for corrupt files, and the correct form plus an example \
               for command-line mistakes. Command-line exit codes are stable \
               per category so scripts can react to the kind of failure: \
               0 success, 2 usage, 3 units not declared, 4 invalid option, \
               5 input unreadable, 6 invalid PLY, 7 truncated PLY, \
               8 unsupported PLY feature, 9 mode mismatch, 10 output \
               unwritable, 11 disk full, 12 checkpoint mismatch, \
               13 reduce target too large, 14 cancelled, 15 internal error. \
               In a batch, the exit code is that of the first failure.",
    },
    HelpTopic {
        id: "cli",
        group: "Command line",
        title: "All switches",
        body: "The same ScanForge file is the GUI and the CLI: open it with no \
               arguments for the window, run it with arguments for the command \
               line. Every switch has short and long forms that do exactly the \
               same thing, and accepts --name value or --name=value.\n\n\
                   scanforge [OPTIONS] <input.ply> [more.ply ...]   convert\n\
                   scanforge views [OPTIONS] <input.ply> [...]      views\n\n\
                   -u, --units <unit|source:target>   declared units (required unless the file declares them)\n\
                   -o, --output <folder>              output root for job folders\n\
                   -f, --format <format>              dxf (convert) / png,dxf (views)\n\
                   -m, --mode <auto|mesh|point>       geometry kind (convert)\n\
                   -r, --reduce <percent%|count>      reduce detail\n\
                       --views <list>                 which views (views)\n\
                       --section <height>             section cut (views)\n\
                       --size <pixels>                PNG size (views)\n\
                       --no-dimensions                no scale/dimensions (views)\n\
                       --restart                      discard checkpoint (convert)\n\
                   -q, --quiet                        suppress progress/summaries\n\
                   -h, -?, --help                     show this help\n\
                   -V, --version                      show version",
    },
    HelpTopic {
        id: "examples",
        group: "Command line",
        title: "Examples",
        body: "    scanforge scan.ply -u m\n\
                   Convert scan.ply (meters) into scan_scanforge/ (scan.dxf + \
               report), labelled meters, coordinates unchanged.\n\n\
                   scanforge scan.ply -u m:ft -o converted/\n\
                   Convert meters to feet (coordinates scaled), job folder under converted/.\n\n\
                   scanforge mesh.ply -u ft -r 25%\n\
                   Keep 25% of the mesh faces for a lighter DXF.\n\n\
                   scanforge cloud.ply -u m -r 500000\n\
                   Thin a point cloud to about 500,000 points.\n\n\
                   scanforge *.ply -u m -o converted/\n\
                   Batch-convert every PLY into job folders under converted/. One bad file does \
               not stop the batch.\n\n\
                   scanforge views house.ply -u m\n\
                   Six views, PNG + DXF, dimensions in meters.\n\n\
                   scanforge views house.ply -u m:ft --section 4 -o views/\n\
                   Views scaled to feet, plus a floor-plan section 4 ft up.\n\n\
                   scanforge views scan.ply -u ft --views top,front -f dxf\n\
                   Just the top and front DXF linework.",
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
        "ScanForge — convert PLY files (mesh or point cloud) to AutoCAD DXF,\n\
         and generate six principal orthogonal views (PNG + DXF).\n\n\
         USAGE:\n    \
             scanforge [OPTIONS] <input.ply> [more.ply ...]     convert to DXF\n    \
             scanforge views [OPTIONS] <input.ply> [...]        orthogonal views\n\n    \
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
            "--units",
            "--output",
            "--format",
            "--mode",
            "--reduce",
            "--views",
            "--section",
            "--size",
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
            "views",
            "file",
            "units",
            "reduce",
            "output",
            "resume",
            "views-which",
            "views-format",
            "views-section",
            "views-size",
            "views-dimensions",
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
