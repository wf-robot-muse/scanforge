//! WebAssembly bindings for the PlyForge web version.
//!
//! The browser reads the user's PLY file locally and hands the bytes to
//! [`convert_ply`]; the DXF bytes come back for download. Nothing is
//! uploaded anywhere — conversion happens entirely in the tab, using the
//! same `plyforge-core` engine as the desktop app and CLI. The only
//! desktop feature the web version lacks is checkpoint/resume (a browser
//! tab has nowhere durable to keep a checkpoint), and the page says so.

use plyforge_core::{
    convert_bytes, help_topics_json, inspect_bytes, ConvertOptions, Mode, Progress, ProgressSink,
    Reduce, Units, VERSION,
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
/// throws the descriptive error message as a string. Includes
/// `declared_units` (symbol, e.g. `"m"`) and `declared_units_name`
/// (e.g. `"meters"`) when the file header declares units, else `null`;
/// the frontend shows them in the file metadata and prepopulates
/// "Units in file" (output stays "Same").
#[wasm_bindgen]
pub fn inspect_ply(bytes: &[u8], label: &str) -> Result<String, JsValue> {
    let info = inspect_bytes(bytes, label).map_err(|e| JsValue::from_str(&e.message))?;
    let declared_units = match info.declared_units {
        Some(unit) => format!("{:?}", unit.symbol()),
        None => "null".to_string(),
    };
    let declared_units_name = match info.declared_units {
        Some(unit) => format!("{:?}", unit.name()),
        None => "null".to_string(),
    };
    Ok(format!(
        "{{\"format\":{:?},\"vertex_count\":{},\"face_count\":{},\"is_mesh\":{},\"has_vertex_color\":{},\"declared_units\":{},\"declared_units_name\":{},\"description\":{:?}}}",
        info.format,
        info.vertex_count,
        info.face_count,
        info.is_mesh,
        info.has_vertex_color,
        declared_units,
        declared_units_name,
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

/// The shared help topics as JSON — the one help content source
/// behind the web help modal, the desktop GUI modal, and CLI `-?`.
/// Returns `[{"id":..,"group":..,"title":..,"body":..}, ...]`.
#[wasm_bindgen]
pub fn help_topics() -> String {
    help_topics_json()
}

/// The shared help as plain text (identical to CLI `-?` output).
#[wasm_bindgen]
pub fn help_text() -> String {
    plyforge_core::help_text()
}

/// PlyForge version string.
#[wasm_bindgen]
pub fn version() -> String {
    VERSION.to_string()
}

/// Result of a web views run: one ZIP with every view file, a human
/// summary, and preview PNGs for the thumbnail grid.
#[wasm_bindgen]
pub struct ViewsResult {
    zip: Vec<u8>,
    summary: String,
    /// JSON array of view names, parallel to `preview(index)`.
    preview_names: String,
    previews: Vec<Vec<u8>>,
}

#[wasm_bindgen]
impl ViewsResult {
    /// ZIP archive containing `<name>_<view>.png/.dxf` for every view.
    #[wasm_bindgen(getter)]
    pub fn zip(&self) -> Vec<u8> {
        self.zip.clone()
    }

    /// Human-readable summary (same wording as CLI/GUI).
    #[wasm_bindgen(getter)]
    pub fn summary(&self) -> String {
        self.summary.clone()
    }

    /// JSON array of preview view names (`["front","back",...]`).
    #[wasm_bindgen(getter)]
    pub fn preview_names(&self) -> String {
        self.preview_names.clone()
    }

    /// Number of preview thumbnails.
    #[wasm_bindgen(getter)]
    pub fn preview_count(&self) -> usize {
        self.previews.len()
    }

    /// Preview PNG bytes by index.
    pub fn preview(&self, index: usize) -> Vec<u8> {
        self.previews.get(index).cloned().unwrap_or_default()
    }
}

/// Generate the six orthogonal views from PLY bytes.
///
/// * `units` — `m` (label only) or `m:ft` (scale), required.
/// * `views` — `` (all six) or a comma list (`front,top`).
/// * `format` — `png`, `dxf`, or `png,dxf`.
/// * `section` — `` (none) or cut height in target units (`4`).
/// * `size` — PNG long edge in pixels.
/// * `dimensions` — annotate scale bar + overall dimensions.
/// * `reduce` — `` (none), `25%`, or `500000`.
/// * `progress` — optional JS callback `(stage, done, total, bytes)`.
///
/// Throws the descriptive error message as a string on failure.
#[wasm_bindgen]
#[allow(clippy::too_many_arguments)]
pub fn views_ply(
    bytes: &[u8],
    label: &str,
    base_name: &str,
    units: &str,
    views: &str,
    format: &str,
    section: &str,
    size: u32,
    dimensions: bool,
    reduce: &str,
    progress: Option<js_sys::Function>,
) -> Result<ViewsResult, JsValue> {
    use plyforge_core::{
        bundle_zip, generate_views_bytes, parse_view_formats, ViewKind, ViewsOptions,
    };
    if units.trim().is_empty() {
        return Err(JsValue::from_str(
            &plyforge_core::units::missing_units_error().message,
        ));
    }
    let units = Units::parse(units).map_err(|e| JsValue::from_str(&e.message))?;
    let view_list = if views.trim().is_empty() {
        ViewKind::SIX.to_vec()
    } else {
        ViewKind::parse_list(views).map_err(|e| JsValue::from_str(&e.message))?
    };
    let (png, dxf) = parse_view_formats(format).map_err(|e| JsValue::from_str(&e.message))?;
    let section = if section.trim().is_empty() {
        None
    } else {
        Some(section.trim().parse::<f64>().map_err(|_| {
            JsValue::from_str(&format!(
                "Cannot read section height \"{section}\". Give the cut height above \
                 the model's bottom in target units, e.g. 4."
            ))
        })?)
    };
    let reduce = if reduce.trim().is_empty() {
        None
    } else {
        Some(Reduce::parse(reduce).map_err(|e| JsValue::from_str(&e.message))?)
    };
    let options = ViewsOptions {
        units,
        views: view_list,
        png,
        dxf,
        section,
        size,
        dimensions,
        reduce,
        previews: true,
    };
    let mut sink = JsSink { callback: progress };
    let (outputs, summary) = generate_views_bytes(bytes, label, base_name, &options, &mut sink)
        .map_err(|e| JsValue::from_str(&e.message))?;

    let file_count: usize = outputs
        .iter()
        .map(|o| o.png.is_some() as usize + o.dxf.is_some() as usize)
        .sum();
    let mut text = format!(
        "Views for {} ({}): overall dimensions {} (auto-aligned to principal axes). \
         {} files in the ZIP, {} bytes total.",
        label,
        units.describe(),
        summary.dimensions_line(units),
        file_count,
        plyforge_core::thousands(summary.output_bytes)
    );
    for note in &summary.notes {
        text += &format!("\nNote: {note}");
    }
    let preview_names = format!(
        "[{}]",
        summary
            .previews
            .iter()
            .map(|(name, _)| format!("{name:?}"))
            .collect::<Vec<_>>()
            .join(",")
    );
    Ok(ViewsResult {
        zip: bundle_zip(&outputs),
        summary: text,
        preview_names,
        previews: summary.previews.into_iter().map(|(_, png)| png).collect(),
    })
}
