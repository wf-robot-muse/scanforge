//! ASPRS LAS read/write (hand-written, zero dependencies), and an
//! honest LAZ refusal.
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
//! the bounds minimum, classification/intensity/GPS preserved,
//! GeoKey VLR when the CRS is an EPSG code, WKT VLR when it is WKT.
//! Mesh input writes its vertices as points (the hub reports that
//! faces cannot be carried by LAS).
//!
//! LAZ: LASzip compression is a substantial arithmetic-coding
//! format; ScanForge does not fake it. A `.laz` input or a LASzip
//! VLR produces a descriptive error naming the limit and the
//! remedy (export uncompressed LAS from the source application).

use crate::error::{PlyError, Result};
use crate::model::{epsg_code, Scene, SceneVertex, MAX_SCENE_VERTICES};
use crate::units::Unit;

const HEADER_14_SIZE: usize = 375;
const VLR_HEADER_SIZE: usize = 54;

/// Point record lengths by format (ASPRS LAS 1.4 table).
const FORMAT_LENGTHS: [usize; 11] = [20, 28, 26, 34, 57, 63, 30, 36, 38, 59, 67];

/// The LAZ refusal message (shared by reader and inspect dispatch).
pub fn laz_error(label: &str) -> PlyError {
    PlyError::unsupported_input(format!(
        "{label} is LAZ (LASzip-compressed LAS). ScanForge reads and writes \
         uncompressed LAS but does not implement LASzip decompression, so it \
         cannot convert this file as-is. Remedy: export or save it as \
         uncompressed .las from the source application (Metashape, Geomagic, \
         CloudCompare, LASTools las2las, or PDAL), then convert the .las file."
    ))
}

/// True when the label names a `.laz` file.
pub fn is_laz_label(label: &str) -> bool {
    label.to_ascii_lowercase().ends_with(".laz")
}

/// Read LAS bytes into a scene (point cloud). `label` names the
/// input in errors and drives the `.laz` refusal.
pub fn read_las(bytes: &[u8], label: &str) -> Result<Scene> {
    if is_laz_label(label) {
        return Err(laz_error(label));
    }
    if bytes.len() < 227 {
        return Err(PlyError::truncated_input(format!(
            "{label} is {} bytes, shorter than a LAS header (227 bytes minimum). \
             The file is truncated or is not really a LAS file.",
            bytes.len()
        )));
    }
    if &bytes[0..4] != b"LASF" {
        return Err(PlyError::invalid_input(format!(
            "{label} does not start with the LAS signature \"LASF\". It is not a \
             LAS file (check the extension and re-export from the source \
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
    // LAS 1.4: bits 0-5 are the format; bit 7 marks LASzip-style
    // compression in some writers. The VLR check below is the
    // authoritative LAZ detection.
    let format = (format_byte & 0x3F) as usize;
    if format > 10 {
        return Err(PlyError::unsupported_input(format!(
            "{label} uses LAS point data record format {format}; ScanForge reads \
             formats 0-10. Re-export with a standard point format from the source \
             application."
        )));
    }
    let record_length = u16_at(bytes, 105) as usize;
    if record_length < FORMAT_LENGTHS[format] {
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
    if offset_to_points > bytes.len() || header_size > bytes.len() {
        return Err(PlyError::truncated_input(format!(
            "{label} header points beyond the end of the file (header {header_size} \
             bytes, points at {offset_to_points}, file {} bytes). The file is \
             truncated.",
            bytes.len()
        )));
    }
    let needed = (count as usize)
        .checked_mul(record_length)
        .and_then(|n| n.checked_add(offset_to_points))
        .ok_or_else(|| PlyError::invalid_input(format!("{label} point count overflows.")))?;
    if needed > bytes.len() {
        return Err(PlyError::truncated_input(format!(
            "{label} declares {count} points of {record_length} bytes at offset \
             {offset_to_points}, needing {needed} bytes, but the file is {} bytes. \
             The file is truncated (or LASzip-compressed under a .las name — \
             export uncompressed LAS).",
            bytes.len()
        )));
    }

    // VLRs: CRS (GeoKey/WKT) and LASzip detection.
    let mut crs: Option<String> = None;
    let mut declared_units: Option<Unit> = None;
    let mut notes: Vec<String> = Vec::new();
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
        if data_end > bytes.len() {
            break;
        }
        let data = &bytes[data_start..data_end];
        if user_id.to_ascii_lowercase().starts_with("laszip encoded") {
            return Err(laz_error(label));
        }
        if user_id == "LASF_Projection" && record_id == 34735 {
            let (epsg, units) = parse_geokeys(data);
            if let Some(code) = epsg {
                crs = Some(format!("EPSG:{code}"));
            }
            if units.is_some() {
                declared_units = units;
            }
        }
        if record_id == 2112 {
            // LAS 1.4 WKT CRS (user_id LASF_Projection).
            let wkt = cstr(data);
            if !wkt.is_empty() {
                crs = Some(wkt.chars().take(8192).collect());
            }
        }
        cursor = data_end;
    }

    let has_gps = matches!(format, 1 | 3 | 4 | 5 | 6 | 7 | 8 | 9 | 10);
    let has_rgb = matches!(format, 2 | 3 | 5 | 7 | 8 | 10);
    if matches!(format, 4 | 5 | 9 | 10) {
        notes.push(format!(
            "LAS point format {format} waveform data is not carried by ScanForge \
             (core point fields were read)"
        ));
    }
    if matches!(format, 8 | 10) {
        notes.push("LAS near-infrared (NIR) channel is not carried by ScanForge".into());
    }

    let mut fields = vec![
        "X".to_string(),
        "Y".to_string(),
        "Z".to_string(),
        "intensity".to_string(),
        "classification".to_string(),
    ];
    if has_gps {
        fields.push("gps_time".to_string());
    }
    if has_rgb {
        fields.push("red".to_string());
        fields.push("green".to_string());
        fields.push("blue".to_string());
    }

    let mut scene = Scene {
        source_format: "LAS".to_string(),
        crs,
        declared_units,
        fields,
        notes,
        ..Scene::default()
    };
    scene.vertices.reserve(count as usize);
    let mut class_flags_dropped = false;
    for i in 0..count as usize {
        let rec = &bytes
            [offset_to_points + i * record_length..offset_to_points + (i + 1) * record_length];
        let pos = [
            i32_at(rec, 0) as f64 * scale[0] + offset[0],
            i32_at(rec, 4) as f64 * scale[1] + offset[1],
            i32_at(rec, 8) as f64 * scale[2] + offset[2],
        ];
        if !pos.iter().all(|c| c.is_finite()) {
            return Err(PlyError::invalid_input(format!(
                "{label} point {i} has a non-finite coordinate. The file is corrupt."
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
            _ => unreachable!("format checked above"),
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

/// Parse a GeoKeyDirectory VLR: returns (EPSG code, linear units).
fn parse_geokeys(data: &[u8]) -> (Option<u32>, Option<Unit>) {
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
        let value = u16_at(data, at + 6);
        if location != 0 {
            continue; // value lives in another VLR; not resolved
        }
        match key {
            // ProjectedCSTypeGeoKey / GeographicTypeGeoKey.
            3072 | 2048 => {
                if value != 0 && value != 32767 {
                    epsg = Some(value as u32);
                }
            }
            // ProjLinearUnitsGeoKey: 9001 meter, 9002 foot,
            // 9003 US survey foot (reported as feet).
            3076 => {
                units = match value {
                    9001 => Some(Unit::Meter),
                    9002 | 9003 => Some(Unit::Foot),
                    _ => None,
                };
            }
            _ => {}
        }
    }
    (epsg, units)
}

/// Serialize a scene as LAS 1.4 (format 7 with RGB, else 6).
/// `unit` is the coordinate unit after hub scaling, recorded in
/// the GeoKey linear-units key when an EPSG CRS is written.
/// Returns the bytes plus honest-limit notes.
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

    // VLRs: GeoKey (EPSG) or WKT CRS.
    let mut vlrs: Vec<u8> = Vec::new();
    let mut vlr_count = 0u32;
    let mut wkt_crs = false;
    if let Some(crs) = &scene.crs {
        if let Some(code) = epsg_code(crs) {
            if code <= u16::MAX as u32 {
                let linear_units: u16 = match unit {
                    Some(Unit::Foot) => 9002,
                    _ => 9001,
                };
                let mut data = Vec::new();
                // Key directory header: version 1, revision 1.0,
                // 3 keys (model type, projected CRS, linear units).
                for value in [1u16, 1, 0, 3] {
                    data.extend_from_slice(&value.to_le_bytes());
                }
                for (key, value) in [(1024u16, 1u16), (3072, code as u16), (3076, linear_units)] {
                    data.extend_from_slice(&key.to_le_bytes());
                    data.extend_from_slice(&0u16.to_le_bytes());
                    data.extend_from_slice(&1u16.to_le_bytes());
                    data.extend_from_slice(&value.to_le_bytes());
                }
                vlrs.extend_from_slice(&vlr("LASF_Projection", 34735, "GeoKeyDirectory", &data));
                vlr_count += 1;
            } else {
                notes.push(format!(
                    "CRS {crs} does not fit the LAS GeoKey EPSG field and was not \
                     written to the LAS file (it is in the report)"
                ));
            }
        } else {
            let mut data = crs.as_bytes().to_vec();
            data.push(0);
            vlrs.extend_from_slice(&vlr("LASF_Projection", 2112, "WKT CRS", &data));
            vlr_count += 1;
            wkt_crs = true;
        }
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
