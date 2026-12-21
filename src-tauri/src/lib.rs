//! PlyForge desktop GUI (Tauri 2) — command layer.
//!
//! The webview (`gui/`) is a clean single window; everything substantive
//! happens here and in `plyforge-core`: inspecting dropped files,
//! converting with progress events, cancellation, and the shared help
//! text. The frontend never touches the filesystem directly — paths come
//! from the native dialog plugin or drag-and-drop, and all user text is
//! rendered as text, never HTML (input-security rule).
//!
//! Conversions run on a blocking worker thread so the window stays
//! responsive; progress is emitted as `plyforge-progress` events,
//! throttled to ~10/second. Cancel sets a flag the engine polls at chunk
//! boundaries — the checkpoint is kept, so converting again resumes.

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use plyforge_core::{
    convert_file, generate_views_file, help_topics_json, inspect_file, parse_view_formats,
    thousands, ConvertOptions, Mode, Progress, ProgressSink, Reduce, Units, ViewKind, ViewsOptions,
    VERSION,
};
use serde::{Deserialize, Serialize};
use tauri::{AppHandle, Emitter, Manager, State};

/// Shared cancellation flag for the running conversion batch.
struct CancelFlag(Arc<AtomicBool>);

/// Header facts for one file in the GUI list.
#[derive(Serialize)]
struct InspectDto {
    path: String,
    name: String,
    description: String,
    is_mesh: bool,
    vertex_count: u64,
    face_count: u64,
    /// Units declared in the file header, as a symbol (`"m"`), or
    /// `None` when the file declares none. The frontend shows it in
    /// the file metadata and prepopulates "Units in file" with it.
    declared_units: Option<String>,
    /// Full name of `declared_units` (`"meters"`), for display.
    declared_units_name: Option<String>,
}

/// One file's outcome in a batch (success summary or descriptive error).
#[derive(Serialize)]
struct FileResultDto {
    input: String,
    output: String,
    ok: bool,
    message: String,
    notes: Vec<String>,
}

/// Batch outcome returned to the frontend.
#[derive(Serialize)]
struct BatchDto {
    results: Vec<FileResultDto>,
    converted: usize,
    failed: usize,
}

/// Conversion request from the frontend. Option strings are parsed by
/// the same core parsers the CLI uses, so values and errors match
/// everywhere (`units`: `m` or `m:ft`; `reduce`: ``, `25%`, `500000`).
#[derive(Deserialize)]
struct ConvertRequest {
    paths: Vec<String>,
    output_dir: Option<String>,
    units: String,
    mode: String,
    reduce: String,
    restart: bool,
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
            "plyforge-progress",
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

/// Inspect one PLY file for the file list (detected type + counts).
#[tauri::command]
fn inspect(path: String) -> Result<InspectDto, String> {
    let path_buf = PathBuf::from(&path);
    let info = inspect_file(&path_buf).map_err(|e| e.message)?;
    Ok(InspectDto {
        name: path_buf
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| path.clone()),
        description: info.describe(),
        is_mesh: info.is_mesh,
        vertex_count: info.vertex_count,
        face_count: info.face_count,
        declared_units: info.declared_units.map(|unit| unit.symbol().to_string()),
        declared_units_name: info.declared_units.map(|unit| unit.name().to_string()),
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

/// PlyForge version for the About line.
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

/// Convert every requested file. One bad file does not stop the batch;
/// each result carries its summary or descriptive error.
#[tauri::command]
async fn convert_files(
    app: AppHandle,
    state: State<'_, CancelFlag>,
    request: ConvertRequest,
) -> Result<BatchDto, String> {
    // Parse options with the core parsers (identical errors to the CLI).
    if request.units.trim().is_empty() {
        return Err(plyforge_core::units::missing_units_error().message);
    }
    let units = Units::parse(&request.units).map_err(|e| e.message)?;
    let mode = Mode::parse(&request.mode).map_err(|e| e.message)?;
    let reduce = if request.reduce.trim().is_empty() {
        None
    } else {
        Some(Reduce::parse(&request.reduce).map_err(|e| e.message)?)
    };
    if request.paths.is_empty() {
        return Err(
            "No files selected. Drop PLY files onto the window or use Add files… first."
                .to_string(),
        );
    }

    let cancel = state.0.clone();
    cancel.store(false, Ordering::SeqCst);

    // The engine is CPU/IO-bound and synchronous; run it off the UI
    // thread so progress events and Cancel stay live.
    let batch = tauri::async_runtime::spawn_blocking(move || {
        let options = ConvertOptions {
            mode,
            units,
            reduce,
            restart: request.restart,
        };
        let total = request.paths.len();
        let mut results = Vec::new();
        let mut converted = 0usize;

        for (index, input) in request.paths.iter().enumerate() {
            let input_path = PathBuf::from(input);
            let output_path = match &request.output_dir {
                Some(dir) if !dir.trim().is_empty() => {
                    let mut name = input_path.clone();
                    name.set_extension("dxf");
                    PathBuf::from(dir).join(
                        name.file_name()
                            .map(|n| n.to_os_string())
                            .unwrap_or_else(|| "output.dxf".into()),
                    )
                }
                _ => {
                    let mut path = input_path.clone();
                    path.set_extension("dxf");
                    path
                }
            };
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
            match convert_file(&input_path, &output_path, &options, &mut sink) {
                Ok(summary) => {
                    converted += 1;
                    let mut message = format!("{} vertices in", thousands(summary.vertices_in));
                    if summary.mode_used == Mode::Mesh {
                        message += &format!(
                            ", {} faces in, {} faces out in {} polyface {}",
                            thousands(summary.faces_in),
                            thousands(summary.faces_out),
                            thousands(summary.entities_out),
                            if summary.entities_out == 1 {
                                "entity"
                            } else {
                                "entities"
                            }
                        );
                    } else {
                        message += &format!(", {} points out", thousands(summary.points_out));
                    }
                    if summary.colors_preserved {
                        message += ", colors preserved";
                    }
                    if summary.resumed {
                        message += ", resumed from checkpoint";
                    }
                    message += &format!(
                        ". Output {} bytes in {:.2}s.",
                        thousands(summary.output_bytes),
                        summary.elapsed_secs
                    );
                    results.push(FileResultDto {
                        input: input.clone(),
                        output: output_path.display().to_string(),
                        ok: true,
                        message,
                        notes: summary.notes,
                    });
                }
                Err(error) => {
                    results.push(FileResultDto {
                        input: input.clone(),
                        output: output_path.display().to_string(),
                        ok: false,
                        message: error.message,
                        notes: Vec::new(),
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
    std::fs::write(&tmp, &text)
        .map_err(|e| format!("Cannot save output history: {e}"))?;
    std::fs::rename(&tmp, &path)
        .map_err(|e| format!("Cannot save output history: {e}"))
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
                "Error: PlyForge GUI failed to start: {error}. On Windows the GUI \
                 needs the Microsoft WebView2 runtime (preinstalled on Windows 11 \
                 and current Windows 10); on Linux it needs a graphical session. \
                 The command line in this same file still works: PlyForge -?"
            );
            std::process::exit(15);
        });
}

/// Views request from the frontend. Option strings are parsed by the
/// same core parsers the CLI uses (`views`: comma list or empty for
/// all six; `format`: `png`, `dxf`, or `png,dxf`; `section`: empty or
/// a height in target units).
#[derive(Deserialize)]
struct ViewsRequest {
    paths: Vec<String>,
    output_dir: Option<String>,
    units: String,
    views: String,
    format: String,
    section: String,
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
    if request.units.trim().is_empty() {
        return Err(plyforge_core::units::missing_units_error().message);
    }
    let units = Units::parse(&request.units).map_err(|e| e.message)?;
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
    if request.paths.is_empty() {
        return Err(
            "No files selected. Drop PLY files onto the window or use Add files… first."
                .to_string(),
        );
    }

    let cancel = state.0.clone();
    cancel.store(false, Ordering::SeqCst);

    let batch = tauri::async_runtime::spawn_blocking(move || {
        let options = ViewsOptions {
            units,
            views,
            png,
            dxf,
            section,
            size: request.size,
            dimensions: request.dimensions,
            reduce,
            previews: true,
        };
        let total = request.paths.len();
        let mut results = Vec::new();
        let mut done = 0usize;

        for (index, input) in request.paths.iter().enumerate() {
            let input_path = PathBuf::from(input);
            let output_dir = match &request.output_dir {
                Some(dir) if !dir.trim().is_empty() => PathBuf::from(dir),
                _ => input_path
                    .parent()
                    .filter(|p| !p.as_os_str().is_empty())
                    .map(|p| p.to_path_buf())
                    .unwrap_or_else(|| PathBuf::from(".")),
            };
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
            match generate_views_file(&input_path, &output_dir, &options, &mut sink) {
                Ok(summary) => {
                    done += 1;
                    let message = format!(
                        "Overall dimensions: {} (auto-aligned to principal axes). \
                         Wrote {} files, {} bytes in {:.2}s.",
                        summary.dimensions_line(units),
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
