//! Job folders and reports (ScanForge 1.0, Wade's locked item #1).
//!
//! Every conversion and every views run produces a job folder —
//! always, even for a single output file — containing every
//! destination file plus `scanforge-report.txt`:
//!
//! * convert: `<name>_scanforge/` with `<name>.dxf`, the texture
//!   image when the PLY declares one, and the report.
//! * views: `<name>_views/` with the view PNG/DXF files and the
//!   report.
//!
//! The report names what was converted, the units, the counts, and
//! anything not convertible with the reason. The web version
//! downloads the same folder as one ZIP.

use std::path::{Path, PathBuf};

use crate::convert::{
    convert_bytes, convert_file, inspect_bytes, thousands, ConvertOptions, ProgressSink, Summary,
};
use crate::error::{output_io_error, Result};
use crate::views::{
    generate_views_bytes, generate_views_file, ViewOutput, ViewsOptions, ViewsSummary,
};

/// Report file name inside every job folder.
pub const REPORT_NAME: &str = "scanforge-report.txt";

/// Outcome of a file conversion job.
#[derive(Debug, Clone)]
pub struct JobSummary {
    /// Job folder created (`<name>_scanforge/`).
    pub folder: PathBuf,
    /// DXF file inside the folder.
    pub dxf: PathBuf,
    /// Report file inside the folder.
    pub report: PathBuf,
    /// Texture image copied into the folder, if any.
    pub texture_copied: Option<PathBuf>,
    /// Conversion summary.
    pub summary: Summary,
}

/// Base name for job folders/files from an input path or label.
pub fn base_name(input: &Path) -> String {
    input
        .file_stem()
        .map(|s| s.to_string_lossy().into_owned())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "scanforge".to_string())
}

/// Job folder path for a conversion: `<root>/<name>_scanforge`.
/// `root` defaults to the input's folder.
pub fn convert_job_folder(input: &Path, root: Option<&Path>) -> PathBuf {
    let root = root.map(|p| p.to_path_buf()).unwrap_or_else(|| {
        input
            .parent()
            .map(|p| p.to_path_buf())
            .unwrap_or_else(|| PathBuf::from("."))
    });
    root.join(format!("{}_scanforge", base_name(input)))
}

/// Job folder path for views: `<root>/<name>_views`.
pub fn views_job_folder(input: &Path, root: Option<&Path>) -> PathBuf {
    let root = root.map(|p| p.to_path_buf()).unwrap_or_else(|| {
        input
            .parent()
            .map(|p| p.to_path_buf())
            .unwrap_or_else(|| PathBuf::from("."))
    });
    root.join(format!("{}_views", base_name(input)))
}

/// Build the conversion report text.
pub fn convert_report(
    input_label: &str,
    options: &ConvertOptions,
    summary: &Summary,
    texture_note: Option<&str>,
) -> String {
    let mut out = String::new();
    out += &format!("ScanForge {} conversion report\n", crate::VERSION);
    out += &format!("Input: {input_label}\n");
    out += &format!(
        "Mode: {}\n",
        match summary.mode_used {
            crate::Mode::Mesh => "mesh",
            crate::Mode::Point => "point cloud",
            crate::Mode::Auto => "auto",
        }
    );
    out += &format!(
        "Units: {} -> {} (scale {})\n",
        options.units.source.name(),
        options.units.target.name(),
        crate::dxf::format_coord(options.units.scale_factor())
    );
    out += &format!(
        "Vertices in: {}\nFaces in: {}\nEntities out: {}\nPoints out: {}\nFaces out: {}\nEdges out: {}\nDXF bytes: {}\n",
        thousands(summary.vertices_in),
        thousands(summary.faces_in),
        thousands(summary.entities_out),
        thousands(summary.points_out),
        thousands(summary.faces_out),
        thousands(summary.edges_out),
        thousands(summary.output_bytes)
    );
    if summary.resumed {
        out += "Resumed from checkpoint.\n";
    }
    out += "\nConverted:\n";
    out += "- geometry (coordinates scaled/labeled per units above)\n";
    for item in &summary.converted {
        out += &format!("- {item}\n");
    }
    if let Some(note) = texture_note {
        out += &format!("- {note}\n");
    }
    if !summary.header_comments.is_empty() {
        out += "\nHeader metadata:\n";
        for comment in &summary.header_comments {
            out += &format!("- {comment}\n");
        }
    }
    let not_carried: Vec<&String> = summary
        .notes
        .iter()
        .filter(|n| n.starts_with("Not carried"))
        .collect();
    out += "\nNot convertible:\n";
    if not_carried.is_empty() {
        out += "- nothing; everything in the PLY that DXF can carry was converted\n";
    } else {
        for note in not_carried {
            out += &format!("- {}\n", note.trim_start_matches("Not carried into DXF: "));
        }
    }
    let other_notes: Vec<&String> = summary
        .notes
        .iter()
        .filter(|n| !n.starts_with("Not carried"))
        .collect();
    if !other_notes.is_empty() {
        out += "\nNotes:\n";
        for note in other_notes {
            out += &format!("- {note}\n");
        }
    }
    out
}

/// Build the views report text.
pub fn views_report(
    input_label: &str,
    options: &ViewsOptions,
    summary: &ViewsSummary,
    files: &[String],
) -> String {
    let mut out = String::new();
    out += &format!("ScanForge {} views report\n", crate::VERSION);
    out += &format!("Input: {input_label}\n");
    // Units actually rendered with: explicit choice, or the file's
    // declared units resolved by the views engine — not necessarily
    // options.units (declared-units runs carry a placeholder there).
    let _ = options;
    out += &format!(
        "Units: {} -> {}\n",
        summary.units_used.source.name(),
        summary.units_used.target.name()
    );
    out += &format!(
        "Vertices in: {}\nFaces in: {}\nVertices used: {}\nFaces used: {}\nDimensions: {}\n",
        thousands(summary.vertices_in),
        thousands(summary.faces_in),
        thousands(summary.vertices_used),
        thousands(summary.faces_used),
        summary.dimensions_line(summary.units_used)
    );
    out += "\nFiles:\n";
    for file in files {
        out += &format!("- {file}\n");
    }
    out += &format!("- {REPORT_NAME}\n");
    if !summary.notes.is_empty() {
        out += "\nNotes:\n";
        for note in &summary.notes {
            out += &format!("- {note}\n");
        }
    }
    out
}

/// Convert a PLY file into its job folder (`<name>_scanforge/`),
/// copying the declared texture image in when present beside the
/// input, and writing `scanforge-report.txt`. `root` is the output
/// root (`-o`): the folder under which the job folder is created;
/// default is beside the input.
pub fn convert_job_file(
    input: &Path,
    root: Option<&Path>,
    options: &ConvertOptions,
    sink: &mut dyn ProgressSink,
) -> Result<JobSummary> {
    let folder = convert_job_folder(input, root);
    std::fs::create_dir_all(&folder)
        .map_err(|e| output_io_error(&format!("job folder \"{}\"", folder.display()), &e))?;
    let dxf = folder.join(format!("{}.dxf", base_name(input)));
    let summary = convert_file(input, &dxf, options, sink)?;

    // Copy the declared texture image (basename only — the header
    // value is untrusted and must not escape the input folder).
    let mut texture_copied = None;
    let mut texture_note = None;
    if let Some(texture) = &summary.texture_file {
        let base = texture
            .rsplit(['/', '\\'])
            .next()
            .unwrap_or(texture.as_str())
            .to_string();
        let source = input
            .parent()
            .map(|p| p.join(&base))
            .unwrap_or_else(|| PathBuf::from(&base));
        if source.is_file() {
            let dest = folder.join(&base);
            match std::fs::copy(&source, &dest) {
                Ok(_) => {
                    texture_note = Some(format!("texture image {base} copied into the job folder"));
                    texture_copied = Some(dest);
                }
                Err(e) => {
                    texture_note = Some(format!(
                        "texture image {base} could not be copied ({e}); \
                         the MATERIAL references it by name"
                    ));
                }
            }
        } else {
            texture_note = Some(format!(
                "texture image {base} was declared in the PLY header but not \
                 found beside the input; the MATERIAL references it by name"
            ));
        }
    }

    let report_text = convert_report(
        &input.display().to_string(),
        options,
        &summary,
        texture_note.as_deref(),
    );
    let report = folder.join(REPORT_NAME);
    write_atomic_text(&report, &report_text)?;
    Ok(JobSummary {
        folder,
        dxf,
        report,
        texture_copied,
        summary,
    })
}

/// Convert PLY bytes into a job-folder ZIP (web version): DXF +
/// report under `<name>_scanforge/`. The texture image cannot be
/// copied (the browser only has the PLY bytes); the report says so.
pub fn convert_job_bytes(
    bytes: &[u8],
    label: &str,
    options: &ConvertOptions,
    sink: &mut dyn ProgressSink,
) -> Result<(Vec<u8>, Summary)> {
    let _ = inspect_bytes(bytes, label)?;
    let (dxf, summary) = convert_bytes(bytes, label, options, sink)?;
    let base = Path::new(label)
        .file_stem()
        .map(|s| s.to_string_lossy().into_owned())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "scanforge".to_string());
    let texture_note = summary.texture_file.as_ref().map(|texture| {
        format!(
            "texture image {texture} declared; the web version cannot copy it \
             (only the PLY file was provided) — keep it beside the DXF"
        )
    });
    let report = convert_report(label, options, &summary, texture_note.as_deref());
    let folder = format!("{base}_scanforge");
    let zip = zip_entries(&[
        (format!("{folder}/{base}.dxf"), &dxf),
        (format!("{folder}/{REPORT_NAME}"), report.as_bytes()),
    ]);
    Ok((zip, summary))
}

/// Generate views into the views job folder (`<name>_views/`) plus
/// the report. `root` is the output root (`-o`).
pub fn views_job_file(
    input: &Path,
    root: Option<&Path>,
    options: &ViewsOptions,
    sink: &mut dyn ProgressSink,
) -> Result<(PathBuf, ViewsSummary)> {
    let folder = views_job_folder(input, root);
    let summary = generate_views_file(input, &folder, options, sink)?;
    let files: Vec<String> = summary
        .files
        .iter()
        .filter_map(|p| p.file_name().map(|n| n.to_string_lossy().into_owned()))
        .collect();
    let report = views_report(&input.display().to_string(), options, &summary, &files);
    write_atomic_text(&folder.join(REPORT_NAME), &report)?;
    Ok((folder, summary))
}

/// Generate views from bytes as a job-folder ZIP (web version).
pub fn views_job_bytes(
    bytes: &[u8],
    label: &str,
    base_name: &str,
    options: &ViewsOptions,
    sink: &mut dyn ProgressSink,
) -> Result<(Vec<u8>, ViewsSummary)> {
    let (outputs, summary) = generate_views_bytes(bytes, label, base_name, options, sink)?;
    let folder = format!("{base_name}_views");
    let mut files = Vec::new();
    let mut entries: Vec<(String, Vec<u8>)> = Vec::new();
    for output in &outputs {
        collect_view_entries(&folder, output, &mut files, &mut entries);
    }
    let report = views_report(label, options, &summary, &files);
    entries.push((format!("{folder}/{REPORT_NAME}"), report.into_bytes()));
    let refs: Vec<(String, &[u8])> = entries
        .iter()
        .map(|(name, data)| (name.clone(), data.as_slice()))
        .collect();
    Ok((zip_entries(&refs), summary))
}

fn collect_view_entries(
    folder: &str,
    output: &ViewOutput,
    files: &mut Vec<String>,
    entries: &mut Vec<(String, Vec<u8>)>,
) {
    if let Some(png) = &output.png {
        files.push(format!("{}.png", output.stem));
        entries.push((format!("{folder}/{}.png", output.stem), png.clone()));
    }
    if let Some(dxf) = &output.dxf {
        files.push(format!("{}.dxf", output.stem));
        entries.push((format!("{folder}/{}.dxf", output.stem), dxf.clone()));
    }
}

fn write_atomic_text(path: &Path, text: &str) -> Result<()> {
    let temp = path.with_extension("txt.partial");
    std::fs::write(&temp, text)
        .map_err(|e| output_io_error(&format!("report file \"{}\"", temp.display()), &e))?;
    if path.exists() {
        let _ = std::fs::remove_file(path);
    }
    std::fs::rename(&temp, path)
        .map_err(|e| output_io_error(&format!("report file \"{}\"", path.display()), &e))
}

/// Minimal stored (uncompressed) ZIP writer, same construction as
/// the views bundle: local headers + central directory, CRC-32.
pub fn zip_entries(entries: &[(String, &[u8])]) -> Vec<u8> {
    let mut zip = Vec::new();
    let mut central = Vec::new();
    for (name, data) in entries {
        let offset = zip.len() as u32;
        let crc = crate::image::crc32(data);
        zip.extend_from_slice(&0x0403_4B50u32.to_le_bytes());
        zip.extend_from_slice(&20u16.to_le_bytes());
        zip.extend_from_slice(&0u16.to_le_bytes());
        zip.extend_from_slice(&0u16.to_le_bytes());
        zip.extend_from_slice(&0u16.to_le_bytes());
        zip.extend_from_slice(&0x21u16.to_le_bytes());
        zip.extend_from_slice(&crc.to_le_bytes());
        zip.extend_from_slice(&(data.len() as u32).to_le_bytes());
        zip.extend_from_slice(&(data.len() as u32).to_le_bytes());
        zip.extend_from_slice(&(name.len() as u16).to_le_bytes());
        zip.extend_from_slice(&0u16.to_le_bytes());
        zip.extend_from_slice(name.as_bytes());
        zip.extend_from_slice(data);

        central.extend_from_slice(&0x0201_4B50u32.to_le_bytes());
        central.extend_from_slice(&20u16.to_le_bytes());
        central.extend_from_slice(&20u16.to_le_bytes());
        central.extend_from_slice(&0u16.to_le_bytes());
        central.extend_from_slice(&0u16.to_le_bytes());
        central.extend_from_slice(&0u16.to_le_bytes());
        central.extend_from_slice(&0u16.to_le_bytes());
        central.extend_from_slice(&0x21u16.to_le_bytes());
        central.extend_from_slice(&crc.to_le_bytes());
        central.extend_from_slice(&(data.len() as u32).to_le_bytes());
        central.extend_from_slice(&(data.len() as u32).to_le_bytes());
        central.extend_from_slice(&(name.len() as u16).to_le_bytes());
        central.extend_from_slice(&0u16.to_le_bytes());
        central.extend_from_slice(&0u16.to_le_bytes());
        central.extend_from_slice(&0u16.to_le_bytes());
        central.extend_from_slice(&0u16.to_le_bytes());
        central.extend_from_slice(&0u32.to_le_bytes());
        central.extend_from_slice(&offset.to_le_bytes());
        central.extend_from_slice(name.as_bytes());
    }
    let central_offset = zip.len() as u32;
    let central_size = central.len() as u32;
    zip.extend_from_slice(&central);
    zip.extend_from_slice(&0x0605_4B50u32.to_le_bytes());
    zip.extend_from_slice(&0u16.to_le_bytes());
    zip.extend_from_slice(&0u16.to_le_bytes());
    zip.extend_from_slice(&(entries.len() as u16).to_le_bytes());
    zip.extend_from_slice(&(entries.len() as u16).to_le_bytes());
    zip.extend_from_slice(&central_size.to_le_bytes());
    zip.extend_from_slice(&central_offset.to_le_bytes());
    zip.extend_from_slice(&0u16.to_le_bytes());
    zip
}
