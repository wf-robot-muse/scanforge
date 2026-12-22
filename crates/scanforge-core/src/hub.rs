//! Stage B conversion hub: destination packages and format matrix.
//!
//! Locked scope (Wade): sources Metashape/Geomagic/Blender/ZBrush;
//! destinations AutoCAD, ReCap, and 3ds Max only. Inputs PLY,
//! OBJ+MTL+textures, E57, LAS (LAZ honestly refused); outputs DXF,
//! OBJ+MTL+textures, GLB, E57, LAS. Every job produces a
//! `<name>_scanforge/` folder (ZIP on the web) with maximum data
//! retention: format files, texture/attribute sidecars, and
//! `scanforge-report.txt` naming what converted and what could not,
//! per format, with reasons.
//!
//! Packages: AutoCAD = DXF + E57 + texture sidecar; ReCap = E57 +
//! LAS; 3ds Max = GLB + OBJ. Explicit formats override the package;
//! neither destination nor formats = DXF only (legacy behavior).
//! A PLY input with DXF in the formats keeps the streaming,
//! resumable PLY -> DXF path; other formats convert through the
//! in-memory [`Scene`](crate::model::Scene).

use std::path::{Path, PathBuf};

use crate::convert::{
    convert_bytes, convert_file, thousands, ConvertOptions, Mode, Progress, ProgressSink, Reduce,
    Stage, Summary,
};
use crate::error::{output_io_error, ErrorKind, PlyError, Result};
use crate::inspect::{
    inspect_any_bytes, inspect_any_file, load_scene_bytes, load_scene_file, InputFormat, Metadata,
};
use crate::job::{base_name, zip_entries, REPORT_NAME};
use crate::model::{basename, scalar_union, Scene};
use crate::units::Units;

/// A locked destination application.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Destination {
    /// Autodesk AutoCAD.
    AutoCad,
    /// Autodesk ReCap.
    ReCap,
    /// Autodesk 3ds Max.
    Max3ds,
}

impl Destination {
    /// Parse `autocad`, `recap`, `3dsmax` (also `3ds-max`, `max`).
    pub fn parse(text: &str) -> Result<Destination> {
        match text.trim().to_ascii_lowercase().as_str() {
            "autocad" | "auto-cad" | "cad" => Ok(Destination::AutoCad),
            "recap" | "re-cap" => Ok(Destination::ReCap),
            "3dsmax" | "3ds-max" | "3ds_max" | "max" => Ok(Destination::Max3ds),
            other => Err(PlyError::invalid_option(format!(
                "Unknown destination \"{other}\". ScanForge packages for: \
                 autocad (DXF + E57 + texture), recap (E57 + LAS), and 3dsmax \
                 (GLB + OBJ). Or name explicit formats with --format dxf,obj,glb,e57,las."
            ))),
        }
    }

    /// Canonical name (`autocad` / `recap` / `3dsmax`).
    pub fn name(self) -> &'static str {
        match self {
            Destination::AutoCad => "autocad",
            Destination::ReCap => "recap",
            Destination::Max3ds => "3dsmax",
        }
    }

    /// Display label (`AutoCAD` / `ReCap` / `3ds Max`).
    pub fn label(self) -> &'static str {
        match self {
            Destination::AutoCad => "AutoCAD",
            Destination::ReCap => "ReCap",
            Destination::Max3ds => "3ds Max",
        }
    }

    /// Formats in this destination's package.
    pub fn package_formats(self) -> Vec<OutFormat> {
        package_formats(self)
    }
}

/// Formats in a destination package. AutoCAD also gets the texture
/// image as a sidecar file when the source declares one.
pub fn package_formats(destination: Destination) -> Vec<OutFormat> {
    match destination {
        Destination::AutoCad => vec![OutFormat::Dxf, OutFormat::E57],
        Destination::ReCap => vec![OutFormat::E57, OutFormat::Las],
        Destination::Max3ds => vec![OutFormat::Glb, OutFormat::Obj],
    }
}

/// One hub output format.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OutFormat {
    /// AutoCAD DXF.
    Dxf,
    /// Wavefront OBJ (+MTL+texture sidecars).
    Obj,
    /// Binary glTF.
    Glb,
    /// ASTM E57.
    E57,
    /// ASPRS LAS.
    Las,
}

impl OutFormat {
    /// Parse one format name (`dxf`, `obj`, `glb`, `e57`, `las`).
    pub fn parse(text: &str) -> Result<OutFormat> {
        match text.trim().to_ascii_lowercase().as_str() {
            "dxf" => Ok(OutFormat::Dxf),
            "obj" => Ok(OutFormat::Obj),
            "glb" | "gltf" => Ok(OutFormat::Glb),
            "e57" => Ok(OutFormat::E57),
            "las" => Ok(OutFormat::Las),
            other => Err(PlyError::invalid_option(format!(
                "Unknown output format \"{other}\". ScanForge writes: dxf, obj, \
                 glb, e57, las (comma-separated, e.g. --format dxf,e57)."
            ))),
        }
    }

    /// Canonical name (`dxf`, `obj`, ...).
    pub fn name(self) -> &'static str {
        match self {
            OutFormat::Dxf => "dxf",
            OutFormat::Obj => "obj",
            OutFormat::Glb => "glb",
            OutFormat::E57 => "e57",
            OutFormat::Las => "las",
        }
    }

    /// File extension (same as the name).
    pub fn extension(self) -> &'static str {
        self.name()
    }

    /// Display label (`DXF`, `OBJ`, ...).
    pub fn label(self) -> &'static str {
        match self {
            OutFormat::Dxf => "DXF",
            OutFormat::Obj => "OBJ",
            OutFormat::Glb => "GLB",
            OutFormat::E57 => "E57",
            OutFormat::Las => "LAS",
        }
    }
}

/// Parse a comma-separated format list (`"dxf,obj,glb,e57,las"`),
/// deduplicated in first-appearance order.
pub fn parse_formats(text: &str) -> Result<Vec<OutFormat>> {
    let mut formats: Vec<OutFormat> = Vec::new();
    for part in text.split(',') {
        let part = part.trim();
        if part.is_empty() {
            continue;
        }
        let format = OutFormat::parse(part)?;
        if !formats.contains(&format) {
            formats.push(format);
        }
    }
    if formats.is_empty() {
        return Err(PlyError::invalid_option(
            "No output formats named. Use --format dxf,obj,glb,e57,las (any \
             comma-separated subset), or a destination package: --destination \
             autocad, recap, or 3dsmax."
                .to_string(),
        ));
    }
    Ok(formats)
}

/// Hub conversion options. `formats` empty + `destination` None =
/// DXF only (legacy); destination set = its package; explicit
/// formats override the package.
#[derive(Debug, Clone)]
pub struct HubOptions {
    /// Destination package, if chosen.
    pub destination: Option<Destination>,
    /// Explicit formats (override the destination package).
    pub formats: Vec<OutFormat>,
    /// Mode/units/reduce/restart, shared with the DXF engine.
    pub convert: ConvertOptions,
}

impl HubOptions {
    /// DXF-only legacy options wrapping `convert`.
    pub fn new(convert: ConvertOptions) -> HubOptions {
        HubOptions {
            destination: None,
            formats: Vec::new(),
            convert,
        }
    }

    /// The formats that will actually be written.
    pub fn resolved_formats(&self) -> Vec<OutFormat> {
        if !self.formats.is_empty() {
            let mut formats: Vec<OutFormat> = Vec::new();
            for format in &self.formats {
                if !formats.contains(format) {
                    formats.push(*format);
                }
            }
            formats
        } else if let Some(destination) = self.destination {
            package_formats(destination)
        } else {
            vec![OutFormat::Dxf]
        }
    }
}

/// Counts for a hub conversion (the DXF engine's own
/// [`Summary`] is carried separately when DXF was produced).
#[derive(Debug, Clone, Default)]
pub struct HubCounts {
    /// Vertices/points in the input.
    pub vertices_in: u64,
    /// Faces in the input.
    pub faces_in: u64,
    /// Vertices written (after any reduction).
    pub vertices_out: u64,
    /// Points written to point formats / DXF point entities.
    pub points_out: u64,
    /// Faces written to mesh formats / DXF.
    pub faces_out: u64,
    /// DXF entities written (0 when no DXF output).
    pub entities_out: u64,
    /// Total bytes of data files written (excluding the report).
    pub output_bytes: u64,
    /// What was converted, per format.
    pub converted: Vec<String>,
    /// What could not be converted, per format, with reasons.
    pub not_convertible: Vec<String>,
    /// Honest-limit and outcome notes.
    pub notes: Vec<String>,
}

/// Outcome of a hub file conversion.
#[derive(Debug, Clone)]
pub struct HubSummary {
    /// Job folder created (`<name>_scanforge/`).
    pub folder: PathBuf,
    /// Report file inside the folder.
    pub report: PathBuf,
    /// Every file in the job folder, report included, in write order.
    pub files: Vec<PathBuf>,
    /// Conversion counts and converted/not-convertible lists.
    pub summary: HubCounts,
    /// Input metadata inventory.
    pub metadata: Metadata,
    /// Destination package chosen, if any.
    pub destination: Option<Destination>,
    /// Formats actually written.
    pub formats: Vec<OutFormat>,
    /// The DXF engine summary, when DXF was produced.
    pub dxf_summary: Option<Summary>,
}

/// Outcome of a hub bytes conversion (web ZIP). Folder/files are
/// names inside the ZIP, since there is no filesystem folder.
#[derive(Debug, Clone)]
pub struct HubBytesSummary {
    /// Folder name inside the ZIP (`<name>_scanforge`).
    pub folder: String,
    /// Report file name inside the folder (`scanforge-report.txt`).
    pub report: String,
    /// Every file name inside the folder, report included.
    pub files: Vec<String>,
    /// Conversion counts and converted/not-convertible lists.
    pub summary: HubCounts,
    /// Input metadata inventory.
    pub metadata: Metadata,
    /// Destination package chosen, if any.
    pub destination: Option<Destination>,
    /// Formats actually written.
    pub formats: Vec<OutFormat>,
    /// The DXF engine summary, when DXF was produced.
    pub dxf_summary: Option<Summary>,
}

/// Convert an input file into its job folder with the hub package/
/// formats, sidecars, and report. `root` is the output root under
/// which `<name>_scanforge/` is created (default: beside the input).
pub fn convert_hub_file(
    input: &Path,
    root: Option<&Path>,
    options: &HubOptions,
    sink: &mut dyn ProgressSink,
) -> Result<HubSummary> {
    let label = input.display().to_string();
    let format = detect_file_format(input, &label)?;
    let formats = options.resolved_formats();
    let scene_needed = format != InputFormat::Ply || formats != [OutFormat::Dxf];
    let (metadata, scene) = if format == InputFormat::Ply {
        let metadata = inspect_any_file(input)?;
        let scene = if scene_needed {
            Some(load_scene_file(input)?)
        } else {
            None
        };
        (metadata, scene)
    } else {
        let scene = load_scene_file(input)?;
        let metadata = Metadata::from_scene(&scene);
        (metadata, Some(scene))
    };
    validate_hub(&metadata, options, &label)?;

    let folder = crate::job::convert_job_folder(input, root);
    std::fs::create_dir_all(&folder)
        .map_err(|e| output_io_error(&format!("job folder \"{}\"", folder.display()), &e))?;
    let base = base_name(input);

    // PLY + DXF keeps the streaming, resumable engine.
    let mut dxf_done: Option<(Option<Vec<u8>>, Summary)> = None;
    if format == InputFormat::Ply && formats.contains(&OutFormat::Dxf) {
        let dxf_path = folder.join(format!("{base}.dxf"));
        let summary = convert_file(input, &dxf_path, &options.convert, sink)?;
        dxf_done = Some((None, summary));
    }

    let input_dir = input.parent().map(|p| p.to_path_buf());
    let produced = produce(
        &label,
        &base,
        &metadata,
        options,
        &formats,
        scene,
        dxf_done,
        input_dir.as_deref(),
        sink,
    )?;

    let mut files: Vec<PathBuf> = Vec::new();
    for name in &produced.file_names {
        files.push(folder.join(name));
    }
    for (name, data) in &produced.entries {
        let path = folder.join(name);
        write_file(&path, data)?;
    }
    let report_text = hub_report(
        &label,
        options,
        &metadata,
        &produced.counts,
        &produced.file_names,
    );
    let report = folder.join(REPORT_NAME);
    write_file(&report, report_text.as_bytes())?;
    files.push(report.clone());
    Ok(HubSummary {
        folder,
        report,
        files,
        summary: produced.counts,
        metadata,
        destination: options.destination,
        formats,
        dxf_summary: produced.dxf_summary,
    })
}

/// Convert input bytes into a job-folder ZIP (web version). The
/// returned summary's folder/files are names inside the ZIP.
pub fn convert_hub_bytes(
    bytes: &[u8],
    label: &str,
    options: &HubOptions,
    sink: &mut dyn ProgressSink,
) -> Result<(Vec<u8>, HubBytesSummary)> {
    let format = InputFormat::detect(label, bytes).ok_or_else(|| {
        PlyError::unsupported_input(format!(
            "{label} is not a format ScanForge converts. Supported inputs: PLY, \
             OBJ+MTL, E57, LAS, and GLB."
        ))
    })?;
    let formats = options.resolved_formats();
    let scene_needed = format != InputFormat::Ply || formats != [OutFormat::Dxf];
    let (metadata, scene) = if format == InputFormat::Ply {
        let metadata = inspect_any_bytes(bytes, label)?;
        let scene = if scene_needed {
            Some(load_scene_bytes(bytes, label)?)
        } else {
            None
        };
        (metadata, scene)
    } else {
        let scene = load_scene_bytes(bytes, label)?;
        let metadata = Metadata::from_scene(&scene);
        (metadata, Some(scene))
    };
    validate_hub(&metadata, options, label)?;
    let base = Path::new(label)
        .file_stem()
        .map(|s| s.to_string_lossy().into_owned())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "scanforge".to_string());
    let base = basename(&base);

    let mut dxf_done: Option<(Option<Vec<u8>>, Summary)> = None;
    if format == InputFormat::Ply && formats.contains(&OutFormat::Dxf) {
        let (dxf, summary) = convert_bytes(bytes, label, &options.convert, sink)?;
        dxf_done = Some((Some(dxf), summary));
    }
    let produced = produce(
        label, &base, &metadata, options, &formats, scene, dxf_done, None, sink,
    )?;
    let report_text = hub_report(
        label,
        options,
        &metadata,
        &produced.counts,
        &produced.file_names,
    );
    let folder = format!("{base}_scanforge");
    let mut entries: Vec<(String, Vec<u8>)> = produced
        .entries
        .into_iter()
        .map(|(name, data)| (format!("{folder}/{name}"), data))
        .collect();
    entries.push((format!("{folder}/{REPORT_NAME}"), report_text.into_bytes()));
    let refs: Vec<(String, &[u8])> = entries
        .iter()
        .map(|(name, data)| (name.clone(), data.as_slice()))
        .collect();
    let zip = zip_entries(&refs);
    let mut files = produced.file_names;
    files.push(REPORT_NAME.to_string());
    Ok((
        zip,
        HubBytesSummary {
            folder,
            report: REPORT_NAME.to_string(),
            files,
            summary: produced.counts,
            metadata,
            destination: options.destination,
            formats,
            dxf_summary: produced.dxf_summary,
        },
    ))
}

fn detect_file_format(input: &Path, label: &str) -> Result<InputFormat> {
    if let Some(format) = InputFormat::from_label(label) {
        return Ok(format);
    }
    // Unknown extension: sniff magic bytes.
    let mut file = std::fs::File::open(input)
        .map_err(|e| crate::error::input_io_error(&format!("\"{label}\""), &e))?;
    use std::io::Read;
    let mut head = [0u8; 16];
    let read = file.read(&mut head).unwrap_or(0);
    InputFormat::from_magic(&head[..read]).ok_or_else(|| {
        PlyError::unsupported_input(format!(
            "{label} is not a format ScanForge converts. Supported inputs: PLY \
             (.ply), OBJ+MTL (.obj), E57 (.e57), LAS (.las), and GLB (.glb) — \
             export one of those from Metashape, Geomagic, Blender, or ZBrush."
        ))
    })
}

/// Mode/reduce validation shared by every hub path (same contract
/// as the DXF engine's plan step).
fn validate_hub(metadata: &Metadata, options: &HubOptions, label: &str) -> Result<()> {
    match options.convert.mode {
        Mode::Mesh if !metadata.is_mesh => {
            return Err(PlyError::new(
                ErrorKind::ModeMismatch,
                format!(
                    "{label} is a point cloud ({} vertices, no faces), but --mode \
                     mesh was requested. There are no faces to write as a mesh. \
                     Use --mode point, or --mode auto (the default).",
                    thousands(metadata.vertex_count)
                ),
            ));
        }
        Mode::Point if metadata.is_mesh => {
            return Err(PlyError::new(
                ErrorKind::ModeMismatch,
                format!(
                    "{label} is a mesh ({} vertices, {} faces), but --mode point \
                     was requested. Converting it as points would silently \
                     discard all {} faces, so ScanForge refuses. Use --mode \
                     mesh, or --mode auto (the default).",
                    thousands(metadata.vertex_count),
                    thousands(metadata.face_count),
                    thousands(metadata.face_count)
                ),
            ));
        }
        _ => {}
    }
    if metadata.vertex_count == 0 {
        return Err(PlyError::invalid_input(format!(
            "{label} contains no vertices/points. There is no geometry to convert."
        )));
    }
    if let Some(reduce) = options.convert.reduce {
        if !matches!(reduce, Reduce::Percent(p) if p >= 100.0) {
            let total = if metadata.is_mesh {
                metadata.face_count
            } else {
                metadata.vertex_count
            };
            let target = reduce.target_for(total);
            if target >= total {
                let what = if metadata.is_mesh { "faces" } else { "points" };
                return Err(PlyError::new(
                    ErrorKind::ReduceTargetTooLarge,
                    format!(
                        "--reduce {} asks for {} {what}, but {label} only has {} \
                         {what} — there is nothing to reduce. Give a smaller \
                         target, use a percentage (e.g. -r 25%), or drop \
                         --reduce to convert everything.",
                        reduce.describe(),
                        thousands(target),
                        thousands(total)
                    ),
                ));
            }
        }
    }
    Ok(())
}

struct Produced {
    /// (file name, bytes) to write; a streamed DXF is already on
    /// disk and appears only in `file_names`.
    entries: Vec<(String, Vec<u8>)>,
    /// Data file names in order (report excluded; caller appends).
    file_names: Vec<String>,
    counts: HubCounts,
    dxf_summary: Option<Summary>,
}

#[allow(clippy::too_many_arguments)]
fn produce(
    label: &str,
    base: &str,
    metadata: &Metadata,
    options: &HubOptions,
    formats: &[OutFormat],
    scene: Option<Scene>,
    dxf_done: Option<(Option<Vec<u8>>, Summary)>,
    input_dir: Option<&Path>,
    sink: &mut dyn ProgressSink,
) -> Result<Produced> {
    let mut counts = HubCounts {
        vertices_in: metadata.vertex_count,
        faces_in: metadata.face_count,
        ..HubCounts::default()
    };
    let mut entries: Vec<(String, Vec<u8>)> = Vec::new();
    let mut file_names: Vec<String> = Vec::new();

    // Prepare the scene: reduce, then scale to the target unit.
    let mut scene = scene;
    if let Some(scene) = &mut scene {
        for note in &scene.notes {
            push_unique(&mut counts.notes, note.clone());
        }
        if let Some(reduce) = options.convert.reduce {
            if !matches!(reduce, Reduce::Percent(p) if p >= 100.0) {
                let note = reduce_scene(scene, reduce);
                push_unique(&mut counts.notes, note);
            }
        }
        let scale = options.convert.units.scale_factor();
        scene.scale_in_place(scale);
        scene.declared_units = Some(options.convert.units.target);
        counts.vertices_out = scene.vertices.len() as u64;
        counts.faces_out = scene.faces.len() as u64;
        counts.points_out = scene.vertices.len() as u64;
    }
    if metadata.crs.is_some() && !options.convert.units.is_label_only() {
        push_unique(
            &mut counts.notes,
            format!(
                "georeferenced coordinates were scaled {} -> {} as requested and \
                 the CRS string ({}) was retained unchanged; verify the CRS \
                 linear unit matches the target unit before relying on absolute \
                 positions",
                options.convert.units.source.name(),
                options.convert.units.target.name(),
                metadata.crs.as_deref().unwrap_or("")
            ),
        );
    }
    if options.convert.units.target != crate::units::Unit::Meter
        && formats
            .iter()
            .any(|f| matches!(f, OutFormat::E57 | OutFormat::Glb | OutFormat::Las))
    {
        push_unique(
            &mut counts.notes,
            format!(
                "E57, GLB, and LAS conventionally store meters; these files \
                 store {} as requested and declare it in their metadata \
                 (E57 description, GLB extras, LAS GeoKey) — readers that \
                 assume meters will misread the size",
                options.convert.units.target.name()
            ),
        );
    }
    if metadata.lights > 0 || metadata.cameras > 0 {
        push_unique(
            &mut counts.not_convertible,
            format!(
                "lighting/cameras: {} light(s) and {} camera(s) in the source \
                 are counted in the metadata but no hub format conversion \
                 carries them",
                metadata.lights, metadata.cameras
            ),
        );
    }

    let mut dxf_summary: Option<Summary> = None;
    let total_formats = formats.len() as u64;
    for (index, format) in formats.iter().enumerate() {
        if sink.cancelled() {
            return Err(PlyError::new(
                ErrorKind::Cancelled,
                "Conversion cancelled. Any DXF checkpoint is kept, so re-running \
                 resumes the DXF; other formats restart."
                    .to_string(),
            ));
        }
        sink.progress(&Progress {
            stage: if metadata.is_mesh {
                Stage::WritingMesh
            } else {
                Stage::WritingPoints
            },
            done: index as u64,
            total: total_formats,
            output_bytes: counts.output_bytes,
            resumed: false,
        });
        match format {
            OutFormat::Dxf => {
                let name = format!("{base}.dxf");
                if let Some((bytes, summary)) = &dxf_done {
                    if let Some(bytes) = bytes {
                        add_entry(
                            &mut counts,
                            &mut entries,
                            &mut file_names,
                            name,
                            bytes.clone(),
                        );
                    } else {
                        counts.output_bytes += summary.output_bytes;
                        if !file_names.contains(&name) {
                            file_names.push(name);
                        }
                    }
                    merge_dxf_summary(&mut counts, summary, scene.is_none());
                    dxf_summary = Some(summary.clone());
                } else if let Some(scene) = &scene {
                    // Non-PLY input: through the proven PLY -> DXF engine.
                    let ply = scene.to_ply_bytes();
                    let dxf_options = ConvertOptions {
                        mode: if scene.is_mesh() {
                            Mode::Mesh
                        } else {
                            Mode::Point
                        },
                        units: Units::label_only(options.convert.units.target),
                        reduce: None,
                        restart: true,
                    };
                    let (dxf, summary) = convert_bytes(&ply, label, &dxf_options, sink)?;
                    add_entry(&mut counts, &mut entries, &mut file_names, name, dxf);
                    merge_dxf_summary(&mut counts, &summary, false);
                    dxf_summary = Some(summary);
                }
                format_limits(&mut counts, metadata, scene.as_ref(), *format);
            }
            OutFormat::Obj => {
                let scene = require_scene(scene.as_ref(), label)?;
                let output = crate::obj::write_obj(scene, base);
                add_entry(
                    &mut counts,
                    &mut entries,
                    &mut file_names,
                    format!("{base}.obj"),
                    output.obj,
                );
                if let (Some(mtl), Some(mtl_name)) = (output.mtl, output.mtl_name) {
                    add_entry(&mut counts, &mut entries, &mut file_names, mtl_name, mtl);
                }
                format_limits(&mut counts, metadata, Some(scene), *format);
            }
            OutFormat::Glb => {
                let scene = require_scene(scene.as_ref(), label)?;
                let (glb, notes) = crate::glb::write_glb(scene);
                for note in notes {
                    push_unique(&mut counts.notes, note);
                }
                add_entry(
                    &mut counts,
                    &mut entries,
                    &mut file_names,
                    format!("{base}.glb"),
                    glb,
                );
                format_limits(&mut counts, metadata, Some(scene), *format);
            }
            OutFormat::E57 => {
                let scene = require_scene(scene.as_ref(), label)?;
                let (e57, notes) = crate::e57::write_e57(scene);
                for note in notes {
                    push_unique(&mut counts.notes, note);
                }
                add_entry(
                    &mut counts,
                    &mut entries,
                    &mut file_names,
                    format!("{base}.e57"),
                    e57,
                );
                format_limits(&mut counts, metadata, Some(scene), *format);
            }
            OutFormat::Las => {
                let scene = require_scene(scene.as_ref(), label)?;
                let (las, notes) = crate::las::write_las(scene, Some(options.convert.units.target));
                for note in notes {
                    push_unique(&mut counts.notes, note);
                }
                add_entry(
                    &mut counts,
                    &mut entries,
                    &mut file_names,
                    format!("{base}.las"),
                    las,
                );
                format_limits(&mut counts, metadata, Some(scene), *format);
            }
        }
    }

    // Texture sidecars: needed by OBJ (MTL reference), DXF
    // (MATERIAL reference), the AutoCAD package, and GLB when the
    // image cannot embed (non-PNG/JPEG).
    let texture_sidecar_needed = formats.contains(&OutFormat::Obj)
        || formats.contains(&OutFormat::Dxf)
        || options.destination == Some(Destination::AutoCad);
    let mut referenced_textures = metadata.texture_files.clone();
    if let Some(scene) = &scene {
        for name in scene.texture_files() {
            if !referenced_textures.contains(&name) {
                referenced_textures.push(name);
            }
        }
    }
    for name in &referenced_textures {
        let embedded_unusable = scene
            .as_ref()
            .and_then(|s| s.textures.iter().find(|t| basename(&t.name) == *name))
            .map(|t| {
                !(t.bytes.starts_with(&[0x89, b'P', b'N', b'G'])
                    || t.bytes.starts_with(&[0xFF, 0xD8]))
            })
            .unwrap_or(false);
        if !texture_sidecar_needed && !(formats.contains(&OutFormat::Glb) && embedded_unusable) {
            continue;
        }
        if file_names.contains(name) {
            continue;
        }
        let bytes = scene
            .as_ref()
            .and_then(|s| s.textures.iter().find(|t| basename(&t.name) == *name))
            .map(|t| t.bytes.clone())
            .or_else(|| {
                input_dir.and_then(|dir| {
                    let path = dir.join(name);
                    if path.is_file() {
                        crate::obj::read_capped_file(&path, &path.display().to_string()).ok()
                    } else {
                        None
                    }
                })
            });
        match bytes {
            Some(data) => {
                add_entry(
                    &mut counts,
                    &mut entries,
                    &mut file_names,
                    name.clone(),
                    data,
                );
                push_unique(
                    &mut counts.converted,
                    format!("texture image {name} copied into the job folder"),
                );
            }
            None => {
                push_unique(
                    &mut counts.notes,
                    if input_dir.is_some() {
                        format!(
                            "texture image {name} was declared but not found beside \
                             the input; outputs reference it by name"
                        )
                    } else {
                        format!(
                            "texture image {name} was declared but its bytes were \
                             not provided (web conversion); outputs reference it \
                             by name — keep it beside the outputs"
                        )
                    },
                );
            }
        }
    }

    // Attributes sidecar CSV for formats that cannot carry
    // classification/intensity/GPS/scalar fields natively.
    if let Some(scene) = &scene {
        let scalars = scalar_union(scene.vertices.iter().map(|v| &v.scalars));
        let has_attributes = scene.has_classification()
            || scene.has_intensity()
            || scene.has_gps()
            || !scalars.is_empty();
        let needs_sidecar = formats.contains(&OutFormat::Obj)
            || formats.contains(&OutFormat::Las)
            || (formats.contains(&OutFormat::Glb) && !scalars.is_empty());
        if has_attributes && needs_sidecar {
            let csv = attributes_csv(scene, &scalars);
            let name = format!("{base}-attributes.csv");
            add_entry(
                &mut counts,
                &mut entries,
                &mut file_names,
                name.clone(),
                csv,
            );
            push_unique(
                &mut counts.converted,
                format!(
                    "per-vertex attributes (classification/intensity/GPS/scalar \
                     fields) written to sidecar {name} for formats that cannot \
                     carry them natively"
                ),
            );
        }
    }

    sink.progress(&Progress {
        stage: Stage::Finalizing,
        done: total_formats,
        total: total_formats,
        output_bytes: counts.output_bytes,
        resumed: false,
    });
    Ok(Produced {
        entries,
        file_names,
        counts,
        dxf_summary,
    })
}

fn add_entry(
    counts: &mut HubCounts,
    entries: &mut Vec<(String, Vec<u8>)>,
    file_names: &mut Vec<String>,
    name: String,
    data: Vec<u8>,
) {
    counts.output_bytes += data.len() as u64;
    if !file_names.contains(&name) {
        file_names.push(name.clone());
    }
    entries.retain(|(existing, _)| *existing != name);
    entries.push((name, data));
}

fn require_scene<'a>(scene: Option<&'a Scene>, label: &str) -> Result<&'a Scene> {
    scene.ok_or_else(|| {
        PlyError::internal(format!(
            "hub conversion of {label} needed a scene that was not loaded"
        ))
    })
}

fn merge_dxf_summary(counts: &mut HubCounts, summary: &Summary, dxf_only: bool) {
    counts.entities_out = summary.entities_out;
    if dxf_only {
        counts.vertices_out = summary.vertices_out.max(summary.points_out);
        counts.points_out = summary.points_out;
        counts.faces_out = summary.faces_out;
    }
    if summary.resumed {
        push_unique(&mut counts.notes, "DXF resumed from checkpoint".into());
    }
    for item in &summary.converted {
        push_unique(&mut counts.converted, format!("DXF: {item}"));
    }
    for note in &summary.notes {
        if let Some(rest) = note.strip_prefix("Not carried into DXF: ") {
            push_unique(&mut counts.not_convertible, format!("DXF: {rest}"));
        } else {
            push_unique(&mut counts.notes, format!("DXF: {note}"));
        }
    }
}

/// Per-format converted / not-convertible accounting, based on what
/// the source actually carries.
fn format_limits(
    counts: &mut HubCounts,
    metadata: &Metadata,
    scene: Option<&Scene>,
    format: OutFormat,
) {
    let label = format.label();
    let scalars_present = scene
        .map(|s| !scalar_union(s.vertices.iter().map(|v| &v.scalars)).is_empty())
        .unwrap_or(false);
    let classification = metadata.classification_values.is_some();
    let converted = |counts: &mut HubCounts, what: &str| {
        push_unique(&mut counts.converted, format!("{label}: {what}"));
    };
    let not = |counts: &mut HubCounts, what: String| {
        push_unique(&mut counts.not_convertible, format!("{label}: {what}"));
    };
    converted(counts, "geometry (coordinates scaled/labeled per units)");
    if metadata.has_vertex_color {
        converted(counts, "vertex color");
    }
    match format {
        OutFormat::Dxf => {
            if metadata.has_face_color {
                converted(counts, "face color (3DFACE)");
            }
            if metadata.has_alpha {
                converted(counts, "alpha (transparency)");
            }
            if classification {
                converted(counts, "classification (layers)");
            }
            if metadata.gps {
                converted(counts, "GPS time (XDATA)");
            }
            if scalars_present {
                converted(counts, "scalar fields (XDATA)");
            }
            if metadata.has_uv {
                converted(counts, "UV coordinates (XDATA)");
            }
            if !metadata.texture_files.is_empty() {
                not(
                    counts,
                    "texture display on DXF mesh is fragile in AutoCAD; the \
                     MATERIAL references the sidecar image by name"
                        .into(),
                );
            }
            if metadata.has_normals {
                not(
                    counts,
                    "vertex normals (DXF entities have nowhere to store them; \
                     AutoCAD derives shading normals)"
                        .into(),
                );
            }
            if metadata.crs.is_some() {
                not(
                    counts,
                    "CRS (DXF has no CRS declaration; it is recorded in this \
                     report)"
                        .into(),
                );
            }
            if metadata.material_count > 0 {
                not(
                    counts,
                    "material definitions beyond the texture MATERIAL (DXF \
                     conversion carries color/layers/XDATA, not MTL shading)"
                        .into(),
                );
            }
        }
        OutFormat::Obj => {
            if metadata.has_normals {
                converted(counts, "normals (vn)");
            }
            if metadata.has_uv {
                converted(counts, "UV coordinates (vt)");
            }
            if metadata.material_count > 0 || !metadata.texture_files.is_empty() {
                converted(counts, "materials and texture reference (MTL)");
            }
            if metadata.has_face_color {
                not(counts, "face color (OBJ has no per-face color)".into());
            }
            if classification || metadata.gps || scalars_present {
                not(
                    counts,
                    "classification/intensity/GPS/scalar fields (OBJ has no \
                     per-vertex attributes; written to the attributes sidecar \
                     CSV)"
                        .into(),
                );
            }
            if metadata.crs.is_some() {
                converted(counts, "CRS (header comment; OBJ has no CRS field)");
            }
        }
        OutFormat::Glb => {
            if metadata.has_normals {
                converted(counts, "normals");
            }
            if metadata.has_uv {
                converted(counts, "UV coordinates");
            }
            if metadata.material_count > 0 || !metadata.texture_files.is_empty() {
                converted(counts, "materials (PBR base color + embedded texture)");
            }
            if classification {
                converted(counts, "classification (_CLASSIFICATION attribute)");
            }
            if metadata.gps {
                converted(counts, "GPS time (_GPS_TIME attribute, 32-bit float)");
            }
            if metadata.has_face_color {
                not(counts, "face color (glTF color is per-vertex)".into());
            }
            if scalars_present {
                not(
                    counts,
                    "scalar fields beyond classification/intensity/GPS (written \
                     to the attributes sidecar CSV)"
                        .into(),
                );
            }
            if metadata.crs.is_some() {
                converted(counts, "CRS (extras metadata; glTF has no CRS field)");
            }
        }
        OutFormat::E57 => {
            if metadata.is_mesh {
                not(
                    counts,
                    "faces (E57 is a point format; mesh vertices were written \
                     as points)"
                        .into(),
                );
            }
            if metadata.has_normals {
                converted(counts, "normals (prototype fields)");
            }
            if metadata.has_uv {
                converted(counts, "UV coordinates (custom prototype fields)");
            }
            if classification {
                converted(counts, "classification");
            }
            if metadata.gps {
                converted(counts, "GPS time");
            }
            if scalars_present {
                converted(counts, "scalar fields (custom prototype fields)");
            }
            if metadata.has_face_color {
                not(counts, "face color (E57 color is per-point)".into());
            }
            if metadata.material_count > 0 || !metadata.texture_files.is_empty() {
                not(
                    counts,
                    "materials/texture image (E57 points carry color/UV, not \
                     material shading; keep the texture sidecar with the job)"
                        .into(),
                );
            }
            if metadata.crs.is_some() {
                converted(counts, "CRS (coordinateMetadata)");
            }
        }
        OutFormat::Las => {
            if metadata.is_mesh {
                not(
                    counts,
                    "faces (LAS is a point format; mesh vertices were written \
                     as points)"
                        .into(),
                );
            }
            if classification {
                converted(counts, "classification");
            }
            if metadata.gps {
                converted(counts, "GPS time");
            }
            if metadata.has_normals {
                not(counts, "normals (LAS has no normal field)".into());
            }
            if metadata.has_uv {
                not(counts, "UV coordinates (LAS has no UV field)".into());
            }
            if metadata.has_alpha {
                not(counts, "alpha (LAS color has no alpha channel)".into());
            }
            if metadata.has_face_color {
                not(counts, "face color (LAS color is per-point)".into());
            }
            if scalars_present {
                not(
                    counts,
                    "scalar fields (written to the attributes sidecar CSV)".into(),
                );
            }
            if metadata.material_count > 0 || !metadata.texture_files.is_empty() {
                not(
                    counts,
                    "materials/texture image (LAS carries point color only)".into(),
                );
            }
            if metadata.crs.is_some() {
                converted(counts, "CRS (GeoKey/WKT VLR)");
            }
        }
    }
}

/// Stride reduction: points keep an even sample; meshes keep an
/// even sample of faces and compact the vertices. Returns the
/// achieved-count note. (The PLY -> DXF streaming path uses its
/// own vertex-clustering reduction; hub scene formats use this.)
fn reduce_scene(scene: &mut Scene, reduce: Reduce) -> String {
    if scene.is_mesh() {
        let total = scene.faces.len() as u64;
        let target = reduce.target_for(total).max(1) as usize;
        let keep = sample_indices(total as usize, target);
        let mut faces: Vec<crate::model::SceneFace> =
            keep.iter().map(|&i| scene.faces[i].clone()).collect();
        // Compact vertices to those still referenced.
        let mut remap: Vec<Option<u32>> = vec![None; scene.vertices.len()];
        let mut vertices: Vec<crate::model::SceneVertex> = Vec::new();
        for face in &mut faces {
            for index in &mut face.indices {
                let old = *index as usize;
                *index = match remap[old] {
                    Some(new) => new,
                    None => {
                        let new = vertices.len() as u32;
                        vertices.push(scene.vertices[old].clone());
                        remap[old] = Some(new);
                        new
                    }
                };
            }
        }
        let note = format!(
            "reduced mesh by face sampling: {} of {} faces kept ({} vertices); \
             the DXF output, when produced from PLY, uses vertex clustering \
             instead and may differ slightly",
            faces.len(),
            total,
            vertices.len()
        );
        scene.faces = faces;
        scene.vertices = vertices;
        note
    } else {
        let total = scene.vertices.len() as u64;
        let target = reduce.target_for(total).max(1) as usize;
        let keep = sample_indices(total as usize, target);
        scene.vertices = keep.iter().map(|&i| scene.vertices[i].clone()).collect();
        format!(
            "reduced point cloud by even sampling: {} of {} points kept",
            scene.vertices.len(),
            total
        )
    }
}

/// `target` evenly spaced indices in `0..total`, distinct, ascending.
fn sample_indices(total: usize, target: usize) -> Vec<usize> {
    if target >= total {
        return (0..total).collect();
    }
    let mut indices = Vec::with_capacity(target);
    for j in 0..target {
        let index = (j as u128 * total as u128 / target as u128) as usize;
        if indices.last() != Some(&index) {
            indices.push(index);
        }
    }
    indices
}

fn attributes_csv(scene: &Scene, scalars: &[String]) -> Vec<u8> {
    let mut out = String::from("index,x,y,z,classification,intensity,gps_time");
    for name in scalars {
        out += &format!(",{}", csv_name(name));
    }
    out += "\n";
    for (i, v) in scene.vertices.iter().enumerate() {
        out += &format!(
            "{i},{},{},{},{},{},{}",
            crate::model::fmt_f64(v.pos[0]),
            crate::model::fmt_f64(v.pos[1]),
            crate::model::fmt_f64(v.pos[2]),
            v.classification.map(|c| c.to_string()).unwrap_or_default(),
            v.intensity.map(crate::model::fmt_f64).unwrap_or_default(),
            v.gps_time.map(crate::model::fmt_f64).unwrap_or_default()
        );
        for name in scalars {
            out += &format!(
                ",{}",
                crate::model::fmt_f64(crate::model::scalar_value(&v.scalars, name))
            );
        }
        out += "\n";
    }
    out.into_bytes()
}

fn csv_name(name: &str) -> String {
    name.chars()
        .map(|c| if c == ',' || c.is_control() { '_' } else { c })
        .collect()
}

fn push_unique(list: &mut Vec<String>, item: String) {
    if !list.contains(&item) {
        list.push(item);
    }
}

fn write_file(path: &Path, data: &[u8]) -> Result<()> {
    std::fs::write(path, data).map_err(|e| output_io_error(&format!("\"{}\"", path.display()), &e))
}

/// Build the hub job report text (`scanforge-report.txt`).
pub fn hub_report(
    input_label: &str,
    options: &HubOptions,
    metadata: &Metadata,
    counts: &HubCounts,
    files: &[String],
) -> String {
    let formats = options.resolved_formats();
    let mut out = String::new();
    out += &format!("ScanForge {} conversion report\n", crate::VERSION);
    out += &format!("Input: {input_label}\n");
    match options.destination {
        Some(destination) if options.formats.is_empty() => {
            out += &format!(
                "Destination: {} ({} package)\n",
                destination.label(),
                formats
                    .iter()
                    .map(|f| f.label())
                    .collect::<Vec<_>>()
                    .join(" + ")
            );
        }
        Some(destination) => {
            out += &format!(
                "Destination: {} (explicit formats override the package)\n",
                destination.label()
            );
            out += &format!(
                "Formats: {}\n",
                formats
                    .iter()
                    .map(|f| f.label())
                    .collect::<Vec<_>>()
                    .join(", ")
            );
        }
        None => {
            out += &format!(
                "Formats: {}\n",
                formats
                    .iter()
                    .map(|f| f.label())
                    .collect::<Vec<_>>()
                    .join(", ")
            );
        }
    }
    out += &format!(
        "Mode: {}\n",
        if metadata.is_mesh {
            "mesh"
        } else {
            "point cloud"
        }
    );
    out += &format!(
        "Units: {} -> {} (scale {})\n",
        options.convert.units.source.name(),
        options.convert.units.target.name(),
        crate::dxf::format_coord(options.convert.units.scale_factor())
    );
    if let Some(reduce) = options.convert.reduce {
        out += &format!("Reduce: {}\n", reduce.describe());
    }
    out += &format!("\nMetadata: {}\n", metadata.describe());
    out += "\nMetadata detail:\n";
    for line in metadata.detail_lines() {
        out += &format!("- {line}\n");
    }
    out += &format!(
        "\nVertices in: {}\nFaces in: {}\nVertices out: {}\nPoints out: {}\nFaces out: {}\nDXF entities out: {}\nOutput bytes: {}\n",
        thousands(counts.vertices_in),
        thousands(counts.faces_in),
        thousands(counts.vertices_out),
        thousands(counts.points_out),
        thousands(counts.faces_out),
        thousands(counts.entities_out),
        thousands(counts.output_bytes)
    );
    out += "\nFiles written:\n";
    for file in files {
        out += &format!("- {file}\n");
    }
    out += &format!("- {REPORT_NAME}\n");
    out += "\nConverted:\n";
    if counts.converted.is_empty() {
        out += "- geometry\n";
    } else {
        for item in &counts.converted {
            out += &format!("- {item}\n");
        }
    }
    out += "\nNot convertible:\n";
    if counts.not_convertible.is_empty() {
        out += "- nothing; everything the source carries fits the chosen formats\n";
    } else {
        for item in &counts.not_convertible {
            out += &format!("- {item}\n");
        }
    }
    if !counts.notes.is_empty() {
        out += "\nNotes:\n";
        for note in &counts.notes {
            out += &format!("- {note}\n");
        }
    }
    out
}
