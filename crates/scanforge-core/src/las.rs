//! ASPRS LAS/LAZ read, LAS write (hand-written; one approved
//! exception for LAZ decompression — see below).
//!
//! Reader: LAS 1.2-1.4 headers, point data record formats 0-10
//! (core fields for all: position via scale/offset, intensity,
//! classification, GPS time, RGB where the format carries it;
//! waveform packets and NIR are named as not carried), VLR CRS
//! extraction (GeoKeyDirectory EPSG + linear units, LAS 1.4 WKT
//! record 2112). Counts and offsets are validated against the
//! actual byte length before any allocation.
//!
//! Writer: LAS 1.4, format 7 (RGB) or 6, scale 0.001 (widened only
//! when the coordinate range requires it to fit i32), offsets at
//! the bounds minimum, classification/intensity/GPS preserved.
//! Declared units are always written as a GeoTIFF GeoKeyDirectory
//! VLR (record 34735, key 3076 ProjLinearUnitsGeoKey; units with
//! no EPSG code that fits, e.g. inches, use 32767 user-defined
//! plus key 3077 ProjLinearUnitSizeGeoKey in the GeoDoubleParams
//! VLR, record 34736), with the EPSG CRS key 3072 when the CRS is
//! an EPSG code, and a WKT VLR (record 2112) when it is WKT. The
//! reader detects units from the GeoKeys (including 9003 US survey
//! feet, reported as feet) and from a WKT LENGTHUNIT factor.
//! Mesh input writes its vertices as points (the hub reports that
//! faces cannot be carried by LAS).
//!
//! LAZ (item #5, Wade-approved single exception to the
//! hand-written lock, 2026-12-22): LASzip decompression uses the
//! `laz` crate (0.14.0, Apache-2.0; rayon/parallel NOT enabled).
//! Everything else stays hand-written: ScanForge parses and
//! validates the LAS header and LASzip VLR itself before the crate
//! sees the stream, then drives the sequential
//! `LasZipDecompressor::decompress_one` into a single caller-owned
//! record buffer — one point at a time, bounded memory regardless
//! of point count. Decoded records go through the same validation
//! as uncompressed LAS records. Malformed LAZ produces formatted
//! errors (crate panics are caught), never corrupt output.

use std::io::{Cursor, Read, Seek, SeekFrom};

use crate::error::{input_io_error, PlyError, Result};
use crate::model::{epsg_code, Scene, SceneVertex, MAX_SCENE_VERTICES};
use crate::units::Unit;

const HEADER_14_SIZE: usize = 375;
const VLR_HEADER_SIZE: usize = 54;
/// Cap on header+VLR prefix read before point data (WKT CRS VLRs
/// are the only legitimately large ones).
const MAX_PREFIX_BYTES: u64 = 64 * 1024 * 1024;
/// Records per read chunk for uncompressed LAS streaming.
const RECORD_CHUNK: usize = 8192;

/// Point record lengths by format (ASPRS LAS 1.4 table).
const FORMAT_LENGTHS: [usize; 11] = [20, 28, 26, 34, 57, 63, 30, 36, 38, 59, 67];

/// True when the label names a `.laz` file.
pub fn is_laz_label(label: &str) -> bool {
    label.to_ascii_lowercase().ends_with(".laz")
}

/// Validated LAS/LAZ header facts (hand-parsed before any
/// decompression).
#[derive(Debug, Clone)]
pub struct LasHeader {
    /// Point data record format 0-10.
    pub format: usize,
    /// Bytes per point record.
    pub record_length: usize,
    /// Declared point count (validated against caps/file size).
    pub count: u64,
    /// Coordinate scale factors.
    pub scale: [f64; 3],
    /// Coordinate offsets.
    pub offset: [f64; 3],
    /// CRS string (EPSG code or WKT), if declared.
    pub crs: Option<String>,
    /// Units declared via GeoKey linear units, if any.
    pub declared_units: Option<Unit>,
    /// Honest-limit notes from header/VLR parsing.
    pub notes: Vec<String>,
    /// True when point data is LASzip-compressed (LAZ).
    pub compressed: bool,
}

/// Streaming proof counters: how many points were delivered and
/// the largest record buffer ever held. For LAZ this is exactly
/// one point record — memory does not grow with point count.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LasStreamStats {
    /// Points delivered to the callback.
    pub points: u64,
    /// Peak caller-owned record buffer size in bytes.
    pub peak_record_buffer_bytes: usize,
    /// True when the input was LAZ.
    pub compressed: bool,
}

fn parse_header(
    bytes: &[u8],
    label: &str,
    file_len: u64,
) -> Result<(LasHeader, usize, Option<Vec<u8>>)> {
    if bytes.len() < 227 {
        return Err(PlyError::truncated_input(format!(
            "{label} is {} bytes, shorter than a LAS header (227 bytes minimum). \
             The file is truncated or is not really a LAS/LAZ file.",
            file_len
        )));
    }
    if &bytes[0..4] != b"LASF" {
        return Err(PlyError::invalid_input(format!(
            "{label} does not start with the LAS signature \"LASF\". It is not a \
             LAS/LAZ file (check the extension and re-export from the source \
             application)."
        )));
    }
    let version_major = bytes[24];
    let version_minor = bytes[25];
    if version_major != 1 || version_minor > 4 {
        return Err(PlyError::unsupported_input(format!(
            "{label} is LAS {version_major}.{version_minor}; ScanForge reads LAS \
             1.2-1.4. Re-export it as LAS 1.4 (or 1.2) from the source application."
        )));
    }
    let header_size = u16_at(bytes, 94) as usize;
    let offset_to_points = u32_at(bytes, 96) as usize;
    let vlr_count = u32_at(bytes, 100) as usize;
    let format_byte = bytes[104];
    // Bit 7 marks LASzip compression; the VLR check below is the
    // authoritative detection.
    let format = (format_byte & 0x3F) as usize;
    if format > 10 {
        return Err(PlyError::unsupported_input(format!(
            "{label} uses LAS point data record format {format}; ScanForge reads \
             formats 0-10. Re-export with a standard point format from the source \
             application."
        )));
    }
    let record_length = u16_at(bytes, 105) as usize;
    if record_length < FORMAT_LENGTHS[format] || record_length > 4096 {
        return Err(PlyError::invalid_input(format!(
            "{label} declares point record length {record_length} for format \
             {format}, which needs at least {} bytes. The file is corrupt.",
            FORMAT_LENGTHS[format]
        )));
    }
    let legacy_count = u32_at(bytes, 107) as u64;
    let count = if version_minor >= 4 && header_size >= 375 && bytes.len() >= 255 {
        let count64 = u64_at(bytes, 247);
        if count64 > 0 {
            count64
        } else {
            legacy_count
        }
    } else {
        legacy_count
    };
    if count > MAX_SCENE_VERTICES as u64 {
        return Err(PlyError::unsupported_input(format!(
            "{label} declares {count} points, beyond ScanForge's in-memory hub \
             limit ({MAX_SCENE_VERTICES}). Reduce or tile it in the source \
             application first."
        )));
    }
    let scale = [f64_at(bytes, 131), f64_at(bytes, 139), f64_at(bytes, 147)];
    let offset = [f64_at(bytes, 155), f64_at(bytes, 163), f64_at(bytes, 171)];
    if !scale.iter().all(|s| s.is_finite() && *s != 0.0) || !offset.iter().all(|o| o.is_finite()) {
        return Err(PlyError::invalid_input(format!(
            "{label} has invalid scale/offset values ({scale:?} / {offset:?}). \
             The file is corrupt; re-export it from the source application."
        )));
    }
    if header_size < 227 || offset_to_points < header_size || offset_to_points as u64 > file_len {
        return Err(PlyError::truncated_input(format!(
            "{label} header points beyond the end of the file (header {header_size} \
             bytes, points at {offset_to_points}, file {file_len} bytes). The file \
             is truncated."
        )));
    }

    // VLRs: CRS (GeoKey/WKT) and LASzip detection. The LASzip VLR
    // payload is captured for the decompressor; everything is
    // bounds-checked against the prefix actually read.
    let mut crs: Option<String> = None;
    let mut declared_units: Option<Unit> = None;
    let mut geokey_data: Option<Vec<u8>> = None;
    let mut geodouble_data: Option<Vec<u8>> = None;
    let mut laz_vlr: Option<Vec<u8>> = None;
    let mut cursor = header_size;
    for _ in 0..vlr_count.min(10_000) {
        if cursor + VLR_HEADER_SIZE > offset_to_points.min(bytes.len()) {
            break;
        }
        let user_id = cstr(&bytes[cursor + 2..cursor + 18]);
        let record_id = u16_at(bytes, cursor + 18);
        let record_len = u16_at(bytes, cursor + 20) as usize;
        let data_start = cursor + VLR_HEADER_SIZE;
        let data_end = data_start.saturating_add(record_len);
        if data_end > bytes.len() || data_end > offset_to_points {
            break;
        }
        let data = &bytes[data_start..data_end];
        if user_id.to_ascii_lowercase().starts_with("laszip encoded") {
            laz_vlr = Some(data.to_vec());
        }
        if user_id == "LASF_Projection" && record_id == 34735 {
            geokey_data = Some(data.to_vec());
        }
        if user_id == "LASF_Projection" && record_id == 34736 {
            geodouble_data = Some(data.to_vec());
        }
        if record_id == 2112 {
            let wkt = cstr(data);
            if !wkt.is_empty() {
                if declared_units.is_none() {
                    declared_units = units_from_wkt(&wkt);
                }
                crs = Some(wkt.chars().take(8192).collect());
            }
        }
        cursor = data_end;
    }

    if let Some(data) = &geokey_data {
        let (epsg, units) = parse_geokeys(data, geodouble_data.as_deref());
        if let Some(code) = epsg {
            if crs.is_none() {
                crs = Some(format!("EPSG:{code}"));
            }
        }
        if units.is_some() {
            declared_units = units;
        }
    }

    let compressed = laz_vlr.is_some() || format_byte & 0x80 != 0 || is_laz_label(label);
    if compressed && laz_vlr.is_none() {
        return Err(PlyError::invalid_input(format!(
            "{label} is marked LASzip-compressed (LAZ) but has no LASzip VLR \
             describing the compression. The file is corrupt; re-export it \
             from the source application."
        )));
    }
    if !compressed {
        let needed = count
            .checked_mul(record_length as u64)
            .and_then(|n| n.checked_add(offset_to_points as u64))
            .ok_or_else(|| PlyError::invalid_input(format!("{label} point count overflows.")))?;
        if needed > file_len {
            return Err(PlyError::truncated_input(format!(
                "{label} declares {count} points of {record_length} bytes at offset \
                 {offset_to_points}, needing {needed} bytes, but the file is \
                 {file_len} bytes. The file is truncated."
            )));
        }
    }

    let mut notes = Vec::new();
    if matches!(format, 4 | 5 | 9 | 10) {
        notes.push(format!(
            "LAS point format {format} waveform data is not carried by ScanForge \
             (core point fields were read)"
        ));
    }
    if matches!(format, 8 | 10) {
        notes.push("LAS near-infrared (NIR) channel is not carried by ScanForge".into());
    }
    if compressed {
        notes.push(
            "LAZ (LASzip) input decompressed point-by-point in a bounded-memory \
             stream; resume/checkpoint for LAZ restarts at chunk boundaries"
                .into(),
        );
    }

    Ok((
        LasHeader {
            format,
            record_length,
            count,
            scale,
            offset,
            crs,
            declared_units,
            notes,
            compressed,
        },
        offset_to_points,
        laz_vlr,
    ))
}

/// Stream every point record (raw LAS record bytes) to `on_record`
/// with bounded memory: one record buffer for LAZ, one fixed chunk
/// buffer for LAS. The header is hand-validated first; decoded
/// records are the caller's to validate (see [`read_las`]).
pub fn for_each_las_record<R: Read + Seek + Send + Sync>(
    mut reader: R,
    label: &str,
    on_record: &mut dyn FnMut(&LasHeader, &[u8]) -> Result<()>,
) -> Result<LasStreamStats> {
    let file_len = reader
        .seek(SeekFrom::End(0))
        .map_err(|e| input_io_error(label, &e))?;
    reader
        .seek(SeekFrom::Start(0))
        .map_err(|e| input_io_error(label, &e))?;
    // Read the header first to learn where point data starts, then
    // the full prefix (header + VLRs), capped.
    let mut head = vec![0u8; 375usize.min(file_len as usize)];
    reader
        .read_exact(&mut head)
        .map_err(|e| input_io_error(label, &e))?;
    if head.len() < 227 || &head[0..4] != b"LASF" {
        // Let parse_header produce the formatted error.
        let _ = parse_header(&head, label, file_len)?;
        unreachable!("parse_header accepted a short/non-LAS prefix");
    }
    let offset_to_points = u32_at(&head, 96) as u64;
    if offset_to_points > MAX_PREFIX_BYTES {
        return Err(PlyError::unsupported_input(format!(
            "{label} declares point data at offset {offset_to_points}, beyond \
             ScanForge's {MAX_PREFIX_BYTES}-byte header/VLR limit. The file is \
             corrupt or carries oversized metadata records."
        )));
    }
    let prefix_len = (offset_to_points.min(file_len)) as usize;
    let mut prefix = vec![0u8; prefix_len];
    reader
        .seek(SeekFrom::Start(0))
        .map_err(|e| input_io_error(label, &e))?;
    reader
        .read_exact(&mut prefix)
        .map_err(|e| input_io_error(label, &e))?;
    let (header, offset, laz_vlr) = parse_header(&prefix, label, file_len)?;
    reader
        .seek(SeekFrom::Start(offset as u64))
        .map_err(|e| input_io_error(label, &e))?;

    let mut stats = LasStreamStats {
        points: 0,
        peak_record_buffer_bytes: 0,
        compressed: header.compressed,
    };
    if header.compressed {
        let vlr_data = laz_vlr.expect("compressed implies LASzip VLR (parse_header)");
        let vlr = laz::LazVlr::read_from(Cursor::new(vlr_data)).map_err(|e| {
            PlyError::invalid_input(format!(
                "{label} has a malformed LASzip VLR ({e}). The file is corrupt; \
                 re-export it from the source application."
            ))
        })?;
        if vlr.items_size() != header.record_length as u64 {
            return Err(PlyError::invalid_input(format!(
                "{label} LASzip items describe {}-byte records but the LAS header \
                 declares {}-byte records. The file is corrupt; re-export it \
                 from the source application.",
                vlr.items_size(),
                header.record_length
            )));
        }
        // Sequential decompression, one point at a time into a
        // single caller-owned buffer. Crate panics on malformed
        // streams are caught and turned into formatted errors.
        let mut record = vec![0u8; header.record_length];
        stats.peak_record_buffer_bytes = record.len();
        // Chunk-table offset origin: LASzip writers in the wild
        // (laspy/lazrs, LASzip DLL) store the offset from the
        // start of the FILE, while streams compressed standalone
        // and appended after a header store it from the start of
        // point data. Both forms occur, so decide from the file:
        // peek the stored offset and check which candidate
        // position holds a plausible chunk table (version 0 and
        // a chunk count the point count can explain). Absolute
        // wins ties; neither plausible falls through as absolute
        // so the decompressor produces the formatted error.
        let base = laz_chunk_offset_base(&mut reader, offset as u64, file_len, &header, &vlr);
        reader
            .seek(SeekFrom::Start(offset as u64))
            .map_err(|e| input_io_error(label, &e))?;
        let origin = OffsetReader {
            inner: reader,
            base,
            pos: offset as u64 - base,
        };
        let created = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            laz::LasZipDecompressor::new(origin, vlr)
        }));
        let mut decompressor = match created {
            Ok(Ok(d)) => d,
            Ok(Err(e)) => {
                return Err(PlyError::invalid_input(format!(
                    "{label} LASzip stream could not be opened ({e}). The file is \
                     corrupt or truncated; re-export it from the source application."
                )))
            }
            Err(_) => {
                return Err(PlyError::invalid_input(format!(
                    "{label} LASzip stream is malformed (decoder rejected it). \
                     Re-export it from the source application."
                )))
            }
        };
        for i in 0..header.count {
            let step = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                decompressor.decompress_one(&mut record)
            }));
            match step {
                Ok(Ok(())) => {}
                Ok(Err(e)) => {
                    return Err(PlyError::truncated_input(format!(
                        "{label} LASzip stream ended or failed at point {i} of {} \
                         ({e}). The file is truncated or corrupt; re-export it \
                         from the source application.",
                        header.count
                    )))
                }
                Err(_) => {
                    return Err(PlyError::invalid_input(format!(
                        "{label} LASzip stream is malformed at point {i} of {} \
                         (decoder rejected it). Re-export it from the source \
                         application.",
                        header.count
                    )))
                }
            }
            on_record(&header, &record)?;
            stats.points += 1;
        }
    } else {
        let chunk_records = RECORD_CHUNK.min(header.count.max(1) as usize);
        let mut buffer = vec![0u8; chunk_records * header.record_length];
        stats.peak_record_buffer_bytes = buffer.len();
        let mut remaining = header.count;
        while remaining > 0 {
            let take = remaining.min(chunk_records as u64) as usize;
            let slice = &mut buffer[..take * header.record_length];
            reader
                .read_exact(slice)
                .map_err(|e| input_io_error(label, &e))?;
            for rec in slice.chunks_exact(header.record_length) {
                on_record(&header, rec)?;
                stats.points += 1;
            }
            remaining -= take as u64;
        }
    }
    Ok(stats)
}

/// Read LAS/LAZ bytes into a scene (point cloud).
pub fn read_las(bytes: &[u8], label: &str) -> Result<Scene> {
    read_las_reader(Cursor::new(bytes), label)
}

/// Read LAS/LAZ from a seekable reader, streaming point records
/// (the input file is never loaded whole; the scene is the hub's
/// in-memory model, capped by MAX_SCENE_VERTICES).
pub fn read_las_reader<R: Read + Seek + Send + Sync>(reader: R, label: &str) -> Result<Scene> {
    let mut scene = Scene::default();
    let mut header_seen: Option<LasHeader> = None;
    let mut class_flags_dropped = false;
    let mut index: u64 = 0;
    let stats = for_each_las_record(reader, label, &mut |header, rec| {
        if header_seen.is_none() {
            header_seen = Some(header.clone());
            scene.source_format = if header.compressed { "LAZ" } else { "LAS" }.to_string();
            scene.crs = header.crs.clone();
            scene.declared_units = header.declared_units;
            scene.notes = header.notes.clone();
            let has_gps = matches!(header.format, 1 | 3 | 4 | 5 | 6 | 7 | 8 | 9 | 10);
            let has_rgb = matches!(header.format, 2 | 3 | 5 | 7 | 8 | 10);
            scene.fields = vec![
                "X".to_string(),
                "Y".to_string(),
                "Z".to_string(),
                "intensity".to_string(),
                "classification".to_string(),
            ];
            if has_gps {
                scene.fields.push("gps_time".to_string());
            }
            if has_rgb {
                scene.fields.push("red".to_string());
                scene.fields.push("green".to_string());
                scene.fields.push("blue".to_string());
            }
            scene.vertices.reserve(header.count as usize);
        }
        let format = header.format;
        let pos = [
            i32_at(rec, 0) as f64 * header.scale[0] + header.offset[0],
            i32_at(rec, 4) as f64 * header.scale[1] + header.offset[1],
            i32_at(rec, 8) as f64 * header.scale[2] + header.offset[2],
        ];
        if !pos.iter().all(|c| c.is_finite()) {
            return Err(PlyError::invalid_input(format!(
                "{label} point {index} has a non-finite coordinate. The file is corrupt."
            )));
        }
        let intensity = u16_at(rec, 12) as f64;
        let (classification, gps_time, rgb_offset) = match format {
            0 => (rec[15] & 0x1F, None, None),
            1 => (rec[15] & 0x1F, Some(f64_at(rec, 20)), None),
            2 => (rec[15] & 0x1F, None, Some(20)),
            3 | 5 => (rec[15] & 0x1F, Some(f64_at(rec, 20)), Some(28)),
            4 => (rec[15] & 0x1F, Some(f64_at(rec, 20)), None),
            6 | 9 => (rec[16], Some(f64_at(rec, 22)), None),
            7 | 8 | 10 => (rec[16], Some(f64_at(rec, 22)), Some(30)),
            _ => unreachable!("format checked in parse_header"),
        };
        if format <= 5 && rec[15] & 0xE0 != 0 {
            class_flags_dropped = true;
        }
        let color = rgb_offset.map(|at| {
            [
                (u16_at(rec, at) / 257) as u8,
                (u16_at(rec, at + 2) / 257) as u8,
                (u16_at(rec, at + 4) / 257) as u8,
                255,
            ]
        });
        scene.vertices.push(SceneVertex {
            pos,
            color,
            classification: Some(classification as i64),
            intensity: Some(intensity),
            gps_time,
            ..SceneVertex::default()
        });
        index += 1;
        Ok(())
    })?;
    if header_seen.is_none() {
        // Zero-point file: header never reached the callback.
        scene.source_format = if stats.compressed { "LAZ" } else { "LAS" }.to_string();
    }
    if class_flags_dropped {
        scene.notes.push(
            "LAS classification flag bits (synthetic/key-point/withheld) are not \
             carried; classification values were read"
                .into(),
        );
    }
    scene.validate(label)?;
    Ok(scene)
}

/// EPSG linear-unit code for key 3076, when one exists and fits
/// the u16 GeoKey value. Inches have no such EPSG code (the Esri
/// WKID 109008 does not fit), so they use the user-defined form.
fn epsg_linear_unit_code(unit: Unit) -> Option<u16> {
    Some(match unit {
        Unit::Millimeter => 1025,
        Unit::Centimeter => 1033,
        Unit::Meter => 9001,
        Unit::Kilometer => 9036,
        Unit::Foot => 9002,
        Unit::Yard => 9096,
        Unit::Mile => 9093,
        Unit::Inch => return None,
    })
}

fn unit_from_epsg_linear_code(code: u16) -> Option<Unit> {
    Some(match code {
        1025 => Unit::Millimeter,
        1033 => Unit::Centimeter,
        9001 => Unit::Meter,
        9036 => Unit::Kilometer,
        // 9002 international foot, 9003 US survey foot (reported
        // as feet; the 2 ppm difference is named nowhere else).
        9002 | 9003 => Unit::Foot,
        9096 => Unit::Yard,
        9093 => Unit::Mile,
        _ => return None,
    })
}

/// Unit whose meters-per-unit matches `factor` (relative tolerance
/// 1e-9), for user-defined GeoKey sizes and WKT LENGTHUNIT factors.
fn unit_from_meters_factor(factor: f64) -> Option<Unit> {
    if !factor.is_finite() || factor <= 0.0 {
        return None;
    }
    Unit::ALL
        .iter()
        .copied()
        .find(|unit| (unit.meters() - factor).abs() <= factor * 1e-9)
}

/// Declared units from a WKT CRS `LENGTHUNIT["foot",0.3048]` (or
/// WKT1 `UNIT["foot",0.3048]`) conversion factor, if it matches a
/// known unit. Angular units are ignored: only the first
/// LENGTHUNIT/UNIT inside a projected CRS is considered, and its
/// factor must match a linear unit exactly.
fn units_from_wkt(wkt: &str) -> Option<Unit> {
    let lower = wkt.to_ascii_lowercase();
    for keyword in ["lengthunit[", "unit["] {
        if let Some(at) = lower.find(keyword) {
            let rest = &wkt[at + keyword.len()..];
            // Skip the quoted name, then read the numeric factor.
            let after_name = rest.split_once(',').map(|(_, tail)| tail)?;
            let token: String = after_name
                .trim_start()
                .chars()
                .take_while(|c| c.is_ascii_digit() || matches!(c, '.' | 'e' | 'E' | '+' | '-'))
                .collect();
            if let Ok(factor) = token.parse::<f64>() {
                if let Some(unit) = unit_from_meters_factor(factor) {
                    return Some(unit);
                }
            }
        }
    }
    None
}

/// Parse a GeoKeyDirectory VLR (record 34735), resolving key 3077
/// (ProjLinearUnitSizeGeoKey) against the GeoDoubleParams VLR
/// (record 34736) when supplied: returns (EPSG code, linear units).
fn parse_geokeys(data: &[u8], double_params: Option<&[u8]>) -> (Option<u32>, Option<Unit>) {
    let mut epsg = None;
    let mut units = None;
    if data.len() < 8 {
        return (None, None);
    }
    let key_count = u16_at(data, 6) as usize;
    for i in 0..key_count.min(4096) {
        let at = 8 + i * 8;
        if at + 8 > data.len() {
            break;
        }
        let key = u16_at(data, at);
        let location = u16_at(data, at + 2);
        let count = u16_at(data, at + 4) as usize;
        let value = u16_at(data, at + 6);
        match key {
            // ProjectedCSTypeGeoKey / GeographicTypeGeoKey.
            3072 | 2048 if location == 0 => {
                if value != 0 && value != 32767 {
                    epsg = Some(value as u32);
                }
            }
            // ProjLinearUnitsGeoKey (3076). 32767 = user-defined;
            // the size then lives in key 3077.
            3076 if location == 0 => {
                if value != 32767 {
                    units = unit_from_epsg_linear_code(value);
                }
            }
            // ProjLinearUnitSizeGeoKey (3077): meters per unit,
            // stored in the GeoDoubleParams VLR (34736).
            3077 if location == 34736 && count >= 1 => {
                if let Some(params) = double_params {
                    let offset = value as usize * 8;
                    if offset + 8 <= params.len() {
                        units = unit_from_meters_factor(f64_at(params, offset));
                    }
                }
            }
            _ => {}
        }
    }
    (epsg, units)
}

/// Serialize a scene as LAS 1.4 (format 7 with RGB, else 6).
/// `unit` is the coordinate unit after hub scaling (falling back
/// to the scene's declared units); it is always recorded in the
/// GeoKeyDirectory VLR when known, CRS or not. Coordinates are
/// never rescaled here — LAS declares its unit instead. Returns
/// the bytes plus honest-limit notes.
pub fn write_las(scene: &Scene, unit: Option<Unit>) -> (Vec<u8>, Vec<String>) {
    let mut notes = Vec::new();
    let has_color = scene.has_vertex_color();
    let format: u8 = if has_color { 7 } else { 6 };
    let record_length = FORMAT_LENGTHS[format as usize];
    let (min, max) = scene.bounds().unwrap_or(([0.0; 3], [0.0; 3]));
    // Scale 0.001 unless the range needs wider steps to fit i32.
    let mut scale = 0.001f64;
    for axis in 0..3 {
        let range = (max[axis] - min[axis]).abs();
        let needed = range / 2_000_000_000.0;
        if needed > scale {
            scale = needed;
        }
    }
    if scale > 0.001 {
        notes.push(format!(
            "LAS coordinate scale widened to {scale} (from 0.001) so the \
             coordinate range fits LAS integer storage"
        ));
    }
    let offsets = min;
    let count = scene.vertices.len() as u64;

    // VLRs: GeoKeyDirectory (declared units always, EPSG CRS when
    // known), GeoDoubleParams for a user-defined unit size, and a
    // WKT CRS VLR when the CRS is WKT.
    let unit = unit.or(scene.declared_units);
    let mut vlrs: Vec<u8> = Vec::new();
    let mut vlr_count = 0u32;
    let mut wkt_crs = false;
    let epsg = scene.crs.as_deref().and_then(epsg_code);
    if let (Some(crs), Some(code)) = (&scene.crs, epsg) {
        if code > u16::MAX as u32 {
            notes.push(format!(
                "CRS {crs} does not fit the LAS GeoKey EPSG field and was not \
                 written to the LAS file (it is in the report)"
            ));
        }
    }
    if unit.is_some() || epsg.is_some_and(|code| code <= u16::MAX as u32) {
        // Keys in ascending ID order, as GeoTIFF requires:
        // (key, tag location, count, value/offset).
        let mut keys: Vec<(u16, u16, u16, u16)> = vec![(1024, 0, 1, 1)]; // GTModelType: projected
        if let Some(code) = epsg.filter(|code| *code <= u16::MAX as u32) {
            keys.push((3072, 0, 1, code as u16));
        }
        let mut double_params: Vec<f64> = Vec::new();
        if let Some(unit) = unit {
            match epsg_linear_unit_code(unit) {
                Some(code) => keys.push((3076, 0, 1, code)),
                None => {
                    // User-defined linear unit: 3076 = 32767 and
                    // 3077 = meters per unit in GeoDoubleParams.
                    keys.push((3076, 0, 1, 32767));
                    keys.push((3077, 34736, 1, double_params.len() as u16));
                    double_params.push(unit.meters());
                }
            }
        }
        let mut data = Vec::new();
        // Key directory header: version 1, revision 1.0, key count.
        for value in [1u16, 1, 0, keys.len() as u16] {
            data.extend_from_slice(&value.to_le_bytes());
        }
        for (key, location, count, value) in keys {
            for part in [key, location, count, value] {
                data.extend_from_slice(&part.to_le_bytes());
            }
        }
        vlrs.extend_from_slice(&vlr("LASF_Projection", 34735, "GeoKeyDirectory", &data));
        vlr_count += 1;
        if !double_params.is_empty() {
            let mut data = Vec::new();
            for value in double_params {
                data.extend_from_slice(&value.to_le_bytes());
            }
            vlrs.extend_from_slice(&vlr("LASF_Projection", 34736, "GeoDoubleParams", &data));
            vlr_count += 1;
        }
    }
    if let Some(crs) = &scene.crs {
        if epsg.is_none() {
            let mut data = crs.as_bytes().to_vec();
            data.push(0);
            vlrs.extend_from_slice(&vlr("LASF_Projection", 2112, "WKT CRS", &data));
            vlr_count += 1;
            wkt_crs = true;
        }
    }
    match unit {
        Some(unit) if unit != Unit::Meter => notes.push(format!(
            "LAS coordinates are in {} (not scaled to meters), declared in the \
             GeoKeyDirectory VLR (key 3076 ProjLinearUnitsGeoKey); readers that \
             ignore GeoKeys may assume meters",
            unit.name()
        )),
        Some(_) => {}
        None => notes.push(
            "warning: units were not declared, so the LAS file carries no \
             linear-units GeoKey; readers may assume meters"
                .to_string(),
        ),
    }

    let offset_to_points = HEADER_14_SIZE + vlrs.len();
    let mut out = vec![0u8; HEADER_14_SIZE];
    out[0..4].copy_from_slice(b"LASF");
    // Global encoding: bit 0 GPS time type (adjusted standard when
    // GPS times are present), bit 4 WKT CRS.
    let mut global_encoding: u16 = 0;
    if scene.has_gps() {
        global_encoding |= 1;
    }
    if wkt_crs {
        global_encoding |= 1 << 4;
    }
    put_u16(&mut out, 6, global_encoding);
    put_cstr(&mut out, 26, 32, "ScanForge");
    put_cstr(&mut out, 58, 32, &format!("ScanForge {}", crate::VERSION));
    let (day, year) = creation_day_year();
    put_u16(&mut out, 90, day);
    put_u16(&mut out, 92, year);
    put_u16(&mut out, 94, HEADER_14_SIZE as u16);
    put_u32(&mut out, 96, offset_to_points as u32);
    put_u32(&mut out, 100, vlr_count);
    out[104] = format;
    put_u16(&mut out, 105, record_length as u16);
    put_u32(
        &mut out,
        107,
        if count > u32::MAX as u64 {
            0
        } else {
            count as u32
        },
    );
    // Legacy points by return: all in return 1.
    put_u32(&mut out, 111, count.min(u32::MAX as u64) as u32);
    for (axis, offset) in offsets.iter().enumerate() {
        put_f64(&mut out, 131 + axis * 8, scale);
        put_f64(&mut out, 155 + axis * 8, *offset);
    }
    // Max/min X, Y, Z interleaved pairs.
    put_f64(&mut out, 179, max[0]);
    put_f64(&mut out, 187, min[0]);
    put_f64(&mut out, 195, max[1]);
    put_f64(&mut out, 203, min[1]);
    put_f64(&mut out, 211, max[2]);
    put_f64(&mut out, 219, min[2]);
    // Start of waveform (227), start of first EVLR (235), EVLR
    // count (243): zero. 64-bit point count at 247, by-return at 255.
    put_u64(&mut out, 247, count);
    put_u64(&mut out, 255, count);
    out[24] = 1;
    out[25] = 4;
    out.extend_from_slice(&vlrs);

    let mut class_clamped = false;
    let mut intensity_clamped = false;
    for v in &scene.vertices {
        let start = out.len();
        out.resize(start + record_length, 0);
        for axis in 0..3 {
            let stored = ((v.pos[axis] - offsets[axis]) / scale).round();
            let stored = stored.clamp(i32::MIN as f64, i32::MAX as f64) as i32;
            out[start + axis * 4..start + axis * 4 + 4].copy_from_slice(&stored.to_le_bytes());
        }
        let intensity = v.intensity.unwrap_or(0.0);
        if !(0.0..=65535.0).contains(&intensity) {
            intensity_clamped = true;
        }
        put_u16(
            &mut out,
            start + 12,
            intensity.clamp(0.0, 65535.0).round() as u16,
        );
        // Byte 14: return number 1, number of returns 1 (4 bits each).
        out[start + 14] = 0x11;
        // Byte 15: classification flags (none). Byte 16: class.
        let class = v.classification.unwrap_or(0);
        if !(0..=255).contains(&class) {
            class_clamped = true;
        }
        out[start + 16] = class.clamp(0, 255) as u8;
        // Scan angle (18, i16), point source (20, u16): zero.
        put_f64(&mut out, start + 22, v.gps_time.unwrap_or(0.0));
        if format == 7 {
            let c = v.color.unwrap_or([255, 255, 255, 255]);
            for (channel, value) in c[..3].iter().enumerate() {
                put_u16(&mut out, start + 30 + channel * 2, *value as u16 * 257);
            }
        }
    }
    if class_clamped {
        notes.push("classification values outside 0-255 were clamped for LAS".into());
    }
    if intensity_clamped {
        notes.push("intensity values outside 0-65535 were clamped for LAS".into());
    }
    (out, notes)
}

fn vlr(user_id: &str, record_id: u16, description: &str, data: &[u8]) -> Vec<u8> {
    let mut out = vec![0u8; VLR_HEADER_SIZE];
    put_cstr(&mut out, 2, 16, user_id);
    put_u16(&mut out, 18, record_id);
    put_u16(&mut out, 20, data.len().min(u16::MAX as usize) as u16);
    put_cstr(&mut out, 22, 32, description);
    out.extend_from_slice(&data[..data.len().min(u16::MAX as usize)]);
    out
}

/// Day-of-year and year from the system clock (civil-from-days).
fn creation_day_year() -> (u16, u16) {
    let days = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| (d.as_secs() / 86_400) as i64)
        .unwrap_or(0);
    // Howard Hinnant's civil_from_days algorithm.
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = if m <= 2 { y + 1 } else { y };
    // Day of year via days since Jan 1 of `year`.
    let jan1 = days_from_civil(year, 1, 1);
    let day_of_year = (days - jan1 + 1).clamp(1, 366) as u16;
    let _ = d;
    (day_of_year, year.clamp(0, u16::MAX as i64) as u16)
}

fn days_from_civil(y: i64, m: i64, d: i64) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = y - era * 400;
    let mp = if m > 2 { m - 3 } else { m + 9 };
    let doy = (153 * mp + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

fn cstr(bytes: &[u8]) -> String {
    let end = bytes.iter().position(|b| *b == 0).unwrap_or(bytes.len());
    String::from_utf8_lossy(&bytes[..end]).trim().to_string()
}

fn u16_at(bytes: &[u8], at: usize) -> u16 {
    u16::from_le_bytes([bytes[at], bytes[at + 1]])
}
fn u32_at(bytes: &[u8], at: usize) -> u32 {
    u32::from_le_bytes([bytes[at], bytes[at + 1], bytes[at + 2], bytes[at + 3]])
}
fn u64_at(bytes: &[u8], at: usize) -> u64 {
    let mut raw = [0u8; 8];
    raw.copy_from_slice(&bytes[at..at + 8]);
    u64::from_le_bytes(raw)
}
fn i32_at(bytes: &[u8], at: usize) -> i32 {
    i32::from_le_bytes([bytes[at], bytes[at + 1], bytes[at + 2], bytes[at + 3]])
}
fn f64_at(bytes: &[u8], at: usize) -> f64 {
    let mut raw = [0u8; 8];
    raw.copy_from_slice(&bytes[at..at + 8]);
    f64::from_le_bytes(raw)
}
fn put_u16(bytes: &mut [u8], at: usize, value: u16) {
    bytes[at..at + 2].copy_from_slice(&value.to_le_bytes());
}
fn put_u32(bytes: &mut [u8], at: usize, value: u32) {
    bytes[at..at + 4].copy_from_slice(&value.to_le_bytes());
}
fn put_u64(bytes: &mut [u8], at: usize, value: u64) {
    bytes[at..at + 8].copy_from_slice(&value.to_le_bytes());
}
fn put_f64(bytes: &mut [u8], at: usize, value: f64) {
    bytes[at..at + 8].copy_from_slice(&value.to_le_bytes());
}
fn put_cstr(bytes: &mut [u8], at: usize, width: usize, text: &str) {
    let raw = text.as_bytes();
    let len = raw.len().min(width - 1);
    bytes[at..at + len].copy_from_slice(&raw[..len]);
}

/// Decide the origin the stored LASzip chunk-table offset is
/// measured from: 0 for file-absolute (laspy/lazrs and the
/// LASzip DLL), or the point-data offset for standalone-compressed
/// streams appended after a header. Peeks at both candidate
/// chunk-table positions; a plausible table starts with version
/// 0 and a chunk count no larger than the point count can
/// explain. Any peek failure returns 0 (absolute), leaving the
/// decompressor to report the malformed stream.
fn laz_chunk_offset_base<R: Read + Seek>(
    reader: &mut R,
    offset: u64,
    file_len: u64,
    header: &LasHeader,
    vlr: &laz::LazVlr,
) -> u64 {
    let mut raw = [0u8; 8];
    if reader.seek(SeekFrom::Start(offset)).is_err() || reader.read_exact(&mut raw).is_err() {
        return 0;
    }
    let stored = i64::from_le_bytes(raw);
    if stored <= 0 {
        // Un-updated offset (writer could not seek back): the
        // decompressor falls back to the trailer at end of file,
        // which only works in file coordinates.
        return 0;
    }
    let stored = stored as u64;
    let max_chunks = if vlr.uses_variable_size_chunks() || vlr.chunk_size() == 0 {
        header.count.max(1)
    } else {
        header.count.div_ceil(u64::from(vlr.chunk_size())).max(1)
    };
    let plausible = |reader: &mut R, at: u64| -> bool {
        if at + 8 > file_len || reader.seek(SeekFrom::Start(at)).is_err() {
            return false;
        }
        let mut head = [0u8; 8];
        if reader.read_exact(&mut head).is_err() {
            return false;
        }
        let version = u32::from_le_bytes(head[0..4].try_into().unwrap());
        let chunks = u64::from(u32::from_le_bytes(head[4..8].try_into().unwrap()));
        version == 0 && chunks >= 1 && chunks <= max_chunks
    };
    let absolute_ok = plausible(reader, stored);
    let relative_ok = stored
        .checked_add(offset)
        .is_some_and(|at| plausible(reader, at));
    if relative_ok && !absolute_ok {
        offset
    } else {
        0
    }
}

/// Seekable reader presenting `base` as position 0, so the LASzip
/// decompressor sees chunk-table offsets in whichever origin
/// [`laz_chunk_offset_base`] determined the file uses.
struct OffsetReader<R> {
    inner: R,
    base: u64,
    pos: u64,
}

impl<R: Read> Read for OffsetReader<R> {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        let n = self.inner.read(buf)?;
        self.pos += n as u64;
        Ok(n)
    }
}

impl<R: Seek> Seek for OffsetReader<R> {
    fn seek(&mut self, style: SeekFrom) -> std::io::Result<u64> {
        let target = match style {
            SeekFrom::Start(n) => n,
            SeekFrom::Current(n) => (self.pos as i64 + n).max(0) as u64,
            SeekFrom::End(n) => {
                let end = self.inner.seek(SeekFrom::End(0))?;
                let rel_end = end.saturating_sub(self.base);
                (rel_end as i64 + n).max(0) as u64
            }
        };
        self.inner.seek(SeekFrom::Start(self.base + target))?;
        self.pos = target;
        Ok(target)
    }
}
