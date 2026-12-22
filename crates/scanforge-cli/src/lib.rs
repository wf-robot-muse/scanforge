//! ScanForge command-line interface, as a library.
//!
//! Since v0.3.0 there is one ScanForge file per platform and it is both
//! the GUI and the CLI: opened with no arguments it shows the window,
//! run with arguments it executes this CLI. That is why the CLI lives
//! in a library — the desktop binary (`src-tauri`) calls [`run_cli`]
//! when arguments are present, and the standalone `scanforge` binary
//! (kept for tests and CI smoke checks, no longer published) calls it
//! always. [`launch_mode`] is the one dispatch decision both share.
//!
//! Thin shell over `scanforge-core`: parse subcommands (`convert`
//! optional/legacy-bare, `views`, `inspect`) and switches (short and
//! long forms are exact aliases; `-?`, `-h`, and `--help` all show
//! help; `--to` is long-only), expand
//! wildcards on platforms whose shell does not (Windows), convert each
//! input with a progress bar, print summaries, and map failures to the
//! documented per-category exit codes. Batch conversion continues past
//! individual failures and ends with a summary naming each failure and
//! its reason.
//!
//! Error contract (Wade, 2026-12-21): every command-line mistake —
//! missing required switch, unknown switch, invalid value, missing
//! value, no input — prints one well-formatted block: what was wrong,
//! the correct usage, a working example, and a pointer to `-?` help.
//! Unknown switches suggest the closest real switch ("Did you mean
//! --units?"). Panics are caught and reported as formatted internal
//! errors; no stack traces reach the user.
//!
//! All conversion logic, validation, and error wording live in the core
//! so the CLI, GUI, and web version behave identically.

use std::io::{IsTerminal, Write};
use std::path::{Path, PathBuf};
use std::time::Instant;

use scanforge_core::{
    convert_hub_file, help_text, inspect_any_file, parse_formats, parse_view_formats, thousands,
    views_job_file, Appearance, ConvertOptions, Destination, ErrorKind, HubOptions, HubSummary,
    Mode, OutFormat, PlyError, PointSize, Progress, ProgressSink, Reduce, SampleSpacing, Unit,
    Units, ViewKind, ViewsOptions, VERSION,
};

/// Which face of the single dual-mode ScanForge file to run.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LaunchMode {
    /// No arguments: open the GUI window (double-click / Finder /
    /// file-manager launch).
    Gui,
    /// Arguments present: execute the command line, no window.
    Cli,
}

/// The dual-mode dispatch decision, shared by the desktop binary and
/// unit-tested here without launching a GUI: no arguments means the
/// user opened the app; any argument means they ran a command. (A
/// file dropped on the app icon arrives as an argument on some
/// platforms and is treated as a CLI input, which converts it if
/// units are also given and otherwise explains the units rule —
/// the GUI's own drag-and-drop is the intended path for files.)
pub fn launch_mode(argv: &[String]) -> LaunchMode {
    if argv.is_empty() {
        LaunchMode::Gui
    } else {
        LaunchMode::Cli
    }
}

/// Which command an error belongs to, for usage/example lines.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Command {
    Convert,
    Views,
    Inspect,
}

impl Command {
    fn usage(self) -> &'static str {
        match self {
            Command::Convert => {
                "scanforge [convert] [OPTIONS] <input> [more ...] -u <units> \
                 [--to autocad|recap|3dsmax | -f dxf,obj,glb,e57,las]"
            }
            Command::Views => "scanforge views [OPTIONS] <input> [...]  (PLY/OBJ/E57/LAS/LAZ/GLB; -u unless the file declares units)",
            Command::Inspect => "scanforge inspect <file> [more ...] [-q]",
        }
    }

    fn example(self) -> &'static str {
        match self {
            Command::Convert => "scanforge convert house.ply --to autocad -u m",
            Command::Views => "scanforge views house.ply -u m:ft --section 4",
            Command::Inspect => "scanforge inspect house.ply",
        }
    }

    fn switches(self) -> &'static [&'static str] {
        match self {
            Command::Convert => &[
                "--to",
                "--destination",
                "--output",
                "--format",
                "--mode",
                "--reduce",
                "--sample-spacing",
                "--units",
                "--restart",
                "--quiet",
                "--help",
                "--version",
            ],
            Command::Views => &[
                "--output",
                "--format",
                "--views",
                "--section",
                "--section-thickness",
                "--size",
                "--appearance",
                "--point-size",
                "--no-dimensions",
                "--reduce",
                "--units",
                "--quiet",
                "--help",
                "--version",
            ],
            Command::Inspect => &["--quiet", "--help", "--version"],
        }
    }

    fn short_forms(self) -> &'static str {
        match self {
            Command::Convert => "-u -o -f -m -r -q -h -? -V",
            Command::Views => "-u -o -f -r -a -p -q -h -? -V",
            Command::Inspect => "-q -h -? -V",
        }
    }
}

/// Format one command-line error block: what was wrong, the correct
/// usage, a working example, and where full help lives. The CLI
/// prints this after an `Error: ` prefix on stderr.
fn format_cli_error(command: Command, headline: &str) -> String {
    format!(
        "{headline}\n\nUsage: {}\nExample: {}\n\nRun 'scanforge -?' for full help with examples.",
        command.usage(),
        command.example()
    )
}

/// A usage error in the standard format.
fn usage_error(command: Command, headline: impl Into<String>) -> PlyError {
    PlyError::usage(format_cli_error(command, &headline.into()))
}

/// Re-wrap a core option-parsing error (invalid unit/mode/reduce/view
/// value, ...) in the standard format, keeping its category/exit code
/// and its descriptive first line.
fn option_error(command: Command, error: PlyError) -> PlyError {
    let kind = error.kind;
    PlyError::new(kind, format_cli_error(command, &error.message))
}

/// Levenshtein distance, for did-you-mean switch suggestions.
fn edit_distance(a: &str, b: &str) -> usize {
    let a: Vec<char> = a.chars().collect();
    let b: Vec<char> = b.chars().collect();
    let mut prev: Vec<usize> = (0..=b.len()).collect();
    let mut cur = vec![0usize; b.len() + 1];
    for i in 1..=a.len() {
        cur[0] = i;
        for j in 1..=b.len() {
            let cost = if a[i - 1] == b[j - 1] { 0 } else { 1 };
            cur[j] = (prev[j] + 1).min(cur[j - 1] + 1).min(prev[j - 1] + cost);
        }
        std::mem::swap(&mut prev, &mut cur);
    }
    prev[b.len()]
}

/// Closest real switch to an unknown one, when close enough to be a
/// plausible typo (prefix of it, or small edit distance).
fn did_you_mean(command: Command, unknown: &str) -> Option<&'static str> {
    let mut best: Option<(&'static str, usize)> = None;
    for candidate in command.switches() {
        let distance = edit_distance(unknown, candidate);
        let prefix = candidate.starts_with(unknown) || unknown.starts_with(candidate);
        if (prefix || distance <= 3) && best.map(|(_, d)| distance < d).unwrap_or(true) {
            best = Some((candidate, distance));
        }
    }
    best.map(|(candidate, _)| candidate)
}

/// Unknown-switch error with a did-you-mean suggestion when one fits.
fn unknown_switch_error(command: Command, unknown: &str) -> PlyError {
    let suggestion = match did_you_mean(command, unknown) {
        Some(candidate) => format!(" Did you mean {candidate}?"),
        None => String::new(),
    };
    let list = command.switches().join(", ");
    usage_error(
        command,
        format!(
            "Unknown switch \"{unknown}\".{suggestion} ScanForge switches: {list} \
             (short forms: {}). Subcommands: convert, views, inspect.",
            command.short_forms()
        ),
    )
}

/// Print a per-file failure. Input-unreadable failures (nonexistent
/// file, permission) get the standard usage/example/help block too;
/// conversion failures already carry their full explanation.
fn print_file_error(command: Command, error: &PlyError) {
    if error.kind == ErrorKind::InputUnreadable {
        eprintln!("Error: {}", format_cli_error(command, &error.message));
    } else {
        eprintln!("Error: {}", error.message);
    }
}

/// Parsed conversion command line. `destination` (`--to`) and
/// `formats` (`-f`) are mutually exclusive; neither means the
/// default AutoCAD package (DXF + E57 + texture sidecar).
struct Args {
    inputs: Vec<String>,
    output: Option<String>,
    destination: Option<Destination>,
    formats: Option<Vec<OutFormat>>,
    mode: Mode,
    reduce: Option<Reduce>,
    sample_spacing: SampleSpacing,
    units: Option<Units>,
    restart: bool,
    quiet: bool,
}

/// Parsed `scanforge inspect ...` command line.
struct InspectArgs {
    inputs: Vec<String>,
    quiet: bool,
}

/// Parsed `scanforge views ...` command line.
struct ViewsArgs {
    inputs: Vec<String>,
    output: Option<String>,
    views: Vec<ViewKind>,
    png: bool,
    dxf: bool,
    section: Option<f64>,
    section_thickness: Option<f64>,
    size: u32,
    dimensions: bool,
    appearance: Appearance,
    point_size: PointSize,
    reduce: Option<Reduce>,
    units: Option<Units>,
    quiet: bool,
}

/// What `main` should do after parsing.
enum Parsed {
    Run(Box<Args>),
    Views(Box<ViewsArgs>),
    Inspect(Box<InspectArgs>),
    /// Print text to stdout and exit 0 (help / version).
    Print(String),
}

/// Run the command line with `argv` (arguments after the program
/// name); returns the process exit code. Called by the dual-mode
/// desktop binary when arguments are present and by the standalone
/// test binary always.
///
/// Panics anywhere below are caught and reported as a formatted
/// internal error (exit 15): the user never sees a stack trace.
pub fn run_cli(argv: &[String]) -> i32 {
    // Suppress the default panic printout while we catch; restore the
    // previous hook afterwards so GUI-mode panics behave normally.
    let previous_hook = std::panic::take_hook();
    std::panic::set_hook(Box::new(|_| {}));
    let result = std::panic::catch_unwind(|| run_cli_inner(argv));
    std::panic::set_hook(previous_hook);
    match result {
        Ok(code) => code,
        Err(_) => {
            let error = PlyError::internal(
                "Something unexpected failed inside ScanForge. No output was                  finalized. Please re-run with the same command; if it fails                  again, report the input file and command line as a bug.",
            );
            eprintln!("Error: {}", error.message);
            error.kind.exit_code()
        }
    }
}

fn run_cli_inner(argv: &[String]) -> i32 {
    match parse_args(argv) {
        Ok(Parsed::Print(text)) => {
            print!("{text}");
            if !text.ends_with('\n') {
                println!();
            }
            let _ = std::io::stdout().flush();
            0
        }
        Ok(Parsed::Run(args)) => run(&args),
        Ok(Parsed::Views(args)) => run_views(&args),
        Ok(Parsed::Inspect(args)) => run_inspect(&args),
        Err(error) => {
            eprintln!("Error: {}", error.message);
            error.kind.exit_code()
        }
    }
}

/// Parse switches. Every switch accepts `-o value`, `--output value`,
/// and `--output=value`. Unknown switches and missing values are usage
/// errors that name the switch and point at `--help`.
fn parse_args(argv: &[String]) -> Result<Parsed, PlyError> {
    // Subcommands as the first argument: `convert` (optional — the
    // legacy bare form converts too), `views`, and `inspect`. (A file
    // literally named `convert`/`views`/`inspect` can be given as
    // `./convert` etc.)
    match argv.first().map(|a| a.as_str()) {
        Some("views") => return parse_views_args(&argv[1..]),
        Some("inspect") => return parse_inspect_args(&argv[1..]),
        _ => {}
    }
    let argv = if argv.first().map(|a| a.as_str()) == Some("convert") {
        &argv[1..]
    } else {
        argv
    };
    let mut args = Args {
        inputs: Vec::new(),
        output: None,
        destination: None,
        formats: None,
        mode: Mode::Auto,
        reduce: None,
        sample_spacing: SampleSpacing::Default,
        units: None,
        restart: false,
        quiet: false,
    };
    let mut only_inputs = false;
    let mut i = 0;
    while i < argv.len() {
        let arg = &argv[i];
        i += 1;
        if only_inputs || !arg.starts_with('-') || arg == "-" {
            args.inputs.push(arg.clone());
            continue;
        }
        if arg == "--" {
            only_inputs = true;
            continue;
        }
        // Split --name=value.
        let (name, inline_value) = match arg.split_once('=') {
            Some((name, value)) if name.starts_with("--") => {
                (name.to_string(), Some(value.to_string()))
            }
            _ => (arg.clone(), None),
        };
        // Fetch a switch value from =value or the next argument.
        let mut take_value = |switch: &str| -> Result<String, PlyError> {
            if let Some(value) = &inline_value {
                return Ok(value.clone());
            }
            if i >= argv.len() {
                return Err(usage_error(
                    Command::Convert,
                    format!(
                        "Switch {switch} needs a value (for example: {switch} {}).",
                        example_value(switch)
                    ),
                ));
            }
            let value = argv[i].clone();
            i += 1;
            Ok(value)
        };

        match name.as_str() {
            "-h" | "-?" | "--help" => return Ok(Parsed::Print(help_text())),
            "-V" | "--version" => {
                return Ok(Parsed::Print(format!("scanforge {VERSION}\n")));
            }
            "-o" | "--output" => args.output = Some(take_value("--output")?),
            // Destination-first: --to names the application whose
            // package to write; --destination is an exact alias.
            "--to" | "--destination" => {
                let value = take_value("--to")?;
                args.destination = Some(
                    Destination::parse(&value).map_err(|e| option_error(Command::Convert, e))?,
                );
            }
            "-f" | "--format" => {
                let value = take_value("--format")?;
                args.formats =
                    Some(parse_formats(&value).map_err(|e| option_error(Command::Convert, e))?);
            }
            "-m" | "--mode" => {
                let value = take_value("--mode")?;
                args.mode = Mode::parse(&value).map_err(|e| option_error(Command::Convert, e))?;
            }
            "-r" | "--reduce" => {
                let value = take_value("--reduce")?;
                args.reduce =
                    Some(Reduce::parse(&value).map_err(|e| option_error(Command::Convert, e))?);
            }
            "--sample-spacing" => {
                let value = take_value("--sample-spacing")?;
                args.sample_spacing =
                    SampleSpacing::parse(&value).map_err(|e| option_error(Command::Convert, e))?;
            }
            "-u" | "--units" => {
                let value = take_value("--units")?;
                args.units =
                    Some(Units::parse(&value).map_err(|e| option_error(Command::Convert, e))?);
            }
            "--restart" => args.restart = true,
            "-q" | "--quiet" => args.quiet = true,
            other => {
                // Combined short switches like -qV: only flag switches
                // combine; value switches must stand alone so their
                // value is unambiguous.
                if other.starts_with('-')
                    && !other.starts_with("--")
                    && other.len() > 2
                    && other[1..]
                        .chars()
                        .all(|c| c == 'q' || c == 'h' || c == '?' || c == 'V')
                {
                    for c in other[1..].chars() {
                        match c {
                            'q' => args.quiet = true,
                            'h' | '?' => return Ok(Parsed::Print(help_text())),
                            'V' => {
                                return Ok(Parsed::Print(format!("scanforge {VERSION}\n")));
                            }
                            _ => unreachable!(),
                        }
                    }
                } else {
                    return Err(unknown_switch_error(Command::Convert, other));
                }
            }
        }
    }
    if args.destination.is_some() && args.formats.is_some() {
        return Err(usage_error(
            Command::Convert,
            "Choose one: --to names a destination package (autocad = DXF + E57, \
             recap = E57 + LAS, 3dsmax = GLB + OBJ), while -f/--format names \
             explicit output formats (dxf,obj,glb,e57,las). Giving both is \
             ambiguous, so ScanForge refuses rather than silently ignoring \
             one. Drop --to to use your format list, or drop -f to use the \
             destination package.",
        ));
    }
    Ok(Parsed::Run(Box::new(args)))
}

fn example_value(switch: &str) -> &'static str {
    match switch {
        "--output" => "converted/",
        "--to" => "autocad",
        "--format" => "dxf,e57",
        "--mode" => "auto",
        "--reduce" => "25%",
        "--sample-spacing" => "5mm",
        "--units" => "m",
        _ => "value",
    }
}

/// Resolve the units for one input file.
///
/// An explicit `-u` always wins. Without one, units the file itself
/// declares in its header comment (`units: meters`) are used as-is —
/// label-only, output unchanged — and the returned `Unit` names that
/// declaration so the caller can notify the user. With neither, the
/// standard formatted missing-units error. Resolved per file, so a
/// batch can mix declared, overridden, and undeclared inputs.
fn resolve_units(
    command: Command,
    explicit: Option<Units>,
    input: &Path,
) -> Result<(Units, Option<Unit>), PlyError> {
    if let Some(units) = explicit {
        return Ok((units, None));
    }
    // Any hub input format: PLY/OBJ header comments, E57/LAS/GLB
    // declarations (conventionally meters) all surface here. LAZ and
    // unreadable/invalid inputs error with their own category.
    let info = inspect_any_file(input)?;
    match info.declared_units {
        Some(unit) => Ok((Units::label_only(unit), Some(unit))),
        None => Err(option_error(
            command,
            scanforge_core::units::missing_units_error(),
        )),
    }
}

/// Notice printed when a file's declared units were used, exactly:
/// `Units: meters (declared in file) — output unchanged.`
fn declared_units_notice(unit: Unit) -> String {
    format!(
        "Units: {} (declared in file) — output unchanged.",
        unit.name()
    )
}

/// Run the conversion(s); returns the process exit code.
fn run(args: &Args) -> i32 {
    if args.inputs.is_empty() {
        let error = usage_error(
            Command::Convert,
            "No input files given. Name at least one input file to convert \
             (.ply, .obj, .e57, .las, .laz, or .glb).",
        );
        eprintln!("Error: {}", error.message);
        return error.kind.exit_code();
    }

    let inputs = match expand_inputs(&args.inputs) {
        Ok(inputs) => inputs,
        Err(error) => {
            print_file_error(Command::Convert, &error);
            return error.kind.exit_code();
        }
    };

    // Units gate, per file: explicit -u, else the file's declared
    // units, else the missing-units error for that file. Resolved
    // before output destinations so a refused conversion creates no
    // output folder.
    let units_per_file: Vec<Result<(Units, Option<Unit>), PlyError>> = inputs
        .iter()
        .map(|input| resolve_units(Command::Convert, args.units, input))
        .collect();

    // -o is the output ROOT: each conversion creates its
    // <name>_scanforge/ job folder under it (default: beside input).
    let output_root = match resolve_output_root(args.output.as_deref()) {
        Ok(root) => root,
        Err(error) => {
            eprintln!("Error: {}", error.message);
            return error.kind.exit_code();
        }
    };

    // Destination-first default: neither --to nor -f means the
    // AutoCAD package (DXF + E57 + texture sidecar).
    let destination = match (args.destination, &args.formats) {
        (Some(destination), _) => Some(destination),
        (None, None) => Some(Destination::AutoCad),
        (None, Some(_)) => None,
    };
    let formats = args.formats.clone().unwrap_or_default();

    let total = inputs.len();
    let mut failures: Vec<(PathBuf, PlyError)> = Vec::new();
    let mut converted = 0usize;

    for (index, (input, units_result)) in inputs.iter().zip(units_per_file.iter()).enumerate() {
        let (units, declared) = match units_result {
            Ok(pair) => *pair,
            Err(error) => {
                print_file_error(Command::Convert, error);
                failures.push((input.clone(), error.clone()));
                continue;
            }
        };
        let options = HubOptions {
            destination,
            formats: formats.clone(),
            convert: ConvertOptions {
                mode: args.mode,
                units,
                reduce: args.reduce,
                restart: args.restart,
            },
            sample_spacing: args.sample_spacing,
        };
        let mut bar = ProgressBar::new(args.quiet, index + 1, total, input);
        let started = Instant::now();
        match convert_hub_file(input, output_root.as_deref(), &options, &mut bar) {
            Ok(job) => {
                bar.finish();
                converted += 1;
                if !args.quiet {
                    if let Some(unit) = declared {
                        println!("{}", declared_units_notice(unit));
                    }
                    println!(
                        "{}",
                        summary_line(input, &options, &job, started.elapsed().as_secs_f64())
                    );
                    let files: Vec<String> = job
                        .files
                        .iter()
                        .map(|f| {
                            f.file_name()
                                .map(|n| n.to_string_lossy().into_owned())
                                .unwrap_or_else(|| f.display().to_string())
                        })
                        .collect();
                    println!("  Files: {}", files.join(", "));
                    for note in &job.summary.notes {
                        println!("  Note: {note}");
                    }
                    for item in &job.summary.not_convertible {
                        println!("  Not convertible: {item}");
                    }
                }
            }
            Err(error) => {
                bar.finish();
                print_file_error(Command::Convert, &error);
                failures.push((input.clone(), error));
                // Batch rule: one bad file does not kill the batch.
            }
        }
    }

    if total > 1 && !args.quiet {
        println!(
            "Batch complete: {} converted, {} failed, {} total.",
            converted,
            failures.len(),
            total
        );
        for (input, error) in &failures {
            println!("  Failed: {} ({})", input.display(), error.kind.label());
        }
    }

    match failures.first() {
        None => 0,
        Some((_, error)) => error.kind.exit_code(),
    }
}

/// Expand wildcard inputs ourselves: Unix shells already did, Windows
/// shells do not. A pattern matching nothing is an error naming it.
fn expand_inputs(patterns: &[String]) -> Result<Vec<PathBuf>, PlyError> {
    let mut inputs: Vec<PathBuf> = Vec::new();
    for pattern in patterns {
        if pattern.contains('*') || pattern.contains('?') {
            match expand_wildcard(pattern) {
                Ok(mut matches) if !matches.is_empty() => {
                    matches.sort();
                    inputs.extend(matches);
                }
                Ok(_) => {
                    return Err(PlyError::new(
                        ErrorKind::InputUnreadable,
                        format!(
                            "No files match \"{pattern}\". Check the folder and the \
                             pattern; ScanForge expands * and ? wildcards itself so \
                             they work the same on Windows, macOS, and Linux."
                        ),
                    ));
                }
                Err(error) => return Err(error),
            }
        } else {
            inputs.push(PathBuf::from(pattern));
        }
    }
    Ok(inputs)
}

/// Resolve the `-o` output root. Every conversion creates a
/// `<name>_scanforge/` job folder (package files + sidecars +
/// report) under this root; without `-o` the job folder goes beside
/// the input. Naming an output file is refused with the job-folder
/// explanation.
fn resolve_output_root(output: Option<&str>) -> Result<Option<PathBuf>, PlyError> {
    let Some(output) = output else {
        return Ok(None);
    };
    let output_path = PathBuf::from(output);
    if output_path
        .extension()
        .map(|e| {
            ["dxf", "obj", "glb", "e57", "las", "zip"]
                .iter()
                .any(|ext| e.eq_ignore_ascii_case(ext))
        })
        .unwrap_or(false)
    {
        return Err(usage_error(
            Command::Convert,
            format!(
                "--output \"{output}\" names an output file, but ScanForge \
                 always creates a job folder (<name>_scanforge/ containing the \
                 package files, any sidecars, and scanforge-report.txt). Give \
                 -o the folder under which job folders should be created (for \
                 example -o converted/), or drop -o to create the job folder \
                 beside each input."
            ),
        ));
    }
    if !output_path.exists() {
        std::fs::create_dir_all(&output_path).map_err(|e| {
            scanforge_core::error::output_io_error(
                &format!("output folder \"{}\"", output_path.display()),
                &e,
            )
        })?;
    } else if !output_path.is_dir() {
        return Err(usage_error(
            Command::Convert,
            format!(
                "--output \"{output}\" exists and is not a folder. Give the \
                 output root folder under which <name>_scanforge/ job folders \
                 are created."
            ),
        ));
    }
    Ok(Some(output_path))
}

/// Expand a `*`/`?` wildcard against its folder listing.
fn expand_wildcard(pattern: &str) -> Result<Vec<PathBuf>, PlyError> {
    let path = Path::new(pattern);
    let folder = path.parent().filter(|p| !p.as_os_str().is_empty());
    let file_pattern = path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    let folder_path = folder
        .map(|p| p.to_path_buf())
        .unwrap_or_else(|| PathBuf::from("."));
    let entries = std::fs::read_dir(&folder_path).map_err(|e| {
        scanforge_core::error::input_io_error(&format!("folder \"{}\"", folder_path.display()), &e)
    })?;
    let mut matches = Vec::new();
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        if wildcard_match(&file_pattern, &name) && entry.path().is_file() {
            matches.push(entry.path());
        }
    }
    Ok(matches)
}

/// Classic glob match: `*` any run, `?` any single character,
/// case-insensitive (PLY extensions arrive in every case).
fn wildcard_match(pattern: &str, name: &str) -> bool {
    let pattern: Vec<char> = pattern.to_lowercase().chars().collect();
    let name: Vec<char> = name.to_lowercase().chars().collect();
    // Iterative two-pointer match with backtracking on '*'.
    let (mut p, mut n) = (0usize, 0usize);
    let (mut star, mut star_name) = (usize::MAX, 0usize);
    while n < name.len() {
        if p < pattern.len() && (pattern[p] == '?' || pattern[p] == name[n]) {
            p += 1;
            n += 1;
        } else if p < pattern.len() && pattern[p] == '*' {
            star = p;
            star_name = n;
            p += 1;
        } else if star != usize::MAX {
            p = star + 1;
            star_name += 1;
            n = star_name;
        } else {
            return false;
        }
    }
    while p < pattern.len() && pattern[p] == '*' {
        p += 1;
    }
    p == pattern.len()
}

/// One-line conversion summary (files/notes print on following
/// lines): input -> job folder, destination package or explicit
/// formats, units, and counts.
fn summary_line(input: &Path, options: &HubOptions, job: &HubSummary, elapsed_secs: f64) -> String {
    let counts = &job.summary;
    let package = match job.destination {
        Some(destination) => format!(
            "{} package ({})",
            destination.label(),
            job.formats
                .iter()
                .map(|f| f.label())
                .collect::<Vec<_>>()
                .join(" + ")
        ),
        None => job
            .formats
            .iter()
            .map(|f| f.label())
            .collect::<Vec<_>>()
            .join(", "),
    };
    let mut text = format!(
        "{} -> {} ({}, {}): {} vertices in",
        input.display(),
        job.folder.display(),
        package,
        options.convert.units.describe(),
        thousands(counts.vertices_in)
    );
    if job.metadata.is_mesh {
        text += &format!(
            ", {} faces in, {} vertices out, {} faces out",
            thousands(counts.faces_in),
            thousands(counts.vertices_out),
            thousands(counts.faces_out)
        );
        if counts.sampled_points > 0 {
            text += &format!(
                ", {} sampled points ({} mm spacing)",
                thousands(counts.sampled_points),
                counts.sample_spacing_m.unwrap_or(0.0) * 1000.0
            );
        }
    } else {
        text += &format!(", {} points out", thousands(counts.points_out));
    }
    if counts.entities_out > 0 {
        text += &format!(
            " in {} {}",
            thousands(counts.entities_out),
            if counts.entities_out == 1 {
                "DXF entity"
            } else {
                "DXF entities"
            }
        );
    }
    if job.dxf_summary.as_ref().map(|s| s.resumed).unwrap_or(false) {
        text += ", resumed from checkpoint";
    }
    text += &format!(
        ". Output {} in {:.2}s.",
        human_bytes(counts.output_bytes),
        elapsed_secs
    );
    text
}

/// Human byte size for progress/summaries.
fn human_bytes(bytes: u64) -> String {
    const UNITS: [&str; 5] = ["B", "KB", "MB", "GB", "TB"];
    let mut value = bytes as f64;
    let mut unit = 0;
    while value >= 1024.0 && unit < UNITS.len() - 1 {
        value /= 1024.0;
        unit += 1;
    }
    if unit == 0 {
        format!("{bytes} B")
    } else {
        format!("{value:.1} {}", UNITS[unit])
    }
}

/// Single-line updating progress bar on stderr:
/// `[2/5] scan.ply writing mesh [########------------] 42% 1,234,567/2,940,000 faces 850k/s ETA 2s out 48.2 MB`
/// Suppressed by `-q` and when stderr is not a terminal (scripts/logs get
/// clean output; summaries still print on stdout).
struct ProgressBar {
    enabled: bool,
    file_index: usize,
    file_total: usize,
    file_name: String,
    started: Instant,
    stage_started: Instant,
    last_stage: Option<scanforge_core::Stage>,
    last_draw: Instant,
    drawn: bool,
}

impl ProgressBar {
    fn new(quiet: bool, file_index: usize, file_total: usize, input: &Path) -> Self {
        ProgressBar {
            enabled: !quiet && std::io::stderr().is_terminal(),
            file_index,
            file_total,
            file_name: input
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_else(|| input.display().to_string()),
            started: Instant::now(),
            stage_started: Instant::now(),
            last_stage: None,
            last_draw: Instant::now() - std::time::Duration::from_secs(1),
            drawn: false,
        }
    }

    fn finish(&mut self) {
        if self.enabled && self.drawn {
            eprint!("\r\x1b[K");
            let _ = std::io::stderr().flush();
            self.drawn = false;
        }
    }
}

impl ProgressSink for ProgressBar {
    fn progress(&mut self, progress: &Progress) {
        if !self.enabled {
            return;
        }
        if self.last_stage != Some(progress.stage) {
            self.last_stage = Some(progress.stage);
            self.stage_started = Instant::now();
        }
        // Throttle redraws to ~10/second; chunk callbacks can be far
        // more frequent on fast storage.
        if self.last_draw.elapsed() < std::time::Duration::from_millis(100)
            && progress.done < progress.total
        {
            return;
        }
        self.last_draw = Instant::now();

        let fraction = progress.fraction();
        let width = 24usize;
        let filled = (fraction * width as f64).round() as usize;
        let bar: String = "#".repeat(filled) + &"-".repeat(width - filled);
        let stage_elapsed = self.stage_started.elapsed().as_secs_f64();
        let rate = if stage_elapsed > 0.05 {
            progress.done as f64 / stage_elapsed
        } else {
            0.0
        };
        let eta = if rate > 0.0 && progress.done < progress.total {
            format!(
                " ETA {:.0}s",
                (progress.total - progress.done) as f64 / rate
            )
        } else {
            String::new()
        };
        let resumed = if progress.resumed { " (resumed)" } else { "" };
        eprint!(
            "\r\x1b[K[{}/{}] {} {}{} [{}] {:.0}% {}/{} {:.0}/s{} out {} elapsed {:.1}s",
            self.file_index,
            self.file_total,
            self.file_name,
            progress.stage.label(),
            resumed,
            bar,
            fraction * 100.0,
            thousands(progress.done),
            thousands(progress.total),
            rate,
            eta,
            human_bytes(progress.output_bytes),
            self.started.elapsed().as_secs_f64(),
        );
        let _ = std::io::stderr().flush();
        self.drawn = true;
    }
}

/// Parse `scanforge inspect ...` switches: files plus `-q` (one-line
/// descriptions only), help, and version.
fn parse_inspect_args(argv: &[String]) -> Result<Parsed, PlyError> {
    let mut args = InspectArgs {
        inputs: Vec::new(),
        quiet: false,
    };
    let mut only_inputs = false;
    for arg in argv {
        if only_inputs || !arg.starts_with('-') || arg == "-" {
            args.inputs.push(arg.clone());
            continue;
        }
        match arg.as_str() {
            "--" => only_inputs = true,
            "-h" | "-?" | "--help" => return Ok(Parsed::Print(help_text())),
            "-V" | "--version" => {
                return Ok(Parsed::Print(format!("scanforge {VERSION}\n")));
            }
            "-q" | "--quiet" => args.quiet = true,
            other
                if other.starts_with('-')
                    && !other.starts_with("--")
                    && other.len() > 2
                    && other[1..]
                        .chars()
                        .all(|c| c == 'q' || c == 'h' || c == '?' || c == 'V') =>
            {
                for c in other[1..].chars() {
                    match c {
                        'q' => args.quiet = true,
                        'h' | '?' => return Ok(Parsed::Print(help_text())),
                        'V' => return Ok(Parsed::Print(format!("scanforge {VERSION}\n"))),
                        _ => unreachable!(),
                    }
                }
            }
            other => return Err(unknown_switch_error(Command::Inspect, other)),
        }
    }
    Ok(Parsed::Inspect(Box::new(args)))
}

/// Run `scanforge inspect`: one metadata line per file, plus the
/// full detail inventory indented under it (`-q` prints the one line
/// only). Batch continues past failures; exit code is the first
/// failure's category.
fn run_inspect(args: &InspectArgs) -> i32 {
    if args.inputs.is_empty() {
        let error = usage_error(
            Command::Inspect,
            "No input files given. Name at least one file to inspect \
             (.ply, .obj, .e57, .las, .laz, or .glb).",
        );
        eprintln!("Error: {}", error.message);
        return error.kind.exit_code();
    }
    let inputs = match expand_inputs(&args.inputs) {
        Ok(inputs) => inputs,
        Err(error) => {
            print_file_error(Command::Inspect, &error);
            return error.kind.exit_code();
        }
    };
    let mut failures: Vec<PlyError> = Vec::new();
    for input in &inputs {
        match inspect_any_file(input) {
            Ok(metadata) => {
                println!("{}: {}", input.display(), metadata.describe());
                if !args.quiet {
                    for line in metadata.detail_lines() {
                        println!("  {line}");
                    }
                }
            }
            Err(error) => {
                print_file_error(Command::Inspect, &error);
                failures.push(error);
            }
        }
    }
    match failures.first() {
        None => 0,
        Some(error) => error.kind.exit_code(),
    }
}

/// Parse `scanforge views ...` switches. Same conventions as convert:
/// short/long aliases, `--name value` and `--name=value`.
fn parse_views_args(argv: &[String]) -> Result<Parsed, PlyError> {
    let mut args = ViewsArgs {
        inputs: Vec::new(),
        output: None,
        views: ViewKind::SIX.to_vec(),
        png: true,
        dxf: true,
        section: None,
        section_thickness: None,
        size: 2048,
        dimensions: true,
        appearance: Appearance::Color,
        point_size: PointSize::Auto,
        reduce: None,
        units: None,
        quiet: false,
    };
    let mut only_inputs = false;
    let mut i = 0;
    while i < argv.len() {
        let arg = &argv[i];
        i += 1;
        if only_inputs || !arg.starts_with('-') || arg == "-" {
            args.inputs.push(arg.clone());
            continue;
        }
        if arg == "--" {
            only_inputs = true;
            continue;
        }
        let (name, inline_value) = match arg.split_once('=') {
            Some((name, value)) if name.starts_with("--") => {
                (name.to_string(), Some(value.to_string()))
            }
            _ => (arg.clone(), None),
        };
        let mut take_value = |switch: &str, example: &str| -> Result<String, PlyError> {
            if let Some(value) = &inline_value {
                return Ok(value.clone());
            }
            if i >= argv.len() {
                return Err(usage_error(
                    Command::Views,
                    format!("Switch {switch} needs a value (for example: {switch} {example})."),
                ));
            }
            let value = argv[i].clone();
            i += 1;
            Ok(value)
        };
        match name.as_str() {
            "-h" | "-?" | "--help" => return Ok(Parsed::Print(help_text())),
            "-V" | "--version" => {
                return Ok(Parsed::Print(format!("scanforge {VERSION}\n")));
            }
            "-o" | "--output" => args.output = Some(take_value("--output", "views/")?),
            "-f" | "--format" => {
                let value = take_value("--format", "png,dxf")?;
                let (png, dxf) =
                    parse_view_formats(&value).map_err(|e| option_error(Command::Views, e))?;
                args.png = png;
                args.dxf = dxf;
            }
            "--views" => {
                let value = take_value("--views", "front,top")?;
                args.views =
                    ViewKind::parse_list(&value).map_err(|e| option_error(Command::Views, e))?;
            }
            "--section" => {
                let value = take_value("--section", "4")?;
                args.section = Some(value.trim().parse::<f64>().map_err(|_| {
                    option_error(
                        Command::Views,
                        PlyError::invalid_option(format!(
                            "Cannot read --section value \"{value}\". Give the cut \
                             height above the model's bottom in target units, e.g. \
                             --section 4 (with -u m:ft, 4 feet up)."
                        )),
                    )
                })?);
            }
            "--size" => {
                let value = take_value("--size", "2048")?;
                args.size = value.trim().parse::<u32>().map_err(|_| {
                    option_error(
                        Command::Views,
                        PlyError::invalid_option(format!(
                            "Cannot read --size value \"{value}\". Give the PNG long \
                             edge in pixels, e.g. --size 2048 (valid range 64..=16384)."
                        )),
                    )
                })?;
            }
            "--section-thickness" => {
                let value = take_value("--section-thickness", "0.3")?;
                args.section_thickness = Some(value.trim().parse::<f64>().map_err(|_| {
                    option_error(
                        Command::Views,
                        PlyError::invalid_option(format!(
                            "Cannot read --section-thickness value \"{value}\". \
                                 Give the total slab thickness in target units, e.g. \
                                 --section 1.2 --section-thickness 0.3."
                        )),
                    )
                })?);
            }
            "-a" | "--appearance" => {
                let value = take_value("--appearance", "color")?;
                args.appearance =
                    Appearance::parse(&value).map_err(|e| option_error(Command::Views, e))?;
            }
            "-p" | "--point-size" => {
                let value = take_value("--point-size", "auto")?;
                args.point_size =
                    PointSize::parse(&value).map_err(|e| option_error(Command::Views, e))?;
            }
            "--no-dimensions" => args.dimensions = false,
            "-r" | "--reduce" => {
                let value = take_value("--reduce", "25%")?;
                args.reduce =
                    Some(Reduce::parse(&value).map_err(|e| option_error(Command::Views, e))?);
            }
            "-u" | "--units" => {
                let value = take_value("--units", "m")?;
                args.units =
                    Some(Units::parse(&value).map_err(|e| option_error(Command::Views, e))?);
            }
            "-q" | "--quiet" => args.quiet = true,
            other => {
                return Err(unknown_switch_error(Command::Views, other));
            }
        }
    }
    Ok(Parsed::Views(Box::new(args)))
}

/// Run the views subcommand; returns the process exit code. Batch
/// continues past failures, like conversion.
fn run_views(args: &ViewsArgs) -> i32 {
    if args.inputs.is_empty() {
        let error = usage_error(
            Command::Views,
            "No input files given. Name at least one input file (.ply, .obj, .e57, .las, .laz, or .glb) to generate views from.",
        );
        eprintln!("Error: {}", error.message);
        return error.kind.exit_code();
    }
    let inputs = match expand_inputs(&args.inputs) {
        Ok(inputs) => inputs,
        Err(error) => {
            print_file_error(Command::Views, &error);
            return error.kind.exit_code();
        }
    };

    // Units resolve per file inside the core views engine: explicit
    // -u wins, else units declared in the file (E57/GLB meters by
    // spec), else a formatted missing-units error for that file only.
    // One bad file does not stop the batch.
    let total = inputs.len();
    let mut failures: Vec<(PathBuf, PlyError)> = Vec::new();
    let mut done = 0usize;
    for (index, input) in inputs.iter().enumerate() {
        let mut options = match args.units {
            Some(units) => ViewsOptions::new(units),
            None => ViewsOptions::declared(None),
        };
        options.views = args.views.clone();
        options.png = args.png;
        options.dxf = args.dxf;
        options.section = args.section;
        options.section_thickness = args.section_thickness;
        options.size = args.size;
        options.dimensions = args.dimensions;
        options.appearance = args.appearance;
        options.point_size = args.point_size;
        options.reduce = args.reduce;
        options.previews = false;
        let output_root = args.output.as_ref().map(PathBuf::from);
        let mut bar = ProgressBar::new(args.quiet, index + 1, total, input);
        match views_job_file(input, output_root.as_deref(), &options, &mut bar) {
            Ok((output_dir, summary)) => {
                bar.finish();
                done += 1;
                if !args.quiet {
                    let kind = match summary.mode_used {
                        Mode::Mesh => format!("mesh, {} faces", thousands(summary.faces_in)),
                        _ => format!("point cloud, {} points", thousands(summary.vertices_in)),
                    };
                    println!(
                        "{} — {}, {} vertices. Units: {}.",
                        input.display(),
                        kind,
                        thousands(summary.vertices_in),
                        summary.units_used.describe()
                    );
                    println!(
                        "Overall dimensions: {} (auto-aligned to principal axes).",
                        summary.dimensions_line(summary.units_used)
                    );
                    println!(
                        "Wrote {} files in {} ({} total, {:.2}s):",
                        summary.files.len(),
                        output_dir.display(),
                        human_bytes(summary.output_bytes),
                        summary.elapsed_secs
                    );
                    for file in &summary.files {
                        println!(
                            "  {}",
                            file.file_name()
                                .map(|n| n.to_string_lossy().into_owned())
                                .unwrap_or_else(|| file.display().to_string())
                        );
                    }
                    for note in &summary.notes {
                        println!("  Note: {note}");
                    }
                }
            }
            Err(error) => {
                bar.finish();
                eprintln!("Error: {}", error.message);
                failures.push((input.clone(), error));
            }
        }
    }
    if total > 1 && !args.quiet {
        println!(
            "Batch complete: {} done, {} failed, {} total.",
            done,
            failures.len(),
            total
        );
        for (input, error) in &failures {
            println!("  Failed: {} ({})", input.display(), error.kind.label());
        }
    }
    match failures.first() {
        None => 0,
        Some((_, error)) => error.kind.exit_code(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn argv(parts: &[&str]) -> Vec<String> {
        parts.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn dual_mode_dispatch_no_args_gui_args_cli() {
        assert_eq!(launch_mode(&[]), LaunchMode::Gui);
        assert_eq!(launch_mode(&argv(&["-?"])), LaunchMode::Cli);
        assert_eq!(
            launch_mode(&argv(&["scan.ply", "-u", "m"])),
            LaunchMode::Cli
        );
        assert_eq!(launch_mode(&argv(&["views", "house.ply"])), LaunchMode::Cli);
    }

    #[test]
    fn question_mark_is_help_everywhere() {
        for args in [
            argv(&["-?"]),
            argv(&["-h"]),
            argv(&["--help"]),
            argv(&["views", "-?"]),
            argv(&["views", "--help"]),
            argv(&["scan.ply", "-?"]),
        ] {
            match parse_args(&args) {
                Ok(Parsed::Print(text)) => {
                    assert!(text.contains("USAGE:"), "{args:?}");
                    assert!(text.contains("--units"), "{args:?}");
                    assert!(text.contains("-?"), "{args:?}");
                }
                _ => panic!("{args:?} should print help"),
            }
        }
    }

    #[test]
    fn unknown_switch_suggests_closest_match() {
        let err = parse_args(&argv(&["scan.ply", "--unit", "m"]))
            .err()
            .unwrap();
        assert_eq!(err.kind, ErrorKind::Usage);
        assert_eq!(err.kind.exit_code(), 2);
        assert!(
            err.message.contains("Unknown switch \"--unit\""),
            "{}",
            err.message
        );
        assert!(
            err.message.contains("Did you mean --units?"),
            "{}",
            err.message
        );
        assert!(err.message.contains("Usage:"), "{}", err.message);
        assert!(err.message.contains("Example:"), "{}", err.message);
        assert!(err.message.contains("scanforge -?"), "{}", err.message);

        let err = parse_args(&argv(&["views", "house.ply", "--sectoin", "4"]))
            .err()
            .unwrap();
        assert!(
            err.message.contains("Did you mean --section?"),
            "{}",
            err.message
        );
        assert!(err.message.contains("scanforge views"), "{}", err.message);
    }

    #[test]
    fn missing_value_and_invalid_value_are_formatted() {
        let err = parse_args(&argv(&["scan.ply", "--units"])).err().unwrap();
        assert_eq!(err.kind.exit_code(), 2);
        assert!(err.message.contains("needs a value"), "{}", err.message);
        assert!(err.message.contains("Usage:"), "{}", err.message);

        let err = parse_args(&argv(&["scan.ply", "-u", "furlongs"]))
            .err()
            .unwrap();
        assert_eq!(err.kind, ErrorKind::InvalidOption);
        assert_eq!(err.kind.exit_code(), 4);
        // Valid values are listed, with usage + example + help pointer.
        assert!(err.message.contains("mm"), "{}", err.message);
        assert!(err.message.contains("Example:"), "{}", err.message);
        assert!(err.message.contains("scanforge -?"), "{}", err.message);
    }

    #[test]
    fn convert_subcommand_and_legacy_bare_form_parse_the_same() {
        for args in [
            argv(&["convert", "house.ply", "--to", "autocad", "-u", "m"]),
            argv(&["house.ply", "--to", "autocad", "-u", "m"]),
        ] {
            match parse_args(&args) {
                Ok(Parsed::Run(parsed)) => {
                    assert_eq!(parsed.inputs, vec!["house.ply".to_string()]);
                    assert_eq!(parsed.destination, Some(Destination::AutoCad));
                    assert_eq!(parsed.formats, None);
                }
                _ => panic!("{args:?} should parse as convert"),
            }
        }
        // Neither --to nor -f: both None here; run() defaults to the
        // AutoCAD package.
        match parse_args(&argv(&["house.ply", "-u", "m"])) {
            Ok(Parsed::Run(parsed)) => {
                assert_eq!(parsed.destination, None);
                assert_eq!(parsed.formats, None);
            }
            _ => panic!("legacy form should parse"),
        }
        // Explicit format list.
        match parse_args(&argv(&["house.ply", "-u", "m", "-f", "dxf,obj,glb"])) {
            Ok(Parsed::Run(parsed)) => {
                assert_eq!(
                    parsed.formats,
                    Some(vec![OutFormat::Dxf, OutFormat::Obj, OutFormat::Glb])
                );
            }
            _ => panic!("format list should parse"),
        }
    }

    #[test]
    fn to_and_format_together_is_a_formatted_conflict() {
        let err = parse_args(&argv(&[
            "house.ply",
            "-u",
            "m",
            "--to",
            "recap",
            "-f",
            "e57",
        ]))
        .err()
        .unwrap();
        assert_eq!(err.kind, ErrorKind::Usage);
        assert!(err.message.contains("Choose one"), "{}", err.message);
        assert!(err.message.contains("Usage:"), "{}", err.message);
        assert!(err.message.contains("Example:"), "{}", err.message);
    }

    #[test]
    fn invalid_destination_and_format_list_valid_values() {
        let err = parse_args(&argv(&["house.ply", "-u", "m", "--to", "blender"]))
            .err()
            .unwrap();
        assert_eq!(err.kind, ErrorKind::InvalidOption);
        assert_eq!(err.kind.exit_code(), 4);
        assert!(err.message.contains("autocad"), "{}", err.message);
        assert!(err.message.contains("3dsmax"), "{}", err.message);

        let err = parse_args(&argv(&["house.ply", "-u", "m", "-f", "dxf,banana"]))
            .err()
            .unwrap();
        assert_eq!(err.kind.exit_code(), 4);
        assert!(err.message.contains("dxf, obj"), "{}", err.message);

        // Missing --to value names an example value.
        let err = parse_args(&argv(&["house.ply", "--to"])).err().unwrap();
        assert!(err.message.contains("--to autocad"), "{}", err.message);

        // Did-you-mean reaches --to.
        let err = parse_args(&argv(&["house.ply", "--too", "autocad"]))
            .err()
            .unwrap();
        assert!(
            err.message.contains("Did you mean --to?"),
            "{}",
            err.message
        );
    }

    #[test]
    fn inspect_subcommand_parses() {
        match parse_args(&argv(&["inspect", "a.ply", "b.obj", "-q"])) {
            Ok(Parsed::Inspect(parsed)) => {
                assert_eq!(
                    parsed.inputs,
                    vec!["a.ply".to_string(), "b.obj".to_string()]
                );
                assert!(parsed.quiet);
            }
            _ => panic!("inspect should parse"),
        }
        for args in [argv(&["inspect", "-?"]), argv(&["convert", "-?"])] {
            match parse_args(&args) {
                Ok(Parsed::Print(text)) => assert!(text.contains("USAGE:"), "{args:?}"),
                _ => panic!("{args:?} should print help"),
            }
        }
        let err = parse_args(&argv(&["inspect", "a.ply", "--units", "m"]))
            .err()
            .unwrap();
        assert_eq!(err.kind, ErrorKind::Usage);
        assert!(err.message.contains("scanforge inspect"), "{}", err.message);
    }

    #[test]
    fn edit_distance_basics() {
        assert_eq!(edit_distance("--units", "--units"), 0);
        assert_eq!(edit_distance("--unit", "--units"), 1);
        assert!(edit_distance("--bogus", "--units") > 3);
    }
    #[test]
    fn views_new_switches_parse() {
        let parsed = parse_args(&argv(&[
            "views",
            "house.obj",
            "scan.e57",
            "cloud.laz",
            "model.glb",
            "--appearance",
            "line",
            "-p",
            "large",
            "--section",
            "1.2",
            "--section-thickness=0.3",
        ]))
        .unwrap();
        match parsed {
            Parsed::Views(args) => {
                assert_eq!(args.inputs.len(), 4);
                assert_eq!(args.appearance, Appearance::Line);
                assert_eq!(args.point_size, PointSize::Large);
                assert_eq!(args.section, Some(1.2));
                assert_eq!(args.section_thickness, Some(0.3));
                assert!(args.units.is_none(), "no -u: declared units per file");
            }
            _ => panic!("expected views"),
        }
        // Short aliases + invalid values are formatted errors.
        let parsed = parse_args(&argv(&[
            "views",
            "a.las",
            "-a",
            "plain",
            "--point-size",
            "small",
        ]))
        .unwrap();
        match parsed {
            Parsed::Views(args) => {
                assert_eq!(args.appearance, Appearance::Plain);
                assert_eq!(args.point_size, PointSize::Small);
            }
            _ => panic!("expected views"),
        }
        let err = parse_args(&argv(&["views", "a.ply", "--appearance", "sparkly"]))
            .err()
            .unwrap();
        assert!(
            err.message.contains("--appearance color"),
            "{}",
            err.message
        );
        let err = parse_args(&argv(&["views", "a.ply", "--point-size", "huge"]))
            .err()
            .unwrap();
        assert!(err.message.contains("--point-size auto"), "{}", err.message);
        let err = parse_args(&argv(&["views", "a.ply", "--section-thickness", "thick"]))
            .err()
            .unwrap();
        assert!(
            err.message.contains("--section-thickness"),
            "{}",
            err.message
        );
    }

    #[test]
    fn sample_spacing_switch_parses() {
        for (value, want) in [
            ("5mm", Some(0.005)),
            ("50", Some(0.05)),
            ("1cm", Some(0.01)),
            ("off", None),
        ] {
            let parsed = parse_args(&argv(&[
                "house.ply",
                "--to",
                "recap",
                "-u",
                "m",
                "--sample-spacing",
                value,
            ]))
            .unwrap();
            match parsed {
                Parsed::Run(args) => assert_eq!(args.sample_spacing.spacing_m(), want),
                _ => panic!("expected convert"),
            }
        }
        // Default when absent; invalid value is a formatted error;
        // typo suggests the real switch.
        match parse_args(&argv(&["house.ply", "-u", "m"])).unwrap() {
            Parsed::Run(args) => {
                assert_eq!(args.sample_spacing, SampleSpacing::Default)
            }
            _ => panic!("expected convert"),
        }
        let err = parse_args(&argv(&["house.ply", "--sample-spacing", "banana"]))
            .err()
            .unwrap();
        assert_eq!(err.kind, ErrorKind::InvalidOption);
        assert!(err.message.contains("--sample-spacing"), "{}", err.message);
        let err = parse_args(&argv(&["house.ply", "--sample-spacign", "5mm"]))
            .err()
            .unwrap();
        assert!(
            err.message.contains("Did you mean --sample-spacing?"),
            "{}",
            err.message
        );
    }
}
