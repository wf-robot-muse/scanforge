//! WebAssembly bindings for the ScanForge web version.
//!
//! The browser reads the user's file locally (PLY, OBJ, E57, LAS,
//! LAZ, or GLB) and hands the bytes to [`convert_hub`]; a job-folder ZIP for
//! the chosen destination package (AutoCAD / ReCap / 3ds Max) or
//! explicit format list comes back for download. Nothing is uploaded
//! anywhere — conversion happens entirely in the tab, using the same
//! `scanforge-core` engine as the desktop app and CLI. The only
//! desktop feature the web version lacks is checkpoint/resume (a browser
//! tab has nowhere durable to keep a checkpoint), and the page says so.
//! [`inspect_ply`] / [`convert_ply`] remain as delegating aliases.

use scanforge_core::{
    convert_hub_bytes, help_topics_json, inspect_any_bytes, parse_formats, views_job_bytes,
    Appearance, ConvertOptions, Destination, HubBytesSummary, HubOptions, Metadata, Mode,
    PointSize, Progress, ProgressSink, Reduce, SampleSpacing, Unit, Units, VERSION,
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

fn json_string(text: &str) -> String {
    format!("\"{}\"", json_escape(text))
}

fn json_opt_string(text: Option<&str>) -> String {
    match text {
        Some(text) => json_string(text),
        None => "null".to_string(),
    }
}

fn json_string_array(items: &[String]) -> String {
    format!(
        "[{}]",
        items
            .iter()
            .map(|item| json_string(item))
            .collect::<Vec<_>>()
            .join(",")
    )
}

/// Metadata inventory as JSON (shared by `inspect_any` and the hub
/// conversion summary).
fn metadata_json(info: &Metadata) -> String {
    let declared_units = info.declared_units.map(|unit| unit.symbol());
    let declared_units_name = info.declared_units.map(|unit| unit.name());
    let dims = match info.dims {
        Some(dims) => format!("[{},{},{}]", dims[0], dims[1], dims[2]),
        None => "null".to_string(),
    };
    let classification_values = match info.classification_values {
        Some(values) => values.to_string(),
        None => "null".to_string(),
    };
    format!(
        "{{\"format\":{},\"description\":{},\"detail\":{},\"is_mesh\":{},\
         \"vertex_count\":{},\"face_count\":{},\"dims\":{},\
         \"declared_units\":{},\"declared_units_name\":{},\
         \"has_vertex_color\":{},\"has_face_color\":{},\"has_alpha\":{},\
         \"has_normals\":{},\"has_uv\":{},\"texture_files\":{},\
         \"classification_values\":{},\"fields\":{},\"crs\":{},\"gps\":{},\
         \"lighting\":{},\"lights\":{},\"cameras\":{},\"material_count\":{},\
         \"comments\":{},\"notes\":{}}}",
        json_string(&info.format),
        json_string(&info.describe()),
        json_string_array(&info.detail_lines()),
        info.is_mesh,
        info.vertex_count,
        info.face_count,
        dims,
        json_opt_string(declared_units),
        json_opt_string(declared_units_name),
        info.has_vertex_color,
        info.has_face_color,
        info.has_alpha,
        info.has_normals,
        info.has_uv,
        json_string_array(&info.texture_files),
        classification_values,
        json_string_array(&info.fields),
        json_opt_string(info.crs.as_deref()),
        info.gps,
        info.lighting,
        info.lights,
        info.cameras,
        info.material_count,
        json_string_array(&info.comments),
        json_string_array(&info.notes),
    )
}

/// Inspect any hub input (PLY/OBJ/E57/LAS/LAZ/GLB)
/// LASzip error); returns a JSON metadata inventory for the file
/// list, or throws the descriptive error message as a string.
/// Includes `description` (the compact one-line metadata line),
/// `detail` (full inventory lines), `declared_units` (symbol, e.g.
/// `"m"`) and `declared_units_name` (e.g. `"meters"`) when the file
/// declares units, else `null`; the frontend shows them in the file
/// metadata and prepopulates "Units in file" (output stays "Same").
#[wasm_bindgen]
pub fn inspect_any(bytes: &[u8], label: &str) -> Result<String, JsValue> {
    let info = inspect_any_bytes(bytes, label).map_err(|e| JsValue::from_str(&e.message))?;
    // Keep the declared-units fields visible in this surface's own
    // text (the JSON itself is built by metadata_json).
    let _ = info.declared_units;
    Ok(metadata_json(&info))
}

/// Inspect PLY bytes (legacy name; delegates to [`inspect_any`], so
/// every hub input format works through it too).
#[wasm_bindgen]
pub fn inspect_ply(bytes: &[u8], label: &str) -> Result<String, JsValue> {
    inspect_any(bytes, label)
}

/// Resolve hub options from the web option strings, parsed exactly
/// as the CLI parses them so values and errors match everywhere.
///
/// * `units_source` — unit symbol/name (`m`), `m:ft` (source:target),
///   or `` to use the units the file itself declares.
/// * `units_target` — `` or `same` for label-only, else the target.
/// * `mode` — `auto`, `mesh`, or `point`.
/// * `reduce_kind` / `reduce_value` — `` (none), `percent` + `25`,
///   or `count` + `500000`.
/// * `destination` — ``, `autocad`, `recap`, or `3dsmax`.
/// * `formats_csv` — `` or an explicit list (`dxf,obj,glb,e57,las`).
///
/// Destination and formats together are an error (choose one);
/// neither means the default AutoCAD package.
#[allow(clippy::too_many_arguments)]
fn parse_hub_options(
    bytes: &[u8],
    label: &str,
    units_source: &str,
    units_target: &str,
    mode: &str,
    reduce_kind: &str,
    reduce_value: &str,
    destination: &str,
    formats_csv: &str,
    sample_spacing: &str,
) -> Result<HubOptions, JsValue> {
    let err = |e: scanforge_core::PlyError| JsValue::from_str(&e.message);
    let units = resolve_units(bytes, label, units_source, units_target)?;
    let mode = Mode::parse(mode).map_err(err)?;
    let reduce = parse_reduce(reduce_kind, reduce_value)?;
    let destination = if destination.trim().is_empty() {
        None
    } else {
        Some(Destination::parse(destination).map_err(err)?)
    };
    let formats = if formats_csv.trim().is_empty() {
        Vec::new()
    } else {
        parse_formats(formats_csv).map_err(err)?
    };
    if destination.is_some() && !formats.is_empty() {
        return Err(JsValue::from_str(
            "Choose one: a destination package (autocad = DXF + E57, recap = \
             E57 + LAS, 3dsmax = GLB + OBJ) or an explicit format list \
             (dxf,obj,glb,e57,las). Giving both is ambiguous, so ScanForge \
             refuses rather than silently ignoring one.",
        ));
    }
    let destination = match (destination, formats.is_empty()) {
        (Some(destination), _) => Some(destination),
        (None, true) => Some(Destination::AutoCad),
        (None, false) => None,
    };
    Ok(HubOptions {
        destination,
        formats,
        convert: ConvertOptions {
            mode,
            units,
            reduce,
            restart: false,
        },
        sample_spacing: SampleSpacing::parse(sample_spacing).map_err(err)?,
    })
}

fn resolve_units(
    bytes: &[u8],
    label: &str,
    units_source: &str,
    units_target: &str,
) -> Result<Units, JsValue> {
    let err = |e: scanforge_core::PlyError| JsValue::from_str(&e.message);
    let source = units_source.trim();
    let target = units_target.trim();
    // Tolerate the CLI's combined `m:ft` form in the source field.
    let (source, combined_target) = match source.split_once(':') {
        Some((from, to)) => (from.trim(), Some(to.trim())),
        None => (source, None),
    };
    let target = if target.is_empty() {
        combined_target.unwrap_or("")
    } else {
        target
    };
    let source_unit = if source.is_empty() {
        // No explicit source: use the file's declared units, else
        // the standard missing-units refusal (never guess).
        let info = inspect_any_bytes(bytes, label).map_err(err)?;
        match info.declared_units {
            Some(unit) => unit,
            None => {
                return Err(JsValue::from_str(
                    &scanforge_core::units::missing_units_error().message,
                ))
            }
        }
    } else {
        Unit::parse(source).map_err(err)?
    };
    if target.is_empty() || target.eq_ignore_ascii_case("same") {
        Ok(Units::label_only(source_unit))
    } else {
        Ok(Units {
            source: source_unit,
            target: Unit::parse(target).map_err(err)?,
        })
    }
}

fn parse_reduce(kind: &str, value: &str) -> Result<Option<Reduce>, JsValue> {
    let err = |e: scanforge_core::PlyError| JsValue::from_str(&e.message);
    let kind = kind.trim().to_ascii_lowercase();
    let value = value.trim();
    match kind.as_str() {
        "" | "none" => {
            if value.is_empty() {
                Ok(None)
            } else {
                // Tolerate a bare CLI-style value (`25%` / `500000`).
                Ok(Some(Reduce::parse(value).map_err(err)?))
            }
        }
        "percent" | "%" => Ok(Some(Reduce::parse(&format!("{value}%")).map_err(err)?)),
        "count" => Ok(Some(Reduce::parse(value).map_err(err)?)),
        // Tolerate the CLI-style combined form in the kind field.
        _ if value.is_empty() => Ok(Some(Reduce::parse(&kind).map_err(err)?)),
        other => Err(JsValue::from_str(&format!(
            "Unknown reduce kind \"{other}\". Use percent (keep a percentage, \
             e.g. percent + 25) or count (target faces/points, e.g. count + \
             500000), or leave it empty for no reduction."
        ))),
    }
}

/// Result of a web conversion: job-folder ZIP bytes, a human
/// summary, and a machine-readable summary JSON. Exposed as a JS
/// object via getters.
#[wasm_bindgen]
pub struct ConvertResult {
    zip: Vec<u8>,
    summary: String,
    summary_json: String,
    folder: String,
    destination: String,
    formats: String,
}

#[wasm_bindgen]
impl ConvertResult {
    /// The job-folder ZIP bytes (<name>_scanforge/ with package
    /// files, sidecars, and scanforge-report.txt).
    #[wasm_bindgen(getter)]
    pub fn zip(&self) -> Vec<u8> {
        self.zip.clone()
    }

    /// Human-readable conversion summary (same wording as CLI/GUI).
    #[wasm_bindgen(getter)]
    pub fn summary(&self) -> String {
        self.summary.clone()
    }

    /// Machine-readable summary JSON: `{folder, report, files,
    /// destination, destination_label, formats, format_labels,
    /// metadata_description, metadata, vertices_in, faces_in,
    /// vertices_out, points_out, faces_out, entities_out,
    /// output_bytes, converted, not_convertible, notes}`.
    /// `destination` is `autocad`/`recap`/`3dsmax` or `null` for an
    /// explicit format list; `formats` are canonical names.
    #[wasm_bindgen(getter)]
    pub fn summary_json(&self) -> String {
        self.summary_json.clone()
    }

    /// Job folder name inside the ZIP (`<name>_scanforge`).
    #[wasm_bindgen(getter)]
    pub fn folder(&self) -> String {
        self.folder.clone()
    }

    /// Destination name (`autocad`/`recap`/`3dsmax`), or empty for
    /// an explicit format list.
    #[wasm_bindgen(getter)]
    pub fn destination(&self) -> String {
        self.destination.clone()
    }

    /// Comma-separated canonical format names written (`dxf,e57`).
    #[wasm_bindgen(getter)]
    pub fn formats(&self) -> String {
        self.formats.clone()
    }
}

/// Hub summary as JSON (see `ConvertResult::summary_json`).
fn hub_summary_json(summary: &HubBytesSummary) -> String {
    let counts = &summary.summary;
    format!(
        "{{\"folder\":{},\"report\":{},\"files\":{},\"destination\":{},\
         \"destination_label\":{},\"formats\":{},\"format_labels\":{},\
         \"metadata_description\":{},\"metadata\":{},\"vertices_in\":{},\
         \"faces_in\":{},\"vertices_out\":{},\"points_out\":{},\
         \"sampled_points\":{},\"sample_spacing_mm\":{},\
         \"faces_out\":{},\"entities_out\":{},\"output_bytes\":{},\
         \"converted\":{},\"not_convertible\":{},\"notes\":{}}}",
        json_string(&summary.folder),
        json_string(&summary.report),
        json_string_array(&summary.files),
        json_opt_string(summary.destination.map(|d| d.name())),
        json_opt_string(summary.destination.map(|d| d.label())),
        json_string_array(
            &summary
                .formats
                .iter()
                .map(|f| f.name().to_string())
                .collect::<Vec<_>>()
        ),
        json_string_array(
            &summary
                .formats
                .iter()
                .map(|f| f.label().to_string())
                .collect::<Vec<_>>()
        ),
        json_string(&summary.metadata.describe()),
        metadata_json(&summary.metadata),
        counts.vertices_in,
        counts.faces_in,
        counts.vertices_out,
        counts.points_out,
        counts.sampled_points,
        counts.sample_spacing_m.map(|m| m * 1000.0).unwrap_or(0.0),
        counts.faces_out,
        counts.entities_out,
        counts.output_bytes,
        json_string_array(&counts.converted),
        json_string_array(&counts.not_convertible),
        json_string_array(&counts.notes),
    )
}

/// Human-readable hub summary (same wording as CLI/GUI).
fn hub_summary_text(label: &str, options: &HubOptions, summary: &HubBytesSummary) -> String {
    let counts = &summary.summary;
    let package = match summary.destination {
        Some(destination) => format!(
            "{} package ({})",
            destination.label(),
            summary
                .formats
                .iter()
                .map(|f| f.label())
                .collect::<Vec<_>>()
                .join(" + ")
        ),
        None => summary
            .formats
            .iter()
            .map(|f| f.label())
            .collect::<Vec<_>>()
            .join(", "),
    };
    let mut text = format!(
        "Converted {} -> {} ({}, {}): {} vertices in",
        label,
        summary.folder,
        package,
        options.convert.units.describe(),
        scanforge_core::thousands(counts.vertices_in)
    );
    if summary.metadata.is_mesh {
        text += &format!(
            ", {} faces in, {} vertices out, {} faces out",
            scanforge_core::thousands(counts.faces_in),
            scanforge_core::thousands(counts.vertices_out),
            scanforge_core::thousands(counts.faces_out)
        );
        if counts.sampled_points > 0 {
            text += &format!(
                ", {} sampled points ({} mm spacing)",
                scanforge_core::thousands(counts.sampled_points),
                counts.sample_spacing_m.unwrap_or(0.0) * 1000.0
            );
        }
    } else {
        text += &format!(
            ", {} points out",
            scanforge_core::thousands(counts.points_out)
        );
    }
    if counts.entities_out > 0 {
        text += &format!(
            " in {} {}",
            scanforge_core::thousands(counts.entities_out),
            if counts.entities_out == 1 {
                "DXF entity"
            } else {
                "DXF entities"
            }
        );
    }
    text += &format!(
        ". Output {} bytes. Files: {}",
        scanforge_core::thousands(counts.output_bytes),
        summary.files.join(", ")
    );
    for note in &counts.notes {
        text += &format!("\nNote: {note}");
    }
    for item in &counts.not_convertible {
        text += &format!("\nNot convertible: {item}");
    }
    text
}

/// Convert any hub input (PLY/OBJ/E57/LAS/GLB) to a destination
/// package or explicit format list, as a job-folder ZIP.
///
/// * `units_source` — `m`, `m:ft`, or `` (file-declared units).
/// * `units_target` — ``/`same` (label only) or target unit.
/// * `mode` — `auto`, `mesh`, or `point`.
/// * `reduce_kind`/`reduce_value` — ``, `percent`+`25`, `count`+`500000`.
/// * `destination` — ``, `autocad`, `recap`, or `3dsmax`.
/// * `formats_csv` — `` or `dxf,obj,glb,e57,las` (subset).
///   Destination + formats together error; neither = AutoCAD package.
/// * `sample_spacing` — mesh -> E57/LAS surface-sampling spacing:
///   `` (5 mm default), `5mm`, `50mm`, `1cm`, bare number = mm, or
///   `off` for mesh vertices only.
/// * `progress` — optional JS callback `(stage, done, total, bytes)`.
///
/// Throws the descriptive error message as a string on failure.
#[wasm_bindgen]
#[allow(clippy::too_many_arguments)]
pub fn convert_hub(
    bytes: &[u8],
    label: &str,
    units_source: &str,
    units_target: &str,
    mode: &str,
    reduce_kind: &str,
    reduce_value: &str,
    destination: &str,
    formats_csv: &str,
    sample_spacing: &str,
    progress: Option<js_sys::Function>,
) -> Result<ConvertResult, JsValue> {
    let options = parse_hub_options(
        bytes,
        label,
        units_source,
        units_target,
        mode,
        reduce_kind,
        reduce_value,
        destination,
        formats_csv,
        sample_spacing,
    )?;
    let mut sink = JsSink { callback: progress };
    let (zip, summary) = convert_hub_bytes(bytes, label, &options, &mut sink)
        .map_err(|e| JsValue::from_str(&e.message))?;
    Ok(ConvertResult {
        zip,
        summary: hub_summary_text(label, &options, &summary),
        summary_json: hub_summary_json(&summary),
        folder: summary.folder.clone(),
        destination: summary
            .destination
            .map(|d| d.name().to_string())
            .unwrap_or_default(),
        formats: summary
            .formats
            .iter()
            .map(|f| f.name())
            .collect::<Vec<_>>()
            .join(","),
    })
}

/// Convert PLY bytes (legacy name/signature; delegates to
/// [`convert_hub`] with the default AutoCAD package).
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
    if units.trim().is_empty() {
        return Err(JsValue::from_str(
            &scanforge_core::units::missing_units_error().message,
        ));
    }
    convert_hub(
        bytes, label, units, "", mode, "", reduce, "", "", "", progress,
    )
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
    scanforge_core::help_text()
}

/// ScanForge version string.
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

/// Generate the six orthogonal views from input bytes in any hub
/// format (PLY, OBJ, E57, LAS, LAZ, GLB). OBJ MTL/texture sidecars
/// are unavailable from bytes alone and are noted in the summary.
///
/// * `units` — `m` (label only) or `m:ft` (scale) for explicit
///   units; `` (empty) uses units declared in the file (E57/GLB
///   meters by spec), `:ft` uses declared units scaled to feet.
/// * `views` — `` (all six) or a comma list (`front,top`).
/// * `format` — `png`, `dxf`, or `png,dxf`.
/// * `section` — `` (none) or cut height in target units (`4`).
/// * `size` — PNG long edge in pixels.
/// * `dimensions` — annotate scale bar + overall dimensions.
/// * `reduce` — `` (none), `25%`, or `500000`.
/// * `appearance` — `color` (default), `plain`, or `line`.
/// * `point_size` — `auto` (default), `small`, `medium`, `large`.
/// * `section_thickness` — `` (default thin slab) or total slab
///   thickness in target units.
/// * `progress` — optional JS callback `(stage, done, total, bytes)`.
///
/// Throws the descriptive error message as a string on failure.
#[wasm_bindgen]
#[allow(clippy::too_many_arguments)]
pub fn views_any(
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
    appearance: &str,
    point_size: &str,
    section_thickness: &str,
    progress: Option<js_sys::Function>,
) -> Result<ViewsResult, JsValue> {
    use scanforge_core::{parse_view_formats, ViewKind, ViewsOptions};
    let mut options = if units.trim().is_empty() {
        ViewsOptions::declared(None)
    } else if let Some(target) = units.trim().strip_prefix(':') {
        let target = Unit::parse(target).map_err(|e| JsValue::from_str(&e.message))?;
        ViewsOptions::declared(Some(target))
    } else {
        ViewsOptions::new(Units::parse(units).map_err(|e| JsValue::from_str(&e.message))?)
    };
    options.views = if views.trim().is_empty() {
        ViewKind::SIX.to_vec()
    } else {
        ViewKind::parse_list(views).map_err(|e| JsValue::from_str(&e.message))?
    };
    let (png, dxf) = parse_view_formats(format).map_err(|e| JsValue::from_str(&e.message))?;
    options.png = png;
    options.dxf = dxf;
    options.section = if section.trim().is_empty() {
        None
    } else {
        Some(section.trim().parse::<f64>().map_err(|_| {
            JsValue::from_str(&format!(
                "Cannot read section height \"{section}\". Give the cut height above \
                 the model's bottom in target units, e.g. 4."
            ))
        })?)
    };
    options.section_thickness = if section_thickness.trim().is_empty() {
        None
    } else {
        Some(section_thickness.trim().parse::<f64>().map_err(|_| {
            JsValue::from_str(&format!(
                "Cannot read section thickness \"{section_thickness}\". Give the \
                 total slab thickness in target units, e.g. 0.3."
            ))
        })?)
    };
    options.size = size;
    options.dimensions = dimensions;
    options.reduce = if reduce.trim().is_empty() {
        None
    } else {
        Some(Reduce::parse(reduce).map_err(|e| JsValue::from_str(&e.message))?)
    };
    options.appearance = if appearance.trim().is_empty() {
        Appearance::Color
    } else {
        Appearance::parse(appearance).map_err(|e| JsValue::from_str(&e.message))?
    };
    options.point_size = if point_size.trim().is_empty() {
        PointSize::Auto
    } else {
        PointSize::parse(point_size).map_err(|e| JsValue::from_str(&e.message))?
    };
    options.previews = true;
    let mut sink = JsSink { callback: progress };
    let (zip, summary) = views_job_bytes(bytes, label, base_name, &options, &mut sink)
        .map_err(|e| JsValue::from_str(&e.message))?;

    let per_view = options.png as usize + options.dxf as usize;
    let file_count: usize =
        (options.views.len() + options.section.is_some() as usize) * per_view + 1;
    let mut text = format!(
        "Views for {} ({}): overall dimensions {} (auto-aligned to principal axes). \
         {} files in the ZIP, {} bytes total.",
        label,
        summary.units_used.describe(),
        summary.dimensions_line(summary.units_used),
        file_count,
        scanforge_core::thousands(summary.output_bytes)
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
        zip,
        summary: text,
        preview_names,
        previews: summary.previews.into_iter().map(|(_, png)| png).collect(),
    })
}

/// Legacy alias: views from PLY bytes with default appearance/point
/// size. New code uses [`views_any`] (every hub format).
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
    views_any(
        bytes, label, base_name, units, views, format, section, size, dimensions, reduce, "color",
        "auto", "", progress,
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use scanforge_core::HubCounts;

    #[test]
    fn json_escaping_is_proper() {
        assert_eq!(
            json_escape("a\"b\\c\nd\te\u{1}"),
            "a\\\"b\\\\c\\nd\\te\\u0001"
        );
        assert_eq!(json_string("x"), "\"x\"");
        assert_eq!(json_opt_string(None), "null");
        assert_eq!(
            json_string_array(&["a\"b".to_string(), "c".to_string()]),
            "[\"a\\\"b\",\"c\"]"
        );
    }

    #[test]
    fn metadata_and_summary_json_carry_hub_fields() {
        let info = Metadata {
            format: "OBJ".to_string(),
            is_mesh: true,
            vertex_count: 4,
            face_count: 4,
            declared_units: Some(Unit::Meter),
            texture_files: vec!["wall \"a\".png".to_string()],
            ..Metadata::default()
        };
        let json = metadata_json(&info);
        assert!(json.contains("\"format\":\"OBJ\""), "{json}");
        assert!(json.contains("\"declared_units\":\"m\""), "{json}");
        assert!(
            json.contains("\"declared_units_name\":\"meters\""),
            "{json}"
        );
        assert!(json.contains("\"is_mesh\":true"), "{json}");
        assert!(json.contains("wall \\\"a\\\".png"), "{json}");
        assert!(json.contains("\"description\":\"mesh"), "{json}");

        let summary = HubBytesSummary {
            folder: "house_scanforge".to_string(),
            report: "scanforge-report.txt".to_string(),
            files: vec!["house.dxf".to_string(), "house.e57".to_string()],
            summary: HubCounts {
                vertices_in: 4,
                notes: vec!["a note".to_string()],
                not_convertible: vec!["DXF: normals".to_string()],
                ..HubCounts::default()
            },
            metadata: info,
            destination: Some(Destination::AutoCad),
            formats: vec![
                scanforge_core::OutFormat::Dxf,
                scanforge_core::OutFormat::E57,
            ],
            dxf_summary: None,
        };
        let json = hub_summary_json(&summary);
        assert!(json.contains("\"destination\":\"autocad\""), "{json}");
        assert!(json.contains("\"formats\":[\"dxf\",\"e57\"]"), "{json}");
        assert!(
            json.contains("\"files\":[\"house.dxf\",\"house.e57\"]"),
            "{json}"
        );
        assert!(json.contains("\"metadata_description\":\"mesh"), "{json}");
        assert!(
            json.contains("\"not_convertible\":[\"DXF: normals\"]"),
            "{json}"
        );
        assert!(json.contains("\"notes\":[\"a note\"]"), "{json}");
    }
}
