//! ScanForge desktop GUI (Tauri 2) — command layer.
//!
//! The webview (`gui/`) is a clean single window; everything substantive
//! happens here and in `scanforge-core`: inspecting dropped files
//! (PLY/OBJ/E57/LAS/GLB metadata), converting to a destination package
//! (AutoCAD / ReCap / 3ds Max) or explicit format list with progress
//! events, cancellation, and the shared help text. The frontend never touches the filesystem directly — paths come
//! from the native dialog plugin or drag-and-drop, and all user text is
//! rendered as text, never HTML (input-security rule).
//!
//! Conversions run on a blocking worker thread so the window stays
//! responsive; progress is emitted as `scanforge-progress` events,
//! throttled to ~10/second. Cancel sets a flag the engine polls at chunk
//! boundaries — the checkpoint is kept, so converting again resumes.

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use scanforge_core::{
    convert_hub_file, convert_job_folder, help_topics_json, inspect_any_file, parse_formats,
    parse_view_formats, thousands, views_job_file, views_job_folder, Appearance, ConvertOptions,
    Destination, HubOptions, Mode, OutFormat, PointSize, Progress, ProgressSink, Reduce,
    SampleSpacing, Unit, Units, ViewKind, ViewsOptions, VERSION,
};
use serde::{Deserialize, Serialize};
use tauri::{AppHandle, Emitter, Manager, State};

/// Shared cancellation flag for the running conversion batch.
struct CancelFlag(Arc<AtomicBool>);

/// Metadata inventory for one file in the GUI list. The original
/// fields (`path`, `name`, `description`, `is_mesh`, counts,
/// `declared_units*`) are unchanged; Stage B adds `format`, the full
/// `detail` inventory, and the per-attribute flags.
#[derive(Serialize)]
struct InspectDto {
    path: String,
    name: String,
    /// Compact one-line metadata description (middle-dot separated).
    description: String,
    /// Full metadata inventory, one fact per line.
    detail: Vec<String>,
    /// Input format label (`PLY`, `OBJ`, `E57`, `LAS`, `GLB`).
    format: String,
    is_mesh: bool,
    vertex_count: u64,
    face_count: u64,
    /// Bounds dimensions `[dx, dy, dz]` in source units, if known.
    dims: Option<[f64; 3]>,
    /// Units declared in the file, as a symbol (`"m"`), or `None`
    /// when the file declares none. The frontend shows it in the
    /// file metadata and prepopulates "Units in file" with it.
    declared_units: Option<String>,
    /// Full name of `declared_units` (`"meters"`), for display.
    declared_units_name: Option<String>,
    has_vertex_color: bool,
    has_face_color: bool,
    has_alpha: bool,
    has_normals: bool,
    has_uv: bool,
    texture_files: Vec<String>,
    classification_values: Option<usize>,
    fields: Vec<String>,
    crs: Option<String>,
    gps: bool,
    lighting: bool,
    lights: usize,
    cameras: usize,
    material_count: usize,
    comments: Vec<String>,
    notes: Vec<String>,
}

/// One file's outcome in a batch (success summary or descriptive
/// error). Original fields (`input`, `output`, `ok`, `message`,
/// `notes`) are unchanged; Stage B adds the job folder/files,
/// destination/formats, metadata description, converted /
/// not-convertible lists, and counts (zero/empty on failure).
#[derive(Serialize)]
struct FileResultDto {
    input: String,
    /// Job folder path (same as `folder`).
    output: String,
    ok: bool,
    message: String,
    notes: Vec<String>,
    /// Job folder path (`<name>_scanforge/`).
    folder: String,
    /// File names written in the job folder, report included.
    files: Vec<String>,
    /// Destination name (`autocad`/`recap`/`3dsmax`), or `None` for
    /// an explicit format list.
    destination: Option<String>,
    /// Destination display label (`AutoCAD`/`ReCap`/`3ds Max`).
    destination_label: Option<String>,
    /// Canonical format names written (`["dxf", "e57"]`).
    formats: Vec<String>,
    /// Format display labels (`["DXF", "E57"]`).
    format_labels: Vec<String>,
    /// Compact one-line metadata description of the input.
    metadata_description: String,
    converted: Vec<String>,
    not_convertible: Vec<String>,
    vertices_in: u64,
    faces_in: u64,
    vertices_out: u64,
    points_out: u64,
    /// Points surface-sampled from a mesh for E57/LAS (0 = none).
    sampled_points: u64,
    faces_out: u64,
    entities_out: u64,
    output_bytes: u64,
}

/// Batch outcome returned to the frontend.
#[derive(Serialize)]
struct BatchDto {
    results: Vec<FileResultDto>,
    converted: usize,
    failed: usize,
}

/// Conversion request from the frontend. Option strings are parsed
/// by the same core parsers the CLI uses, so values and errors match
/// everywhere (`units`: `m` or `m:ft`; `reduce`: ``, `25%`, `500000`).
/// `destination` (`autocad`/`recap`/`3dsmax`) and `formats`
/// (comma list `dxf,obj,glb,e57,las`) are mutually exclusive;
/// neither (or both absent/`null`/empty) means the default AutoCAD
/// package. Both fields are optional for older frontends.
#[derive(Deserialize)]
struct ConvertRequest {
    paths: Vec<String>,
    output_dir: Option<String>,
    units: String,
    mode: String,
    reduce: String,
    restart: bool,
    #[serde(default)]
    destination: Option<String>,
    #[serde(default, alias = "format")]
    formats: Option<String>,
    /// Mesh -> E57/LAS surface-sampling spacing (`5mm`, `50mm`,
    /// `1cm`, bare number = mm, `off`); absent/empty = 5 mm default.
    #[serde(default)]
    sample_spacing: Option<String>,
}

/// Progress event payload for the GUI bar + numbers.
#[derive(Serialize, Clone)]
struct ProgressDto {
    file_index: usize,
    file_total: usize,
    file_name: String,
    stage: String,
    done: u64,
    total: u64,
    output_bytes: u64,
    resumed: bool,
}

/// Engine progress sink that forwards to the webview (throttled) and
/// polls the shared cancel flag.
struct GuiSink {
    app: AppHandle,
    cancel: Arc<AtomicBool>,
    file_index: usize,
    file_total: usize,
    file_name: String,
    last_emit: Instant,
}

impl ProgressSink for GuiSink {
    fn progress(&mut self, progress: &Progress) {
        if self.last_emit.elapsed() < Duration::from_millis(100) && progress.done < progress.total {
            return;
        }
        self.last_emit = Instant::now();
        let _ = self.app.emit(
            "scanforge-progress",
            ProgressDto {
                file_index: self.file_index,
                file_total: self.file_total,
                file_name: self.file_name.clone(),
                stage: progress.stage.label().to_string(),
                done: progress.done,
                total: progress.total,
                output_bytes: progress.output_bytes,
                resumed: progress.resumed,
            },
        );
    }

    fn cancelled(&self) -> bool {
        self.cancel.load(Ordering::SeqCst)
    }
}

/// Inspect one input file (PLY/OBJ/E57/LAS/GLB) for the file list:
/// detected type, counts, declared units, and the full metadata
/// inventory. LAZ returns the honest LASzip error.
#[tauri::command]
fn inspect(path: String) -> Result<InspectDto, String> {
    let path_buf = PathBuf::from(&path);
    let info = inspect_any_file(&path_buf).map_err(|e| e.message)?;
    Ok(InspectDto {
        name: path_buf
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| path.clone()),
        description: info.describe(),
        detail: info.detail_lines(),
        format: info.format.clone(),
        is_mesh: info.is_mesh,
        vertex_count: info.vertex_count,
        face_count: info.face_count,
        dims: info.dims,
        declared_units: info.declared_units.map(|unit| unit.symbol().to_string()),
        declared_units_name: info.declared_units.map(|unit| unit.name().to_string()),
        has_vertex_color: info.has_vertex_color,
        has_face_color: info.has_face_color,
        has_alpha: info.has_alpha,
        has_normals: info.has_normals,
        has_uv: info.has_uv,
        texture_files: info.texture_files.clone(),
        classification_values: info.classification_values,
        fields: info.fields.clone(),
        crs: info.crs.clone(),
        gps: info.gps,
        lighting: info.lighting,
        lights: info.lights,
        cameras: info.cameras,
        material_count: info.material_count,
        comments: info.comments.clone(),
        notes: info.notes.clone(),
        path,
    })
}

/// The shared help topics as JSON — the one help content source
/// behind the GUI help modal, the per-section ⓘ modals, the web
/// modal, and CLI `-?` output. The frontend renders it as text.
#[tauri::command]
fn help_topics() -> String {
    help_topics_json()
}

/// ScanForge version for the About line.
#[tauri::command]
fn version() -> String {
    VERSION.to_string()
}

/// Request cancellation of the running batch. The engine stops at the
/// next chunk boundary and keeps its checkpoint for resume.
#[tauri::command]
fn cancel_conversion(state: State<'_, CancelFlag>) {
    state.0.store(true, Ordering::SeqCst);
}

/// Resolve the destination package / explicit format list from the
/// request strings. Both given is an error (choose one); neither
/// means the default AutoCAD package.
fn resolve_destination(
    destination: Option<&str>,
    formats: Option<&str>,
) -> Result<(Option<Destination>, Vec<OutFormat>), String> {
    let destination = match destination.map(str::trim).filter(|value| !value.is_empty()) {
        Some(value) => Some(Destination::parse(value).map_err(|e| e.message)?),
        None => None,
    };
    let formats: Vec<OutFormat> = match formats.map(str::trim).filter(|value| !value.is_empty()) {
        Some(value) => parse_formats(value).map_err(|e| e.message)?,
        None => Vec::new(),
    };
    if destination.is_some() && !formats.is_empty() {
        return Err(
            "Choose one: a destination package (autocad = DXF + E57, recap = \
             E57 + LAS, 3dsmax = GLB + OBJ) or an explicit format list \
             (dxf,obj,glb,e57,las). Giving both is ambiguous, so ScanForge \
             refuses rather than silently ignoring one."
                .to_string(),
        );
    }
    let destination = match (destination, formats.is_empty()) {
        (Some(destination), _) => Some(destination),
        (None, true) => Some(Destination::AutoCad),
        (None, false) => None,
    };
    Ok((destination, formats))
}

/// Convert every requested file to the destination package (or
/// explicit format list). One bad file does not stop the batch;
/// each result carries its summary or descriptive error.
#[tauri::command]
async fn convert_files(
    app: AppHandle,
    state: State<'_, CancelFlag>,
    request: ConvertRequest,
) -> Result<BatchDto, String> {
    // Parse options with the core parsers (identical errors to the CLI).
    if request.units.trim().is_empty() {
        return Err(scanforge_core::units::missing_units_error().message);
    }
    let units = Units::parse(&request.units).map_err(|e| e.message)?;
    let mode = Mode::parse(&request.mode).map_err(|e| e.message)?;
    let reduce = if request.reduce.trim().is_empty() {
        None
    } else {
        Some(Reduce::parse(&request.reduce).map_err(|e| e.message)?)
    };
    let (destination, formats) =
        resolve_destination(request.destination.as_deref(), request.formats.as_deref())?;
    let sample_spacing = SampleSpacing::parse(request.sample_spacing.as_deref().unwrap_or(""))
        .map_err(|e| e.message)?;
    if request.paths.is_empty() {
        return Err(
            "No files selected. Drop PLY, OBJ, E57, LAS, or GLB files onto the \
             window or use Add files… first."
                .to_string(),
        );
    }

    let cancel = state.0.clone();
    cancel.store(false, Ordering::SeqCst);

    // The engine is CPU/IO-bound and synchronous; run it off the UI
    // thread so progress events and Cancel stay live.
    let batch = tauri::async_runtime::spawn_blocking(move || {
        let options = HubOptions {
            destination,
            formats,
            convert: ConvertOptions {
                mode,
                units,
                reduce,
                restart: request.restart,
            },
            sample_spacing,
        };
        let total = request.paths.len();
        let mut results = Vec::new();
        let mut converted = 0usize;

        for (index, input) in request.paths.iter().enumerate() {
            let input_path = PathBuf::from(input);
            // Output folder field is the root; the job folder
            // (<name>_scanforge/) is created under it.
            let output_root = match &request.output_dir {
                Some(dir) if !dir.trim().is_empty() => Some(PathBuf::from(dir)),
                _ => None,
            };
            let output_path = convert_job_folder(&input_path, output_root.as_deref());
            let file_name = input_path
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_else(|| input.clone());
            let mut sink = GuiSink {
                app: app.clone(),
                cancel: cancel.clone(),
                file_index: index + 1,
                file_total: total,
                file_name,
                last_emit: Instant::now() - Duration::from_secs(1),
            };
            let started = Instant::now();
            match convert_hub_file(&input_path, output_root.as_deref(), &options, &mut sink) {
                Ok(job) => {
                    converted += 1;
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
                    let mut message =
                        format!("{}: {} vertices in", package, thousands(counts.vertices_in));
                    if job.metadata.is_mesh {
                        message += &format!(
                            ", {} faces in, {} vertices out, {} faces out",
                            thousands(counts.faces_in),
                            thousands(counts.vertices_out),
                            thousands(counts.faces_out)
                        );
                    } else {
                        message += &format!(", {} points out", thousands(counts.points_out));
                    }
                    if counts.sampled_points > 0 {
                        message += &format!(
                            ", {} sampled points ({} mm spacing)",
                            thousands(counts.sampled_points),
                            counts.sample_spacing_m.unwrap_or(0.0) * 1000.0
                        );
                    }
                    if counts.entities_out > 0 {
                        message += &format!(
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
                        message += ", resumed from checkpoint";
                    }
                    message += &format!(
                        ". Output {} bytes in {:.2}s.",
                        thousands(counts.output_bytes),
                        started.elapsed().as_secs_f64()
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
                    results.push(FileResultDto {
                        input: input.clone(),
                        output: job.folder.display().to_string(),
                        ok: true,
                        message,
                        notes: counts.notes.clone(),
                        folder: job.folder.display().to_string(),
                        files,
                        destination: job.destination.map(|d| d.name().to_string()),
                        destination_label: job.destination.map(|d| d.label().to_string()),
                        formats: job.formats.iter().map(|f| f.name().to_string()).collect(),
                        format_labels: job.formats.iter().map(|f| f.label().to_string()).collect(),
                        metadata_description: job.metadata.describe(),
                        converted: counts.converted.clone(),
                        not_convertible: counts.not_convertible.clone(),
                        vertices_in: counts.vertices_in,
                        faces_in: counts.faces_in,
                        vertices_out: counts.vertices_out,
                        points_out: counts.points_out,
                        sampled_points: counts.sampled_points,
                        faces_out: counts.faces_out,
                        entities_out: counts.entities_out,
                        output_bytes: counts.output_bytes,
                    });
                }
                Err(error) => {
                    let resolved = options.resolved_formats();
                    results.push(FileResultDto {
                        input: input.clone(),
                        output: output_path.display().to_string(),
                        ok: false,
                        message: error.message,
                        notes: Vec::new(),
                        folder: output_path.display().to_string(),
                        files: Vec::new(),
                        destination: options.destination.map(|d| d.name().to_string()),
                        destination_label: options.destination.map(|d| d.label().to_string()),
                        formats: resolved.iter().map(|f| f.name().to_string()).collect(),
                        format_labels: resolved.iter().map(|f| f.label().to_string()).collect(),
                        metadata_description: String::new(),
                        converted: Vec::new(),
                        not_convertible: Vec::new(),
                        vertices_in: 0,
                        faces_in: 0,
                        vertices_out: 0,
                        points_out: 0,
                        sampled_points: 0,
                        faces_out: 0,
                        entities_out: 0,
                        output_bytes: 0,
                    });
                }
            }
            if cancel.load(Ordering::SeqCst) {
                break;
            }
        }

        BatchDto {
            failed: results.iter().filter(|r| !r.ok).count(),
            converted,
            results,
        }
    })
    .await
    .map_err(|e| format!("Conversion worker failed unexpectedly: {e}"))?;

    Ok(batch)
}

/// Output-history persistence (v0.5.0): the frontend owns the entry
/// schema/caps (gui/history.js, 8 MiB budget); Rust only stores the
/// serialized JSON in the app-data directory, size-capped and
/// written atomically (temp file + rename) so a crash mid-write
/// cannot corrupt the previous history.
const HISTORY_MAX_BYTES: usize = 8 * 1024 * 1024;

fn history_path(app: &AppHandle) -> Result<PathBuf, String> {
    let dir = app
        .path()
        .app_data_dir()
        .map_err(|e| format!("Cannot find the app data folder for output history: {e}"))?;
    std::fs::create_dir_all(&dir)
        .map_err(|e| format!("Cannot create the app data folder for output history: {e}"))?;
    Ok(dir.join("history.json"))
}

#[tauri::command]
fn history_load(app: AppHandle) -> Result<String, String> {
    let path = history_path(&app)?;
    match std::fs::read_to_string(&path) {
        Ok(text) if text.len() <= HISTORY_MAX_BYTES * 2 => Ok(text),
        Ok(_) => Ok(String::new()), // oversized: frontend treats as empty
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(String::new()),
        Err(e) => Err(format!("Cannot read output history: {e}")),
    }
}

#[tauri::command]
fn history_save(app: AppHandle, text: String) -> Result<(), String> {
    if text.len() > HISTORY_MAX_BYTES {
        return Err("Output history is too large to save.".to_string());
    }
    // Shape-check untrusted frontend text before storing; the
    // frontend schema-validates every entry again on load.
    let trimmed = text.trim();
    if !trimmed.starts_with('[') || !trimmed.ends_with(']') {
        return Err("Output history data was not a JSON array.".to_string());
    }
    let path = history_path(&app)?;
    let tmp = path.with_extension("json.tmp");
    std::fs::write(&tmp, &text).map_err(|e| format!("Cannot save output history: {e}"))?;
    std::fs::rename(&tmp, &path).map_err(|e| format!("Cannot save output history: {e}"))
}

#[tauri::command]
fn history_clear(app: AppHandle) -> Result<(), String> {
    let path = history_path(&app)?;
    match std::fs::remove_file(&path) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(format!("Cannot clear output history: {e}")),
    }
}

/// Build and run the Tauri application.
pub fn run() {
    tauri::Builder::default()
        .plugin(tauri_plugin_dialog::init())
        .manage(CancelFlag(Arc::new(AtomicBool::new(false))))
        .invoke_handler(tauri::generate_handler![
            inspect,
            help_topics,
            version,
            cancel_conversion,
            convert_files,
            generate_views,
            open_folder,
            history_load,
            history_save,
            history_clear
        ])
        .run(tauri::generate_context!())
        .unwrap_or_else(|error| {
            // No stack traces for the user: one descriptive line.
            // (On Windows GUI-subsystem builds there may be no console;
            // the message still lands in the OS error log via stderr
            // when launched from a terminal.)
            eprintln!(
                "Error: ScanForge GUI failed to start: {error}. On Windows the GUI \
                 needs the Microsoft WebView2 runtime (preinstalled on Windows 11 \
                 and current Windows 10); on Linux it needs a graphical session. \
                 The command line in this same file still works: ScanForge -?"
            );
            std::process::exit(15);
        });
}

/// Views request from the frontend. Option strings are parsed by the
/// same core parsers the CLI uses (`views`: comma list or empty for
/// all six; `format`: `png`, `dxf`, or `png,dxf`; `section`: empty or
/// a height in target units; `section_thickness`: empty or the total
/// slab thickness; `appearance`: `color`/`plain`/`line`;
/// `point_size`: `auto`/`small`/`medium`/`large`). Units protocol:
/// `m` / `m:ft` explicit, empty = units declared in each file
/// (E57/GLB meters by spec), `:ft` = declared units scaled to feet.
/// The newer fields are optional for older frontends.
#[derive(Deserialize)]
struct ViewsRequest {
    paths: Vec<String>,
    output_dir: Option<String>,
    units: String,
    views: String,
    format: String,
    section: String,
    #[serde(default)]
    section_thickness: Option<String>,
    #[serde(default)]
    appearance: Option<String>,
    #[serde(default)]
    point_size: Option<String>,
    size: u32,
    dimensions: bool,
    reduce: String,
}

/// One preview thumbnail for the post-generation grid.
#[derive(Serialize)]
struct PreviewDto {
    name: String,
    /// `data:image/png;base64,...` for direct use as an img src.
    data_url: String,
}

/// One file's views outcome.
#[derive(Serialize)]
struct ViewsFileResultDto {
    input: String,
    output_dir: String,
    ok: bool,
    message: String,
    notes: Vec<String>,
    files: Vec<String>,
    previews: Vec<PreviewDto>,
}

/// Views batch outcome returned to the frontend.
#[derive(Serialize)]
struct ViewsBatchDto {
    results: Vec<ViewsFileResultDto>,
    done: usize,
    failed: usize,
}

/// Minimal base64 encoder for preview data URLs (no extra dependency
/// for one small job).
fn base64_encode(data: &[u8]) -> String {
    const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(data.len().div_ceil(3) * 4);
    for chunk in data.chunks(3) {
        let b = [
            chunk[0] as u32,
            *chunk.get(1).unwrap_or(&0) as u32,
            *chunk.get(2).unwrap_or(&0) as u32,
        ];
        let n = (b[0] << 16) | (b[1] << 8) | b[2];
        out.push(ALPHABET[(n >> 18) as usize & 63] as char);
        out.push(ALPHABET[(n >> 12) as usize & 63] as char);
        out.push(if chunk.len() > 1 {
            ALPHABET[(n >> 6) as usize & 63] as char
        } else {
            '='
        });
        out.push(if chunk.len() > 2 {
            ALPHABET[n as usize & 63] as char
        } else {
            '='
        });
    }
    out
}

/// Generate orthogonal views for every requested file. One bad file
/// does not stop the batch; each result carries its summary (with
/// preview thumbnails) or descriptive error.
#[tauri::command]
async fn generate_views(
    app: AppHandle,
    state: State<'_, CancelFlag>,
    request: ViewsRequest,
) -> Result<ViewsBatchDto, String> {
    // Declared-units protocol (see ViewsRequest): empty keeps each
    // file's declared unit, `:ft` scales declared -> feet, anything
    // else is an explicit units choice that wins over declarations.
    let units_text = request.units.trim();
    let mut options = if units_text.is_empty() {
        ViewsOptions::declared(None)
    } else if let Some(target) = units_text.strip_prefix(':') {
        let target = Unit::parse(target).map_err(|e| e.message)?;
        ViewsOptions::declared(Some(target))
    } else {
        ViewsOptions::new(Units::parse(units_text).map_err(|e| e.message)?)
    };
    let views = if request.views.trim().is_empty() {
        ViewKind::SIX.to_vec()
    } else {
        ViewKind::parse_list(&request.views).map_err(|e| e.message)?
    };
    let (png, dxf) = parse_view_formats(&request.format).map_err(|e| e.message)?;
    let section = if request.section.trim().is_empty() {
        None
    } else {
        Some(request.section.trim().parse::<f64>().map_err(|_| {
            format!(
                "Cannot read section height \"{}\". Give the cut height above the \
                 model's bottom in target units, e.g. 4.",
                request.section
            )
        })?)
    };
    let reduce = if request.reduce.trim().is_empty() {
        None
    } else {
        Some(Reduce::parse(&request.reduce).map_err(|e| e.message)?)
    };
    let section_thickness = match request
        .section_thickness
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
    {
        None => None,
        Some(value) => Some(value.parse::<f64>().map_err(|_| {
            format!(
                "Cannot read section slab thickness \"{value}\". Give the total \
                 thickness in target units, e.g. 0.3."
            )
        })?),
    };
    let appearance = match request
        .appearance
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
    {
        None => Appearance::Color,
        Some(value) => Appearance::parse(value).map_err(|e| e.message)?,
    };
    let point_size = match request
        .point_size
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
    {
        None => PointSize::Auto,
        Some(value) => PointSize::parse(value).map_err(|e| e.message)?,
    };
    if request.paths.is_empty() {
        return Err(
            "No files selected. Drop PLY, OBJ, E57, LAS, LAZ, or GLB files onto \
             the window or use Add files… first."
                .to_string(),
        );
    }

    let cancel = state.0.clone();
    cancel.store(false, Ordering::SeqCst);

    options.views = views;
    options.png = png;
    options.dxf = dxf;
    options.section = section;
    options.section_thickness = section_thickness;
    options.size = request.size;
    options.dimensions = request.dimensions;
    options.reduce = reduce;
    options.appearance = appearance;
    options.point_size = point_size;
    options.previews = true;

    let batch = tauri::async_runtime::spawn_blocking(move || {
        let total = request.paths.len();
        let mut results = Vec::new();
        let mut done = 0usize;

        for (index, input) in request.paths.iter().enumerate() {
            let input_path = PathBuf::from(input);
            let output_root = match &request.output_dir {
                Some(dir) if !dir.trim().is_empty() => Some(PathBuf::from(dir)),
                _ => None,
            };
            let output_dir = views_job_folder(&input_path, output_root.as_deref());
            let file_name = input_path
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_else(|| input.clone());
            let mut sink = GuiSink {
                app: app.clone(),
                cancel: cancel.clone(),
                file_index: index + 1,
                file_total: total,
                file_name,
                last_emit: Instant::now() - Duration::from_secs(1),
            };
            // Views accept every hub input format (PLY, OBJ, E57,
            // LAS, LAZ, GLB); units resolve per file in the core.
            let views_result =
                views_job_file(&input_path, output_root.as_deref(), &options, &mut sink);
            match views_result {
                Ok((output_dir, summary)) => {
                    done += 1;
                    let message = format!(
                        "Overall dimensions: {} (auto-aligned to principal axes). \
                         Wrote {} files, {} bytes in {:.2}s.",
                        summary.dimensions_line(summary.units_used),
                        summary.files.len(),
                        thousands(summary.output_bytes),
                        summary.elapsed_secs
                    );
                    results.push(ViewsFileResultDto {
                        input: input.clone(),
                        output_dir: output_dir.display().to_string(),
                        ok: true,
                        message,
                        notes: summary.notes,
                        files: summary
                            .files
                            .iter()
                            .map(|f| {
                                f.file_name()
                                    .map(|n| n.to_string_lossy().into_owned())
                                    .unwrap_or_else(|| f.display().to_string())
                            })
                            .collect(),
                        previews: summary
                            .previews
                            .iter()
                            .map(|(name, png)| PreviewDto {
                                name: name.clone(),
                                data_url: format!("data:image/png;base64,{}", base64_encode(png)),
                            })
                            .collect(),
                    });
                }
                Err(error) => {
                    results.push(ViewsFileResultDto {
                        input: input.clone(),
                        output_dir: output_dir.display().to_string(),
                        ok: false,
                        message: error.message,
                        notes: Vec::new(),
                        files: Vec::new(),
                        previews: Vec::new(),
                    });
                }
            }
            if cancel.load(Ordering::SeqCst) {
                break;
            }
        }

        ViewsBatchDto {
            failed: results.iter().filter(|r| !r.ok).count(),
            done,
            results,
        }
    })
    .await
    .map_err(|e| format!("Views worker failed unexpectedly: {e}"))?;

    Ok(batch)
}

/// Open a folder in the OS file manager (the "Open folder" button
/// after views generation). The path must exist and be a directory.
#[tauri::command]
fn open_folder(path: String) -> Result<(), String> {
    let dir = PathBuf::from(&path);
    if !dir.is_dir() {
        return Err(format!(
            "Cannot open \"{path}\": it is not an existing folder."
        ));
    }
    #[cfg(target_os = "macos")]
    let mut command = {
        let mut c = std::process::Command::new("open");
        c.arg(&dir);
        c
    };
    #[cfg(target_os = "windows")]
    let mut command = {
        let mut c = std::process::Command::new("explorer");
        c.arg(&dir);
        c
    };
    #[cfg(all(unix, not(target_os = "macos")))]
    let mut command = {
        let mut c = std::process::Command::new("xdg-open");
        c.arg(&dir);
        c
    };
    command
        .spawn()
        .map(|_| ())
        .map_err(|e| format!("Cannot open folder \"{path}\": {e}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn destination_resolution_defaults_conflicts_and_parses() {
        // Neither: default AutoCAD package.
        let (destination, formats) = resolve_destination(None, None).unwrap();
        assert_eq!(destination, Some(Destination::AutoCad));
        assert!(formats.is_empty());
        let (destination, _) = resolve_destination(Some(""), Some("")).unwrap();
        assert_eq!(destination, Some(Destination::AutoCad));

        // Destination only / formats only.
        let (destination, _) = resolve_destination(Some("recap"), None).unwrap();
        assert_eq!(destination, Some(Destination::ReCap));
        let (destination, formats) = resolve_destination(None, Some("dxf,glb")).unwrap();
        assert_eq!(destination, None);
        assert_eq!(formats, vec![OutFormat::Dxf, OutFormat::Glb]);

        // Both: choose-one error. Invalid values list the valid ones.
        assert!(resolve_destination(Some("autocad"), Some("dxf"))
            .unwrap_err()
            .contains("Choose one"));
        assert!(resolve_destination(Some("blender"), None)
            .unwrap_err()
            .contains("autocad"));
        assert!(resolve_destination(None, Some("banana"))
            .unwrap_err()
            .contains("dxf, obj"));
    }
}
