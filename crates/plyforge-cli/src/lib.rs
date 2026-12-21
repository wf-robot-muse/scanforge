//! PlyForge command-line interface, as a library.
//!
//! Since v0.3.0 there is one PlyForge file per platform and it is both
//! the GUI and the CLI: opened with no arguments it shows the window,
//! run with arguments it executes this CLI. That is why the CLI lives
//! in a library — the desktop binary (`src-tauri`) calls [`run_cli`]
//! when arguments are present, and the standalone `plyforge` binary
//! (kept for tests and CI smoke checks, no longer published) calls it
//! always. [`launch_mode`] is the one dispatch decision both share.
//!
//! Thin shell over `plyforge-core`: parse switches (short and long forms
//! are exact aliases; `-?`, `-h`, and `--help` all show help), expand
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

use plyforge_core::{
    convert_file, generate_views_file, help_text, inspect_file, parse_view_formats, thousands,
    ConvertOptions, ErrorKind, Mode, PlyError, Progress, ProgressSink, Reduce, Summary, Unit,
    Units, ViewKind, ViewsOptions, VERSION,
};

/// Which face of the single dual-mode PlyForge file to run.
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
}

impl Command {
    fn usage(self) -> &'static str {
        match self {
            Command::Convert => "plyforge [OPTIONS] <input.ply> [more.ply ...] -u <units>",
            Command::Views => "plyforge views <input.ply> [more.ply ...] -u <units> [OPTIONS]",
        }
    }

    fn example(self) -> &'static str {
        match self {
            Command::Convert => "plyforge scan.ply -u m:ft",
            Command::Views => "plyforge views house.ply -u m:ft --section 4",
        }
    }

    fn switches(self) -> &'static [&'static str] {
        match self {
            Command::Convert => &[
                "--output",
                "--format",
                "--mode",
                "--reduce",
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
                "--size",
                "--no-dimensions",
                "--reduce",
                "--units",
                "--quiet",
                "--help",
                "--version",
            ],
        }
    }
}

/// Format one command-line error block: what was wrong, the correct
/// usage, a working example, and where full help lives. The CLI
/// prints this after an `Error: ` prefix on stderr.
fn format_cli_error(command: Command, headline: &str) -> String {
    format!(
        "{headline}\n\nUsage: {}\nExample: {}\n\nRun 'plyforge -?' for full help with examples.",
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
        format!("Unknown switch \"{unknown}\".{suggestion} PlyForge switches: {list} (short forms: -u -o -f -m -r -q -h -? -V)."),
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

/// Parsed command line.
struct Args {
    inputs: Vec<String>,
    output: Option<String>,
    format: String,
    mode: Mode,
    reduce: Option<Reduce>,
    units: Option<Units>,
    restart: bool,
    quiet: bool,
}

/// Parsed `plyforge views ...` command line.
struct ViewsArgs {
    inputs: Vec<String>,
    output: Option<String>,
    views: Vec<ViewKind>,
    png: bool,
    dxf: bool,
    section: Option<f64>,
    size: u32,
    dimensions: bool,
    reduce: Option<Reduce>,
    units: Option<Units>,
    quiet: bool,
}

/// What `main` should do after parsing.
enum Parsed {
    Run(Box<Args>),
    Views(Box<ViewsArgs>),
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
                "Something unexpected failed inside PlyForge. No output was                  finalized. Please re-run with the same command; if it fails                  again, report the input file and command line as a bug.",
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
    // `views` as the first argument selects the orthogonal-views
    // subcommand; conversion syntax is unchanged otherwise. (A PLY
    // file literally named `views` can be given as `./views`.)
    if argv.first().map(|a| a.as_str()) == Some("views") {
        return parse_views_args(&argv[1..]);
    }
    let mut args = Args {
        inputs: Vec::new(),
        output: None,
        format: "dxf".to_string(),
        mode: Mode::Auto,
        reduce: None,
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
                return Ok(Parsed::Print(format!("plyforge {VERSION}\n")));
            }
            "-o" | "--output" => args.output = Some(take_value("--output")?),
            "-f" | "--format" => args.format = take_value("--format")?,
            "-m" | "--mode" => {
                let value = take_value("--mode")?;
                args.mode = Mode::parse(&value).map_err(|e| option_error(Command::Convert, e))?;
            }
            "-r" | "--reduce" => {
                let value = take_value("--reduce")?;
                args.reduce =
                    Some(Reduce::parse(&value).map_err(|e| option_error(Command::Convert, e))?);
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
                                return Ok(Parsed::Print(format!("plyforge {VERSION}\n")));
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
    Ok(Parsed::Run(Box::new(args)))
}

fn example_value(switch: &str) -> &'static str {
    match switch {
        "--output" => "converted/",
        "--format" => "dxf",
        "--mode" => "auto",
        "--reduce" => "25%",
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
    let info = inspect_file(input)?;
    match info.declared_units {
        Some(unit) => Ok((Units::label_only(unit), Some(unit))),
        None => Err(option_error(
            command,
            plyforge_core::units::missing_units_error(),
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
    // Format gate: v1 writes DXF only, and says so plainly.
    if !args.format.eq_ignore_ascii_case("dxf") {
        let error = option_error(
            Command::Convert,
            PlyError::invalid_option(format!(
                "Output format \"{}\" is not available in PlyForge {VERSION}: \
                 conversion writes DXF only (the architecture supports more \
                 formats later). Valid value: dxf. Use -f dxf, or drop --format \
                 since dxf is the default.",
                args.format
            )),
        );
        eprintln!("Error: {}", error.message);
        return error.kind.exit_code();
    }

    if args.inputs.is_empty() {
        let error = usage_error(
            Command::Convert,
            "No input files given. Name at least one .ply file to convert.",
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

    // Resolve output destinations.
    let outputs = match resolve_outputs(&inputs, args.output.as_deref()) {
        Ok(outputs) => outputs,
        Err(error) => {
            eprintln!("Error: {}", error.message);
            return error.kind.exit_code();
        }
    };

    let total = inputs.len();
    let mut failures: Vec<(PathBuf, PlyError)> = Vec::new();
    let mut converted = 0usize;

    for (index, ((input, output), units_result)) in inputs
        .iter()
        .zip(outputs.iter())
        .zip(units_per_file.iter())
        .enumerate()
    {
        let (units, declared) = match units_result {
            Ok(pair) => *pair,
            Err(error) => {
                print_file_error(Command::Convert, error);
                failures.push((input.clone(), error.clone()));
                continue;
            }
        };
        let options = ConvertOptions {
            mode: args.mode,
            units,
            reduce: args.reduce,
            restart: args.restart,
        };
        let mut bar = ProgressBar::new(args.quiet, index + 1, total, input);
        match convert_file(input, output, &options, &mut bar) {
            Ok(summary) => {
                bar.finish();
                converted += 1;
                if !args.quiet {
                    if let Some(unit) = declared {
                        println!("{}", declared_units_notice(unit));
                    }
                    println!("{}", summary_line(input, output, &options, &summary));
                    for note in &summary.notes {
                        println!("  Note: {note}");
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
                             pattern; PlyForge expands * and ? wildcards itself so \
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

/// Decide each output path. Default: beside the input, `.dxf` extension.
/// `-o` with one input may name the file or a folder; with several
/// inputs it must be a folder (created if needed).
fn resolve_outputs(inputs: &[PathBuf], output: Option<&str>) -> Result<Vec<PathBuf>, PlyError> {
    let default_for = |input: &Path| -> PathBuf {
        let mut path = input.to_path_buf();
        path.set_extension("dxf");
        path
    };
    let Some(output) = output else {
        return Ok(inputs.iter().map(|i| default_for(i)).collect());
    };
    let output_path = PathBuf::from(output);
    let looks_like_file = output_path
        .extension()
        .map(|e| e.eq_ignore_ascii_case("dxf"))
        .unwrap_or(false);

    if inputs.len() == 1 && looks_like_file {
        return Ok(vec![output_path]);
    }
    if inputs.len() > 1 && looks_like_file {
        return Err(usage_error(
            Command::Convert,
            format!(
                "--output \"{output}\" names a single .dxf file, but {} inputs were \
                 given; they cannot all write to one file. Give an output folder \
                 instead (for example -o converted/), or convert one file at a time.",
                inputs.len()
            ),
        ));
    }
    // Folder destination: create it if missing so `-o converted/` just
    // works in scripts.
    if !output_path.exists() {
        std::fs::create_dir_all(&output_path).map_err(|e| {
            plyforge_core::error::output_io_error(
                &format!("output folder \"{}\"", output_path.display()),
                &e,
            )
        })?;
    } else if !output_path.is_dir() {
        return Err(usage_error(
            Command::Convert,
            format!(
                "--output \"{output}\" exists and is not a folder. Give a folder for \
                 batch output, or a .dxf file name for a single input."
            ),
        ));
    }
    Ok(inputs
        .iter()
        .map(|input| {
            let name = default_for(input)
                .file_name()
                .map(|n| n.to_os_string())
                .unwrap_or_else(|| "output.dxf".into());
            output_path.join(name)
        })
        .collect())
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
        plyforge_core::error::input_io_error(&format!("folder \"{}\"", folder_path.display()), &e)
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

/// One-line conversion summary (notes print on following lines).
fn summary_line(input: &Path, output: &Path, options: &ConvertOptions, s: &Summary) -> String {
    let mut text = format!(
        "{} -> {} ({}): {} vertices in",
        input.display(),
        output.display(),
        options.units.describe(),
        thousands(s.vertices_in)
    );
    match s.mode_used {
        Mode::Mesh => {
            text += &format!(
                ", {} faces in, {} faces out in {} polyface {}",
                thousands(s.faces_in),
                thousands(s.faces_out),
                thousands(s.entities_out),
                if s.entities_out == 1 {
                    "entity"
                } else {
                    "entities"
                }
            );
        }
        _ => {
            text += &format!(", {} points out", thousands(s.points_out));
        }
    }
    if s.colors_preserved {
        text += ", colors preserved";
    }
    if s.resumed {
        text += ", resumed from checkpoint";
    }
    text += &format!(
        ". Output {} in {:.2}s.",
        human_bytes(s.output_bytes),
        s.elapsed_secs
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
    last_stage: Option<plyforge_core::Stage>,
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

/// Parse `plyforge views ...` switches. Same conventions as convert:
/// short/long aliases, `--name value` and `--name=value`.
fn parse_views_args(argv: &[String]) -> Result<Parsed, PlyError> {
    let mut args = ViewsArgs {
        inputs: Vec::new(),
        output: None,
        views: ViewKind::SIX.to_vec(),
        png: true,
        dxf: true,
        section: None,
        size: 2048,
        dimensions: true,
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
                return Ok(Parsed::Print(format!("plyforge {VERSION}\n")));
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
            "No input files given. Name at least one .ply file to generate views from.",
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

    // Units gate, per file: explicit -u, else the file's declared
    // units, else the missing-units error for that file.
    let units_per_file: Vec<Result<(Units, Option<Unit>), PlyError>> = inputs
        .iter()
        .map(|input| resolve_units(Command::Views, args.units, input))
        .collect();

    let total = inputs.len();
    let mut failures: Vec<(PathBuf, PlyError)> = Vec::new();
    let mut done = 0usize;
    for (index, (input, units_result)) in inputs.iter().zip(units_per_file.iter()).enumerate() {
        let (units, declared) = match units_result {
            Ok(pair) => *pair,
            Err(error) => {
                print_file_error(Command::Views, error);
                failures.push((input.clone(), error.clone()));
                continue;
            }
        };
        let options = ViewsOptions {
            units,
            views: args.views.clone(),
            png: args.png,
            dxf: args.dxf,
            section: args.section,
            size: args.size,
            dimensions: args.dimensions,
            reduce: args.reduce,
            previews: false,
        };
        let output_dir = match &args.output {
            Some(dir) => PathBuf::from(dir),
            None => input
                .parent()
                .filter(|p| !p.as_os_str().is_empty())
                .map(|p| p.to_path_buf())
                .unwrap_or_else(|| PathBuf::from(".")),
        };
        let mut bar = ProgressBar::new(args.quiet, index + 1, total, input);
        match generate_views_file(input, &output_dir, &options, &mut bar) {
            Ok(summary) => {
                bar.finish();
                done += 1;
                if !args.quiet {
                    if let Some(unit) = declared {
                        println!("{}", declared_units_notice(unit));
                    }
                    let kind = match summary.mode_used {
                        Mode::Mesh => format!("mesh, {} faces", thousands(summary.faces_in)),
                        _ => format!("point cloud, {} points", thousands(summary.vertices_in)),
                    };
                    println!(
                        "{} — {}, {} vertices. Units: {}.",
                        input.display(),
                        kind,
                        thousands(summary.vertices_in),
                        units.describe()
                    );
                    println!(
                        "Overall dimensions: {} (auto-aligned to principal axes).",
                        summary.dimensions_line(units)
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
        assert!(err.message.contains("plyforge -?"), "{}", err.message);

        let err = parse_args(&argv(&["views", "house.ply", "--sectoin", "4"]))
            .err()
            .unwrap();
        assert!(
            err.message.contains("Did you mean --section?"),
            "{}",
            err.message
        );
        assert!(err.message.contains("plyforge views"), "{}", err.message);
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
        assert!(err.message.contains("plyforge -?"), "{}", err.message);
    }

    #[test]
    fn edit_distance_basics() {
        assert_eq!(edit_distance("--units", "--units"), 0);
        assert_eq!(edit_distance("--unit", "--units"), 1);
        assert!(edit_distance("--bogus", "--units") > 3);
    }
}
