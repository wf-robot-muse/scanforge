//! WebAssembly bindings for the PlyForge web version.
//!
//! The browser reads the user's PLY file locally and hands the bytes to
//! [`convert_ply`]; the DXF bytes come back for download. Nothing is
//! uploaded anywhere — conversion happens entirely in the tab, using the
//! same `plyforge-core` engine as the desktop app and CLI. The only
//! desktop feature the web version lacks is checkpoint/resume (a browser
//! tab has nowhere durable to keep a checkpoint), and the page says so.

use plyforge_core::{
    convert_bytes, inspect_bytes, ConvertOptions, Mode, Progress, ProgressSink, Reduce, Units,
    HELP_TEXT, VERSION,
};
use wasm_bindgen::prelude::*;

/// Progress sink forwarding updates to a JavaScript callback as
/// `(stage_label, done, total, output_bytes)`.
struct JsSink {
    callback: Option<js_sys::Function>,
}

impl ProgressSink for JsSink {
    fn progress(&mut self, progress: &Progress) {
        if let Some(callback) = &self.callback {
            let this = JsValue::NULL;
            let _ = callback.call4(
                &this,
                &JsValue::from_str(progress.stage.label()),
                &JsValue::from_f64(progress.done as f64),
                &JsValue::from_f64(progress.total as f64),
                &JsValue::from_f64(progress.output_bytes as f64),
            );
        }
    }
}

/// Parse the shared option strings exactly as the CLI does, so web, GUI,
/// and CLI accept identical values and produce identical errors.
fn parse_options(units: &str, mode: &str, reduce: &str) -> Result<ConvertOptions, JsValue> {
    let units = if units.trim().is_empty() {
        return Err(JsValue::from_str(
            &plyforge_core::units::missing_units_error().message,
        ));
    } else {
        Units::parse(units).map_err(|e| JsValue::from_str(&e.message))?
    };
    let mode = Mode::parse(mode).map_err(|e| JsValue::from_str(&e.message))?;
    let reduce = if reduce.trim().is_empty() {
        None
    } else {
        Some(Reduce::parse(reduce).map_err(|e| JsValue::from_str(&e.message))?)
    };
    Ok(ConvertOptions {
        mode,
        units,
        reduce,
        restart: false,
    })
}

/// Inspect PLY bytes; returns a JSON description for the file list, or
/// throws the descriptive error message as a string.
#[wasm_bindgen]
pub fn inspect_ply(bytes: &[u8], label: &str) -> Result<String, JsValue> {
    let info = inspect_bytes(bytes, label).map_err(|e| JsValue::from_str(&e.message))?;
    Ok(format!(
        "{{\"format\":{:?},\"vertex_count\":{},\"face_count\":{},\"is_mesh\":{},\"has_vertex_color\":{},\"description\":{:?}}}",
        info.format,
        info.vertex_count,
        info.face_count,
        info.is_mesh,
        info.has_vertex_color,
        info.describe()
    ))
}

/// Result of a web conversion: DXF bytes plus a human summary. Exposed
/// as a JS object with `dxf` (Uint8Array) and `summary` (string) fields
/// via getters.
#[wasm_bindgen]
pub struct ConvertResult {
    dxf: Vec<u8>,
    summary: String,
}

#[wasm_bindgen]
impl ConvertResult {
    /// The converted DXF file bytes.
    #[wasm_bindgen(getter)]
    pub fn dxf(&self) -> Vec<u8> {
        self.dxf.clone()
    }

    /// Human-readable conversion summary (same wording as CLI/GUI).
    #[wasm_bindgen(getter)]
    pub fn summary(&self) -> String {
        self.summary.clone()
    }
}

/// Convert PLY bytes to DXF bytes.
///
/// * `units` — `m` (label only) or `m:ft` (scale), required.
/// * `mode` — `auto`, `mesh`, or `point`.
/// * `reduce` — `` (none), `25%`, or `500000`.
/// * `progress` — optional JS callback `(stage, done, total, bytes)`.
///
/// Throws the descriptive error message as a string on failure.
#[wasm_bindgen]
pub fn convert_ply(
    bytes: &[u8],
    label: &str,
    units: &str,
    mode: &str,
    reduce: &str,
    progress: Option<js_sys::Function>,
) -> Result<ConvertResult, JsValue> {
    let options = parse_options(units, mode, reduce)?;
    let mut sink = JsSink { callback: progress };
    let (dxf, summary) = convert_bytes(bytes, label, &options, &mut sink)
        .map_err(|e| JsValue::from_str(&e.message))?;

    let mut text = format!(
        "Converted {} -> DXF ({}): {} vertices in",
        label,
        options.units.describe(),
        plyforge_core::thousands(summary.vertices_in)
    );
    if summary.mode_used == Mode::Mesh {
        text += &format!(
            ", {} faces in, {} faces out in {} polyface {}",
            plyforge_core::thousands(summary.faces_in),
            plyforge_core::thousands(summary.faces_out),
            plyforge_core::thousands(summary.entities_out),
            if summary.entities_out == 1 {
                "entity"
            } else {
                "entities"
            }
        );
    } else {
        text += &format!(
            ", {} points out",
            plyforge_core::thousands(summary.points_out)
        );
    }
    text += &format!(
        ". Output {} bytes in {:.2}s.",
        plyforge_core::thousands(summary.output_bytes),
        summary.elapsed_secs
    );
    for note in &summary.notes {
        text += &format!("\nNote: {note}");
    }

    Ok(ConvertResult { dxf, summary: text })
}

/// The shared help text (identical to `plyforge --help`).
#[wasm_bindgen]
pub fn help_text() -> String {
    HELP_TEXT.to_string()
}

/// PlyForge version string.
#[wasm_bindgen]
pub fn version() -> String {
    VERSION.to_string()
}
