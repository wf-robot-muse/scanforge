//! ASTM E57 read/write (hand-written, zero dependencies).
//!
//! Writer: 48-byte file header (`ASTM-E57`, version, physical
//! length, XML offset/length, 1024-byte page size), page CRC-32C
//! checksums on every page, an XML section (`e57Root` / `data3D` /
//! CompressedVector prototype with cartesian doubles, color,
//! intensity, classification, GPS time, normals, texture
//! coordinates, alpha, and scalar fields as custom prototype
//! fields; pose, cartesian bounds, `coordinateMetadata` CRS), and
//! a binary CompressedVector section: section header, data packets
//! (one bytestream per prototype field, integers bit-packed), and
//! an index packet tree.
//!
//! Reader: header + XML (capped, `DOCTYPE`/`ENTITY` rejected, no
//! external entities), prototype fields (Float single/double,
//! Integer, ScaledInteger, String named-not-carried), index-tree
//! traversal to data packets, cartesian or spherical coordinates,
//! color/intensity/classification/GPS/normals, invalid-state
//! fields honored, pose applied, multiple `data3D` scans merged,
//! `images2D` counted as cameras. Unknown numeric prototype fields
//! are preserved as scalar fields rather than failing; unsupported
//! shapes are named in the scene notes. This covers ScanForge's
//! own files and straightforward spec files (single-codec
//! CompressedVector, the ASTM prototype field set); exotic codecs
//! in the `codecs` vector are reported, not decoded.
//!
//! E57 coordinates are meters by specification: the writer scales
//! a scene with known non-meter declared units to true meters (and
//! reports the scale), and warns when units are unknown. Page
//! CRC-32C checksums are stored big-endian, the CompressedVector
//! `fileOffset`/`recordCount` are XML attributes, data packets are
//! padded to a multiple of 4 bytes, and index packets use the spec
//! form (type 0, 16-byte header, entries of starting record +
//! physical offset). The reader also accepts ScanForge v1.2-and-
//! earlier files (little-endian CRCs, child-element
//! fileOffset/recordCount, unpadded data packets, type-2 index
//! packets with record-count entries) so old outputs stay readable.

use crate::error::{PlyError, Result};
use crate::model::{
    clean_comment, crs_from_comments, fmt_f64, scalar_union, Scene, SceneVertex, MAX_SCENE_VERTICES,
};
use crate::units::Unit;

const PAGE_SIZE: usize = 1024;
const PAGE_PAYLOAD: usize = PAGE_SIZE - 4;
const MAX_XML_BYTES: usize = 64 << 20;
const MAX_XML_NODES: usize = 200_000;

// ---------------------------------------------------------------------------
// CRC-32C (Castagnoli), the E57 page checksum
// ---------------------------------------------------------------------------

const CRC32C_TABLE: [u32; 256] = {
    let mut table = [0u32; 256];
    let mut i = 0;
    while i < 256 {
        let mut crc = i as u32;
        let mut bit = 0;
        while bit < 8 {
            crc = if crc & 1 != 0 {
                (crc >> 1) ^ 0x82F6_3B78
            } else {
                crc >> 1
            };
            bit += 1;
        }
        table[i] = crc;
        i += 1;
    }
    table
};

/// CRC-32C of `data` (reflected, init/xorout 0xFFFFFFFF).
pub fn crc32c(data: &[u8]) -> u32 {
    let mut crc = 0xFFFF_FFFFu32;
    for &byte in data {
        crc = CRC32C_TABLE[((crc ^ byte as u32) & 0xFF) as usize] ^ (crc >> 8);
    }
    crc ^ 0xFFFF_FFFF
}

fn logical_to_physical(logical: usize) -> usize {
    logical + 4 * (logical / PAGE_PAYLOAD)
}

// ---------------------------------------------------------------------------
// Prototype fields
// ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
enum FieldKind {
    Float64,
    Float32,
    Integer {
        min: i64,
        max: i64,
    },
    ScaledInteger {
        min: i64,
        max: i64,
        scale: f64,
        offset: f64,
    },
    Text,
}

impl FieldKind {
    fn bits(&self) -> usize {
        match self {
            FieldKind::Float64 => 64,
            FieldKind::Float32 => 32,
            FieldKind::Integer { min, max } | FieldKind::ScaledInteger { min, max, .. } => {
                let range = (*max as i128 - *min as i128).max(0) as u128;
                if range == 0 {
                    0
                } else {
                    (128 - range.leading_zeros()) as usize
                }
            }
            FieldKind::Text => 0,
        }
    }
    /// Encoded byte length for `count` records (text: unknown, 0).
    fn byte_len(&self, count: usize) -> usize {
        match self {
            FieldKind::Float64 => count * 8,
            FieldKind::Float32 => count * 4,
            FieldKind::Integer { .. } | FieldKind::ScaledInteger { .. } => {
                (count * self.bits()).div_ceil(8)
            }
            FieldKind::Text => 0,
        }
    }
}

#[derive(Debug, Clone)]
struct Field {
    name: String,
    kind: FieldKind,
}

// ---------------------------------------------------------------------------
// Writer
// ---------------------------------------------------------------------------

/// Serialize a scene's points as E57. Faces cannot be carried by
/// E57 (the hub reports that); vertices become the point cloud.
/// Coordinates are scaled to true meters when the declared units
/// are a known non-meter unit. Returns bytes plus honest-limit
/// notes.
pub fn write_e57(scene: &Scene) -> (Vec<u8>, Vec<String>) {
    let (scene, scale_note) = scene.meters_cow("E57");
    let (bytes, mut notes) = write_e57_meters(&scene);
    if let Some(note) = scale_note {
        notes.insert(0, note);
    }
    (bytes, notes)
}

fn write_e57_meters(scene: &Scene) -> (Vec<u8>, Vec<String>) {
    let mut notes = Vec::new();
    let count = scene.vertices.len();
    let has_color = scene.has_vertex_color();
    let has_alpha = scene
        .vertices
        .iter()
        .any(|v| v.color.map(|c| c[3] < 255).unwrap_or(false));
    let has_normal = scene.has_normals();
    let has_uv = scene.vertices.iter().any(|v| v.uv.is_some());
    let has_intensity = scene.has_intensity();
    let has_class = scene.vertices.iter().any(|v| v.classification.is_some());
    let has_gps = scene.has_gps();
    let scalars = scalar_union(scene.vertices.iter().map(|v| &v.scalars));

    let mut fields: Vec<Field> = vec![
        field("cartesianX", FieldKind::Float64),
        field("cartesianY", FieldKind::Float64),
        field("cartesianZ", FieldKind::Float64),
    ];
    if has_color {
        for name in ["colorRed", "colorGreen", "colorBlue"] {
            fields.push(field(name, FieldKind::Integer { min: 0, max: 255 }));
        }
    }
    if has_alpha {
        fields.push(field("alpha", FieldKind::Integer { min: 0, max: 255 }));
    }
    if has_normal {
        for name in ["normalX", "normalY", "normalZ"] {
            fields.push(field(name, FieldKind::Float64));
        }
    }
    if has_intensity {
        fields.push(field("intensity", FieldKind::Float64));
    }
    if has_class {
        let values = scene.classification_values();
        let min = values.first().copied().unwrap_or(0);
        let max = values.last().copied().unwrap_or(0);
        fields.push(field("classification", FieldKind::Integer { min, max }));
    }
    if has_gps {
        fields.push(field("gpsTime", FieldKind::Float64));
    }
    if has_uv {
        fields.push(field("textureU", FieldKind::Float64));
        fields.push(field("textureV", FieldKind::Float64));
    }
    let mut scalar_field_names: Vec<(String, String)> = Vec::new();
    for name in &scalars {
        let xml_name = unique_field_name(name, &fields);
        scalar_field_names.push((name.clone(), xml_name.clone()));
        fields.push(field(&xml_name, FieldKind::Float64));
    }
    if !scalars.is_empty() {
        notes.push(format!(
            "scalar fields ({}) are stored as custom E57 prototype fields; \
             other E57 readers may ignore fields they do not know",
            scalars.join(", ")
        ));
    }

    // Value extractor per field, aligned with `fields`.
    let value_of = |field_name: &str, v: &SceneVertex| -> f64 {
        match field_name {
            "cartesianX" => v.pos[0],
            "cartesianY" => v.pos[1],
            "cartesianZ" => v.pos[2],
            "colorRed" => v.color.map(|c| c[0]).unwrap_or(255) as f64,
            "colorGreen" => v.color.map(|c| c[1]).unwrap_or(255) as f64,
            "colorBlue" => v.color.map(|c| c[2]).unwrap_or(255) as f64,
            "alpha" => v.color.map(|c| c[3]).unwrap_or(255) as f64,
            "normalX" => v.normal.map(|n| n[0]).unwrap_or(0.0),
            "normalY" => v.normal.map(|n| n[1]).unwrap_or(0.0),
            "normalZ" => v.normal.map(|n| n[2]).unwrap_or(0.0),
            "intensity" => v.intensity.unwrap_or(0.0),
            "classification" => v.classification.unwrap_or(0) as f64,
            "gpsTime" => v.gps_time.unwrap_or(0.0),
            "textureU" => v.uv.map(|uv| uv[0]).unwrap_or(0.0),
            "textureV" => v.uv.map(|uv| uv[1]).unwrap_or(0.0),
            other => scalar_field_names
                .iter()
                .find(|(_, xml)| xml == other)
                .map(|(name, _)| crate::model::scalar_value(&v.scalars, name))
                .unwrap_or(0.0),
        }
    };

    // Packet sizing: packet logical length must fit u16.
    let per_point: usize = fields
        .iter()
        .map(|f| f.kind.bits().div_ceil(8).max(1))
        .sum();
    let packet_header = 6 + 2 * fields.len();
    let chunk = ((65536usize.saturating_sub(packet_header)) / per_point.max(1)).clamp(1, 65_536);

    // Build data packets (logical bytes) with record counts.
    let mut data_packets: Vec<(Vec<u8>, u64)> = Vec::new();
    let mut start = 0usize;
    while start < count {
        let n = chunk.min(count - start);
        let buffers: Vec<Vec<u8>> = fields
            .iter()
            .map(|f| encode_field(f, &scene.vertices[start..start + n], &value_of))
            .collect();
        let unpadded_len = packet_header + buffers.iter().map(|b| b.len()).sum::<usize>();
        // Spec: data packets are padded to a multiple of 4 bytes;
        // packetLogicalLengthMinus1 covers the padding.
        let packet_len = unpadded_len.div_ceil(4) * 4;
        debug_assert!(packet_len <= 65536);
        let mut packet = Vec::with_capacity(packet_len);
        packet.push(1); // data packet
        packet.push(0); // flags
        packet.extend_from_slice(&((packet_len - 1) as u16).to_le_bytes());
        packet.extend_from_slice(&(fields.len() as u16).to_le_bytes());
        for buffer in &buffers {
            packet.extend_from_slice(&(buffer.len() as u16).to_le_bytes());
        }
        for buffer in buffers {
            packet.extend_from_slice(&buffer);
        }
        packet.resize(packet_len, 0);
        data_packets.push((packet, n as u64));
        start += n;
    }

    // Layout in logical space: header page, binary section, XML.
    let section_start = PAGE_PAYLOAD;
    let data_start = section_start + 32;
    let mut data_offsets: Vec<usize> = Vec::new();
    let mut cursor = data_start;
    for (packet, _) in &data_packets {
        data_offsets.push(cursor);
        cursor += packet.len();
    }
    // Index tree: group entries until one root packet remains.
    // Each level's packets are laid out after the previous level.
    struct IndexPacket {
        // Spec entries: (starting record index, child logical offset).
        entries: Vec<(u64, usize)>,
        records: u64,
        level: u8,
        logical_offset: usize,
    }
    let mut levels: Vec<Vec<IndexPacket>> = Vec::new();
    let mut children: Vec<(u64, usize)> = data_packets
        .iter()
        .zip(&data_offsets)
        .map(|((_, records), offset)| (*records, *offset))
        .collect();
    if children.is_empty() {
        // Zero points: one empty index packet, no data packets.
        levels.push(vec![IndexPacket {
            entries: Vec::new(),
            records: 0,
            level: 0,
            logical_offset: cursor,
        }]);
        cursor += 16;
    }
    let mut level = 0u8;
    while levels.is_empty() || levels.last().map(|packets| packets.len()) != Some(1) {
        let mut packets: Vec<IndexPacket> = Vec::new();
        let mut group_start = 0u64;
        for group in children.chunks(1000) {
            let mut entries = Vec::with_capacity(group.len());
            let mut start_record = group_start;
            for (records, offset) in group {
                entries.push((start_record, *offset));
                start_record += records;
            }
            packets.push(IndexPacket {
                entries,
                records: group.iter().map(|(records, _)| *records).sum(),
                level,
                logical_offset: cursor,
            });
            cursor += 16 + group.len() * 16;
            group_start = start_record;
        }
        children = packets
            .iter()
            .map(|packet| (packet.records, packet.logical_offset))
            .collect();
        let single = packets.len() == 1;
        levels.push(packets);
        if single {
            break;
        }
        level += 1;
    }
    let root_index_offset = levels
        .last()
        .and_then(|packets| packets.first())
        .map(|packet| packet.logical_offset)
        .unwrap_or(data_start);
    let section_logical_length = cursor - section_start;

    // XML (needs physical offsets, which are now known).
    let xml_start_logical = cursor.div_ceil(PAGE_PAYLOAD) * PAGE_PAYLOAD;
    let xml = build_xml(scene, &fields, count, logical_to_physical(section_start));
    let xml_bytes = xml.as_bytes();
    let total_logical = xml_start_logical + xml_bytes.len();
    let padded_logical = total_logical.div_ceil(PAGE_PAYLOAD) * PAGE_PAYLOAD;
    let file_physical_length = padded_logical + 4 * (padded_logical / PAGE_PAYLOAD);

    // Assemble logical stream.
    let mut logical = vec![0u8; padded_logical];
    logical[0..8].copy_from_slice(b"ASTM-E57");
    put_u32(&mut logical, 8, 1);
    put_u32(&mut logical, 12, 0);
    put_u64(&mut logical, 16, file_physical_length as u64);
    put_u64(
        &mut logical,
        24,
        logical_to_physical(xml_start_logical) as u64,
    );
    put_u64(&mut logical, 32, xml_bytes.len() as u64);
    put_u64(&mut logical, 40, PAGE_SIZE as u64);
    // Binary section header.
    logical[section_start] = 1;
    put_u64(
        &mut logical,
        section_start + 8,
        section_logical_length as u64,
    );
    put_u64(
        &mut logical,
        section_start + 16,
        logical_to_physical(data_start) as u64,
    );
    put_u64(
        &mut logical,
        section_start + 24,
        logical_to_physical(root_index_offset) as u64,
    );
    for ((packet, _), offset) in data_packets.iter().zip(&data_offsets) {
        logical[*offset..*offset + packet.len()].copy_from_slice(packet);
    }
    for packets in &levels {
        for packet in packets {
            let at = packet.logical_offset;
            // Spec index packet: type 0, 16-byte header (type,
            // flags, packetLogicalLengthMinus1, entryCount,
            // indexLevel, 9 reserved bytes), then 16-byte entries
            // of (starting record index, physical offset).
            let packet_len = 16 + packet.entries.len() * 16;
            logical[at] = 0; // index packet
            logical[at + 1] = 0;
            put_u16(&mut logical, at + 2, (packet_len - 1) as u16);
            put_u16(&mut logical, at + 4, packet.entries.len() as u16);
            logical[at + 6] = packet.level;
            for (i, (starting_record, child_offset)) in packet.entries.iter().enumerate() {
                put_u64(&mut logical, at + 16 + i * 16, *starting_record);
                put_u64(
                    &mut logical,
                    at + 24 + i * 16,
                    logical_to_physical(*child_offset) as u64,
                );
            }
        }
    }
    logical[xml_start_logical..xml_start_logical + xml_bytes.len()].copy_from_slice(xml_bytes);

    // Insert page CRCs.
    let mut out = Vec::with_capacity(file_physical_length);
    for page in logical.chunks(PAGE_PAYLOAD) {
        out.extend_from_slice(page);
        // Spec: the page CRC-32C is stored big-endian.
        out.extend_from_slice(&crc32c(page).to_be_bytes());
    }
    debug_assert_eq!(out.len(), file_physical_length);
    (out, notes)
}

fn field(name: &str, kind: FieldKind) -> Field {
    Field {
        name: name.to_string(),
        kind,
    }
}

fn unique_field_name(name: &str, existing: &[Field]) -> String {
    let mut clean: String = name
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.') {
                c
            } else {
                '_'
            }
        })
        .take(128)
        .collect();
    if clean.is_empty()
        || clean
            .chars()
            .next()
            .map(|c| !(c.is_ascii_alphabetic() || c == '_'))
            .unwrap_or(true)
    {
        clean = format!("field_{clean}");
    }
    if existing.iter().any(|f| f.name == clean) {
        clean = format!("scalar_{clean}");
    }
    let mut candidate = clean.clone();
    let mut suffix = 2;
    while existing.iter().any(|f| f.name == candidate) {
        candidate = format!("{clean}_{suffix}");
        suffix += 1;
    }
    candidate
}

fn encode_field(
    field: &Field,
    vertices: &[SceneVertex],
    value_of: &impl Fn(&str, &SceneVertex) -> f64,
) -> Vec<u8> {
    match &field.kind {
        FieldKind::Float64 => {
            let mut out = Vec::with_capacity(vertices.len() * 8);
            for v in vertices {
                out.extend_from_slice(&value_of(&field.name, v).to_le_bytes());
            }
            out
        }
        FieldKind::Float32 => {
            let mut out = Vec::with_capacity(vertices.len() * 4);
            for v in vertices {
                out.extend_from_slice(&(value_of(&field.name, v) as f32).to_le_bytes());
            }
            out
        }
        FieldKind::Integer { min, max } => {
            let bits = field.kind.bits();
            let mut out = vec![0u8; (vertices.len() * bits).div_ceil(8)];
            for (i, v) in vertices.iter().enumerate() {
                let raw = (value_of(&field.name, v).round() as i64).clamp(*min, *max);
                let packed = (raw - *min) as u128;
                write_bits(&mut out, i * bits, bits, packed);
            }
            out
        }
        FieldKind::ScaledInteger { .. } | FieldKind::Text => Vec::new(),
    }
}

/// LSB-first bit packing (E57 integer bytestream order).
fn write_bits(out: &mut [u8], bit_offset: usize, bits: usize, value: u128) {
    for bit in 0..bits {
        if (value >> bit) & 1 == 1 {
            let at = bit_offset + bit;
            out[at / 8] |= 1 << (at % 8);
        }
    }
}

fn read_bits(data: &[u8], bit_offset: usize, bits: usize) -> u128 {
    let mut value = 0u128;
    for bit in 0..bits {
        let at = bit_offset + bit;
        if at / 8 < data.len() && (data[at / 8] >> (at % 8)) & 1 == 1 {
            value |= 1 << bit;
        }
    }
    value
}

fn build_xml(scene: &Scene, fields: &[Field], count: usize, section_physical: usize) -> String {
    let root_guid = make_guid(scene, "root");
    let scan_guid = make_guid(scene, "scan");
    let creation = creation_datetime_xml();
    let mut description_lines: Vec<String> = Vec::new();
    if let Some(unit) = scene.declared_units {
        description_lines.push(format!("units: {}", unit.name()));
    }
    for comment in scene.comments.iter().take(100) {
        description_lines.push(clean_comment(comment));
    }
    let description = description_lines.join("\n");
    let (min, max) = scene.bounds().unwrap_or(([0.0; 3], [0.0; 3]));
    let mut prototype = String::new();
    for f in fields {
        prototype += &match &f.kind {
            FieldKind::Float64 => {
                format!("<{} type=\"Float\" precision=\"double\"/>\n", f.name)
            }
            FieldKind::Float32 => {
                format!("<{} type=\"Float\" precision=\"single\"/>\n", f.name)
            }
            FieldKind::Integer { min, max } => format!(
                "<{} type=\"Integer\" minimum=\"{min}\" maximum=\"{max}\"/>\n",
                f.name
            ),
            FieldKind::ScaledInteger {
                min,
                max,
                scale,
                offset,
            } => format!(
                "<{} type=\"ScaledInteger\" minimum=\"{min}\" maximum=\"{max}\" \
                 scale=\"{}\" offset=\"{}\"/>\n",
                f.name,
                fmt_f64(*scale),
                fmt_f64(*offset)
            ),
            FieldKind::Text => format!("<{} type=\"String\"/>\n", f.name),
        };
    }
    let crs_part = scene
        .crs
        .as_ref()
        .map(|crs| {
            format!(
                "<coordinateMetadata type=\"String\"><![CDATA[{}]]></coordinateMetadata>\n",
                cdata(crs)
            )
        })
        .unwrap_or_default();
    format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n\
         <e57Root type=\"Structure\" xmlns=\"http://www.astm.org/COMMIT/E57/2010-e57-v1.0\">\n\
         <formatName type=\"String\"><![CDATA[ASTM E57 3D Imaging Data File]]></formatName>\n\
         <guid type=\"String\"><![CDATA[{root_guid}]]></guid>\n\
         <versionMajor type=\"Integer\">1</versionMajor>\n\
         <versionMinor type=\"Integer\">0</versionMinor>\n\
         <e57LibraryVersion type=\"String\"><![CDATA[ScanForge {version}]]></e57LibraryVersion>\n\
         {creation}\
         {crs_part}\
         <data3D type=\"Vector\" allowHeterogeneousChildren=\"1\">\n\
         <vectorChild type=\"Structure\">\n\
         <guid type=\"String\"><![CDATA[{scan_guid}]]></guid>\n\
         <name type=\"String\"><![CDATA[ScanForge]]></name>\n\
         <description type=\"String\"><![CDATA[{description}]]></description>\n\
         {creation}\
         <points type=\"CompressedVector\" fileOffset=\"{section_physical}\" recordCount=\"{count}\">\n\
         <prototype type=\"Structure\">\n{prototype}</prototype>\n\
         <codecs type=\"Vector\" allowHeterogeneousChildren=\"1\"/>\n\
         </points>\n\
         <pose type=\"Structure\">\n\
         <rotation type=\"Structure\"><w type=\"Float\">1</w><x type=\"Float\">0</x><y type=\"Float\">0</y><z type=\"Float\">0</z></rotation>\n\
         <translation type=\"Structure\"><x type=\"Float\">0</x><y type=\"Float\">0</y><z type=\"Float\">0</z></translation>\n\
         </pose>\n\
         <cartesianBounds type=\"Structure\">\
         <xMinimum type=\"Float\">{}</xMinimum><xMaximum type=\"Float\">{}</xMaximum>\
         <yMinimum type=\"Float\">{}</yMinimum><yMaximum type=\"Float\">{}</yMaximum>\
         <zMinimum type=\"Float\">{}</zMinimum><zMaximum type=\"Float\">{}</zMaximum>\
         </cartesianBounds>\n\
         </vectorChild>\n\
         </data3D>\n\
         </e57Root>\n",
        fmt_f64(min[0]),
        fmt_f64(max[0]),
        fmt_f64(min[1]),
        fmt_f64(max[1]),
        fmt_f64(min[2]),
        fmt_f64(max[2]),
        version = crate::VERSION,
        description = cdata(&description),
    )
}

fn cdata(text: &str) -> String {
    text.replace("]]>", "] ]>")
}

fn make_guid(scene: &Scene, salt: &str) -> String {
    // FNV-1a over shape facts, the root/scan salt, wall-clock time,
    // and a process counter, so root and scan GUIDs differ and
    // separate files do not collide. GUIDs only need to be unique
    // identifiers, not cryptographic.
    static COUNTER: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let mut hash = 0xcbf2_9ce4_8422_2325u64;
    let mut mix = |bytes: &[u8]| {
        for &byte in bytes {
            hash ^= byte as u64;
            hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
        }
    };
    mix(salt.as_bytes());
    mix(COUNTER
        .fetch_add(1, std::sync::atomic::Ordering::Relaxed)
        .to_le_bytes()
        .as_slice());
    if let Ok(elapsed) = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH) {
        mix(elapsed.as_nanos().to_le_bytes().as_slice());
    }
    mix(scene.vertices.len().to_le_bytes().as_slice());
    mix(scene.faces.len().to_le_bytes().as_slice());
    for v in scene.vertices.iter().step_by(997).take(64) {
        for coordinate in v.pos {
            mix(coordinate.to_le_bytes().as_slice());
        }
    }
    let a = hash;
    let b = hash.rotate_left(32) ^ 0x9e37_79b9_7f4a_7c15;
    format!(
        "{{{:08x}-{:04x}-{:04x}-{:04x}-{:012x}}}",
        (a >> 32) as u32,
        (a >> 16) as u16,
        a as u16,
        (b >> 48) as u16,
        b & 0xFFFF_FFFF_FFFF
    )
}

/// `<creationDateTime>` element with the current time as GPS time
/// (seconds since 1980-01-06T00:00 UTC, including the 18 leap
/// seconds accumulated through 2017), not atomic-clock referenced.
fn creation_datetime_xml() -> String {
    let unix_seconds = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs_f64())
        .unwrap_or(0.0);
    let gps_seconds = unix_seconds - 315_964_800.0 + 18.0;
    format!(
        "<creationDateTime type=\"Structure\">\
         <dateTimeValue type=\"Float\">{}</dateTimeValue>\
         <isAtomicClockReferenced type=\"Integer\">0</isAtomicClockReferenced>\
         </creationDateTime>\n",
        fmt_f64(gps_seconds)
    )
}

// ---------------------------------------------------------------------------
// Reader
// ---------------------------------------------------------------------------

#[derive(Debug, Default)]
struct XmlNode {
    name: String,
    attrs: Vec<(String, String)>,
    children: Vec<XmlNode>,
    text: String,
}

impl XmlNode {
    fn attr(&self, name: &str) -> Option<&str> {
        self.attrs
            .iter()
            .find(|(k, _)| k == name)
            .map(|(_, v)| v.as_str())
    }
    fn child(&self, name: &str) -> Option<&XmlNode> {
        self.children.iter().find(|c| c.name == name)
    }
    fn children_named<'a>(&'a self, name: &'a str) -> impl Iterator<Item = &'a XmlNode> + 'a {
        self.children.iter().filter(move |c| c.name == name)
    }
    fn find_all<'a>(&'a self, name: &'a str, out: &mut Vec<&'a XmlNode>) {
        if self.name == name {
            out.push(self);
        }
        for child in &self.children {
            child.find_all(name, out);
        }
    }
    fn text_trimmed(&self) -> &str {
        self.text.trim()
    }
    fn number(&self) -> Option<f64> {
        self.text_trimmed().parse().ok()
    }
}

/// Logical-stream reader over the paged physical file.
struct Paged<'a> {
    bytes: &'a [u8],
    page_size: usize,
    payload: usize,
    label: &'a str,
}

impl<'a> Paged<'a> {
    fn physical_to_logical(&self, physical: usize) -> Result<usize> {
        let page = physical / self.page_size;
        let within = physical % self.page_size;
        if within >= self.payload {
            return Err(PlyError::invalid_input(format!(
                "{} E57 offset {physical} lands in a page checksum, not in data. \
                 The file is corrupt.",
                self.label
            )));
        }
        Ok(page * self.payload + within)
    }
    fn read_logical(&self, logical: usize, length: usize) -> Result<Vec<u8>> {
        let mut out = Vec::with_capacity(length.min(1 << 24));
        let mut done = 0usize;
        while done < length {
            let at = logical + done;
            let page = at / self.payload;
            let within = at % self.payload;
            let take = (self.payload - within).min(length - done);
            let physical = page * self.page_size + within;
            if physical + take > self.bytes.len() {
                return Err(PlyError::truncated_input(format!(
                    "{} E57 data at logical offset {at} runs past the end of the \
                     file ({} bytes). The file is truncated.",
                    self.label,
                    self.bytes.len()
                )));
            }
            out.extend_from_slice(&self.bytes[physical..physical + take]);
            done += take;
        }
        Ok(out)
    }
}

/// Read E57 bytes into a scene (points; E57 carries no faces).
pub fn read_e57(bytes: &[u8], label: &str) -> Result<Scene> {
    if bytes.len() < PAGE_SIZE {
        return Err(PlyError::truncated_input(format!(
            "{label} is {} bytes, shorter than one E57 page (1024 bytes). The \
             file is truncated or is not really an E57 file.",
            bytes.len()
        )));
    }
    if &bytes[0..8] != b"ASTM-E57" {
        return Err(PlyError::invalid_input(format!(
            "{label} does not start with the E57 signature \"ASTM-E57\". It is \
             not an E57 file (check the extension and re-export from the source \
             application)."
        )));
    }
    let file_physical_length = u64_at(bytes, 16) as usize;
    if file_physical_length > bytes.len() {
        return Err(PlyError::truncated_input(format!(
            "{label} E57 header declares {file_physical_length} bytes but the \
             file is {} bytes. The file is truncated.",
            bytes.len()
        )));
    }
    let xml_physical_offset = u64_at(bytes, 24) as usize;
    let xml_logical_length = u64_at(bytes, 32) as usize;
    let page_size = u64_at(bytes, 40) as usize;
    if !(256..=65536).contains(&page_size) || !page_size.is_power_of_two() {
        return Err(PlyError::unsupported_input(format!(
            "{label} E57 page size is {page_size}; ScanForge reads standard \
             power-of-two page sizes (1024 in practice)."
        )));
    }
    if xml_logical_length > MAX_XML_BYTES {
        return Err(PlyError::unsupported_input(format!(
            "{label} E57 XML section is {xml_logical_length} bytes, beyond \
             ScanForge's safety limit."
        )));
    }
    let paged = Paged {
        bytes,
        page_size,
        payload: page_size - 4,
        label,
    };
    let xml_logical = paged.physical_to_logical(xml_physical_offset)?;
    let xml_bytes = paged.read_logical(xml_logical, xml_logical_length)?;
    let root = parse_xml(&xml_bytes, label)?;

    let mut scene = Scene {
        source_format: "E57".to_string(),
        // E57 coordinates are meters by specification unless the
        // scan description declares otherwise (ScanForge files do).
        declared_units: Some(Unit::Meter),
        ..Scene::default()
    };
    if let Some(node) = root.child("coordinateMetadata") {
        let text = node.text_trimmed();
        if !text.is_empty() {
            scene.crs = Some(text.chars().take(8192).collect());
        }
    }
    let mut images = Vec::new();
    root.find_all("images2D", &mut images);
    for images_node in images {
        scene.cameras += images_node.children_named("vectorChild").count();
    }
    if scene.cameras > 0 {
        scene.notes.push(format!(
            "E57 contains {} image(s)/camera(s); ScanForge counts them for \
             metadata but does not carry images through conversion",
            scene.cameras
        ));
    }

    let mut data3d_nodes = Vec::new();
    root.find_all("data3D", &mut data3d_nodes);
    let mut scans = 0usize;
    let mut fields: Vec<String> = Vec::new();
    for data3d in data3d_nodes {
        for child in data3d.children_named("vectorChild") {
            scans += 1;
            read_scan(&paged, child, label, &mut scene, &mut fields)?;
        }
    }
    if scans == 0 {
        return Err(PlyError::invalid_input(format!(
            "{label} E57 XML declares no data3D scans. There is no point data \
             to convert."
        )));
    }
    if scans > 1 {
        scene.notes.push(format!(
            "E57 contained {scans} data3D scans; they were merged into one \
             point cloud"
        ));
    }
    scene.fields = fields;
    if scene.crs.is_none() {
        scene.crs = crs_from_comments(&scene.comments);
    }
    if let Some(unit) = crate::units::declared_units_from_comments(&scene.comments) {
        scene.declared_units = Some(unit);
    }
    scene.validate(label)?;
    Ok(scene)
}

fn read_scan(
    paged: &Paged,
    scan: &XmlNode,
    label: &str,
    scene: &mut Scene,
    fields: &mut Vec<String>,
) -> Result<()> {
    if let Some(description) = scan.child("description") {
        for line in description.text.lines() {
            let line = clean_comment(line);
            if !line.is_empty() && scene.comments.len() < crate::model::MAX_COMMENTS {
                scene.comments.push(line);
            }
        }
    }
    if scene.crs.is_none() {
        if let Some(node) = scan.child("coordinateMetadata") {
            let text = node.text_trimmed();
            if !text.is_empty() {
                scene.crs = Some(text.chars().take(8192).collect());
            }
        }
    }
    let Some(points) = scan.child("points") else {
        scene
            .notes
            .push("an E57 data3D scan without points was skipped".into());
        return Ok(());
    };
    if let Some(codecs) = points.child("codecs") {
        if !codecs.children.is_empty() {
            scene.notes.push(
                "E57 points declare extension codecs; ScanForge decodes the \
                 standard CompressedVector bytestreams and may not reproduce \
                 codec-specific fields"
                    .into(),
            );
        }
    }
    // Spec form: fileOffset/recordCount are attributes of the
    // CompressedVector element. ScanForge v1.2 and earlier wrote
    // them as child elements; accept both.
    let record_count = points
        .attr("recordCount")
        .and_then(|v| v.trim().parse::<f64>().ok())
        .or_else(|| points.child("recordCount").and_then(|n| n.number()))
        .unwrap_or(0.0) as usize;
    if record_count > MAX_SCENE_VERTICES {
        return Err(PlyError::unsupported_input(format!(
            "{label} E57 scan declares {record_count} points, beyond \
             ScanForge's in-memory hub limit."
        )));
    }
    let file_offset = points
        .attr("fileOffset")
        .and_then(|v| v.trim().parse::<f64>().ok())
        .or_else(|| points.child("fileOffset").and_then(|n| n.number()))
        .ok_or_else(|| {
            PlyError::invalid_input(format!(
                "{label} E57 points have no fileOffset. The file is corrupt."
            ))
        })? as usize;
    let prototype = points.child("prototype").ok_or_else(|| {
        PlyError::invalid_input(format!(
            "{label} E57 points have no prototype. The file is corrupt."
        ))
    })?;
    let mut prototype_fields: Vec<Field> = Vec::new();
    for node in &prototype.children {
        let kind = match node.attr("type").unwrap_or("") {
            "Float" => {
                if node.attr("precision") == Some("single") {
                    FieldKind::Float32
                } else {
                    FieldKind::Float64
                }
            }
            "Integer" => FieldKind::Integer {
                min: node
                    .attr("minimum")
                    .and_then(|v| v.parse().ok())
                    .unwrap_or(0),
                max: node
                    .attr("maximum")
                    .and_then(|v| v.parse().ok())
                    .unwrap_or(0),
            },
            "ScaledInteger" => FieldKind::ScaledInteger {
                min: node
                    .attr("minimum")
                    .and_then(|v| v.parse().ok())
                    .unwrap_or(0),
                max: node
                    .attr("maximum")
                    .and_then(|v| v.parse().ok())
                    .unwrap_or(0),
                scale: node
                    .attr("scale")
                    .and_then(|v| v.parse().ok())
                    .unwrap_or(1.0),
                offset: node
                    .attr("offset")
                    .and_then(|v| v.parse().ok())
                    .unwrap_or(0.0),
            },
            "String" => FieldKind::Text,
            other => {
                scene.notes.push(format!(
                    "E57 prototype field \"{}\" has unsupported type \"{other}\" \
                     and was not carried",
                    node.name
                ));
                FieldKind::Text
            }
        };
        if !fields.contains(&node.name) {
            fields.push(node.name.clone());
        }
        prototype_fields.push(Field {
            name: node.name.clone(),
            kind,
        });
    }
    if prototype_fields.len() > 512 {
        return Err(PlyError::unsupported_input(format!(
            "{label} E57 prototype declares {} fields, beyond ScanForge's \
             safety limit.",
            prototype_fields.len()
        )));
    }

    // Binary section header.
    let section_logical = paged.physical_to_logical(file_offset)?;
    let header = paged.read_logical(section_logical, 32)?;
    if header[0] != 1 {
        return Err(PlyError::invalid_input(format!(
            "{label} E57 binary section at {file_offset} has section id {}, \
             expected 1 (CompressedVector). The file is corrupt.",
            header[0]
        )));
    }
    let section_length = u64_at(&header, 8) as usize;
    let index_physical = u64_at(&header, 24) as usize;

    // Data packets via the index tree, with a sequential fallback.
    let mut packets: Vec<(usize, usize)> = Vec::new(); // (physical, records)
    collect_index(paged, index_physical, 0, record_count, &mut packets, label)?;
    if packets.is_empty() && record_count > 0 {
        // Sequential scan of the section.
        let data_physical = u64_at(&header, 16) as usize;
        let mut logical = paged.physical_to_logical(data_physical)?;
        let section_end = section_logical + section_length;
        let mut remaining = record_count;
        while remaining > 0 && logical + 6 <= section_end {
            let packet_header = paged.read_logical(logical, 6)?;
            let packet_length = u16_at(&packet_header, 2) as usize + 1;
            if packet_length < 6 {
                break;
            }
            if packet_header[0] == 1 {
                packets.push((logical_to_physical_paged(paged, logical), remaining));
                remaining = 0;
            }
            logical += packet_length;
        }
    }

    // Pose transform.
    let (rotation, translation) = pose_of(scan);

    let mut decoded = 0usize;
    let mut invalid_skipped = 0usize;
    for (packet_physical, packet_records) in packets {
        if decoded >= record_count {
            break;
        }
        let records = packet_records.min(record_count - decoded);
        let values = decode_packet(paged, packet_physical, &prototype_fields, records, label)?;
        for i in 0..records {
            let get = |name: &str| -> Option<f64> {
                prototype_fields
                    .iter()
                    .position(|f| f.name == name)
                    .and_then(|index| values.get(index))
                    .and_then(|column| column.get(i).copied())
            };
            if get("cartesianInvalidState")
                .map(|v| v != 0.0)
                .unwrap_or(false)
                || get("sphericalInvalidState")
                    .map(|v| v != 0.0)
                    .unwrap_or(false)
                || get("isInvalid").map(|v| v != 0.0).unwrap_or(false)
            {
                invalid_skipped += 1;
                continue;
            }
            let pos = match (get("cartesianX"), get("cartesianY"), get("cartesianZ")) {
                (Some(x), Some(y), Some(z)) => [x, y, z],
                _ => match (
                    get("sphericalRange"),
                    get("sphericalAzimuth"),
                    get("sphericalElevation"),
                ) {
                    (Some(range), Some(azimuth), Some(elevation)) => [
                        range * elevation.cos() * azimuth.cos(),
                        range * elevation.cos() * azimuth.sin(),
                        range * elevation.sin(),
                    ],
                    _ => {
                        return Err(PlyError::unsupported_input(format!(
                            "{label} E57 prototype has neither cartesian nor \
                             spherical coordinates; ScanForge cannot place its \
                             points."
                        )))
                    }
                },
            };
            let pos = apply_pose(rotation, translation, pos);
            let color = match (get("colorRed"), get("colorGreen"), get("colorBlue")) {
                (Some(r), Some(g), Some(b))
                    if get("colorInvalidState").map(|v| v == 0.0).unwrap_or(true) =>
                {
                    let channel = |value: f64| -> u8 {
                        if value <= 1.0 && value.fract() != 0.0 {
                            (value.clamp(0.0, 1.0) * 255.0).round() as u8
                        } else {
                            value.clamp(0.0, 255.0).round() as u8
                        }
                    };
                    Some([
                        channel(r),
                        channel(g),
                        channel(b),
                        get("alpha")
                            .map(|a| a.clamp(0.0, 255.0).round() as u8)
                            .unwrap_or(255),
                    ])
                }
                _ => None,
            };
            let normal = match (get("normalX"), get("normalY"), get("normalZ")) {
                (Some(x), Some(y), Some(z)) => {
                    Some(apply_pose(rotation, [0.0, 0.0, 0.0], [x, y, z]))
                }
                _ => None,
            };
            let uv = match (get("textureU"), get("textureV")) {
                (Some(u), Some(v)) => Some([u, v]),
                _ => None,
            };
            let mut vertex = SceneVertex {
                pos,
                color,
                normal,
                uv,
                classification: get("classification").map(|v| v.round() as i64),
                intensity: if get("intensityInvalidState")
                    .map(|v| v == 0.0)
                    .unwrap_or(true)
                {
                    get("intensity")
                } else {
                    None
                },
                gps_time: get("gpsTime").or_else(|| get("timeStamp")),
                ..SceneVertex::default()
            };
            // Unknown numeric fields become scalar fields.
            for (index, f) in prototype_fields.iter().enumerate() {
                if is_known_field(&f.name) || matches!(f.kind, FieldKind::Text) {
                    continue;
                }
                if let Some(value) = values.get(index).and_then(|column| column.get(i).copied()) {
                    vertex.scalars.push((f.name.clone(), value));
                }
            }
            scene.vertices.push(vertex);
            if scene.vertices.len() > MAX_SCENE_VERTICES {
                return Err(PlyError::unsupported_input(format!(
                    "{label} E57 exceeds ScanForge's in-memory hub point limit."
                )));
            }
        }
        decoded += records;
    }
    if decoded < record_count {
        return Err(PlyError::truncated_input(format!(
            "{label} E57 scan declares {record_count} points but its packets \
             hold {decoded}. The file is truncated or uses an unsupported \
             CompressedVector layout."
        )));
    }
    if invalid_skipped > 0 {
        scene.notes.push(format!(
            "{invalid_skipped} E57 points marked invalid were skipped"
        ));
    }
    let text_fields: Vec<&str> = prototype_fields
        .iter()
        .filter(|f| matches!(f.kind, FieldKind::Text))
        .map(|f| f.name.as_str())
        .collect();
    if !text_fields.is_empty() {
        scene.notes.push(format!(
            "E57 text prototype field(s) {} are not carried",
            text_fields.join(", ")
        ));
    }
    Ok(())
}

fn is_known_field(name: &str) -> bool {
    matches!(
        name,
        "cartesianX"
            | "cartesianY"
            | "cartesianZ"
            | "cartesianInvalidState"
            | "sphericalRange"
            | "sphericalAzimuth"
            | "sphericalElevation"
            | "sphericalInvalidState"
            | "colorRed"
            | "colorGreen"
            | "colorBlue"
            | "colorInvalidState"
            | "alpha"
            | "normalX"
            | "normalY"
            | "normalZ"
            | "intensity"
            | "intensityInvalidState"
            | "classification"
            | "gpsTime"
            | "timeStamp"
            | "isTimeStampInvalid"
            | "textureU"
            | "textureV"
            | "isInvalid"
            | "rowIndex"
            | "columnIndex"
            | "returnIndex"
            | "returnCount"
    )
}

fn logical_to_physical_paged(paged: &Paged, logical: usize) -> usize {
    logical + 4 * (logical / paged.payload)
}

/// Walk the index packet tree collecting (data packet physical
/// offset, record count) in order. `total_records` is the record
/// count of the subtree this packet indexes (the scan recordCount
/// at the root), needed to size the last spec-form entry.
///
/// Two forms are accepted: the spec form (packet type 0, 16-byte
/// header, entries of starting-record-index + physical offset)
/// and the ScanForge v1.2-and-earlier form (packet type 2, 8-byte
/// header, entries of record-count + physical offset).
fn collect_index(
    paged: &Paged,
    packet_physical: usize,
    depth: usize,
    total_records: usize,
    out: &mut Vec<(usize, usize)>,
    label: &str,
) -> Result<()> {
    if depth > 16 || packet_physical == 0 {
        return Ok(());
    }
    let logical = match paged.physical_to_logical(packet_physical) {
        Ok(logical) => logical,
        Err(_) => return Ok(()),
    };
    let header = match paged.read_logical(logical, 8) {
        Ok(header) => header,
        Err(_) => return Ok(()),
    };
    let (header_len, spec_form) = match header[0] {
        0 => (16usize, true),
        2 => (8usize, false),
        _ => return Ok(()),
    };
    let entry_count = u16_at(&header, 4) as usize;
    let level = header[6];
    if entry_count > 100_000 {
        return Err(PlyError::invalid_input(format!(
            "{label} E57 index packet declares {entry_count} entries. The file \
             is corrupt."
        )));
    }
    let entries = paged.read_logical(logical + header_len, entry_count * 16)?;
    // Resolve each entry to (child physical offset, record count).
    let mut resolved: Vec<(usize, usize)> = Vec::with_capacity(entry_count);
    if spec_form {
        let mut previous_start: Option<u64> = None;
        for i in 0..entry_count {
            let start = u64_at(&entries, i * 16);
            let child = u64_at(&entries, i * 16 + 8) as usize;
            if let Some(previous) = previous_start {
                if start < previous {
                    return Err(PlyError::invalid_input(format!(
                        "{label} E57 index packet entry {i} starts at record \
                         {start}, before the previous entry's record {previous}. \
                         The file is corrupt."
                    )));
                }
                let records = (start - previous) as usize;
                if let Some(last) = resolved.last_mut() {
                    last.1 = records;
                }
            }
            previous_start = Some(start);
            resolved.push((child, 0));
        }
        if let (Some(last), Some(start)) = (resolved.last_mut(), previous_start) {
            last.1 = total_records.saturating_sub(start as usize);
        }
    } else {
        for i in 0..entry_count {
            let records = u64_at(&entries, i * 16) as usize;
            let child = u64_at(&entries, i * 16 + 8) as usize;
            resolved.push((child, records));
        }
    }
    for (child, records) in resolved {
        if level == 0 {
            if records > 0 {
                out.push((child, records));
            }
        } else {
            collect_index(paged, child, depth + 1, records, out, label)?;
        }
        if out.len() > 10_000_000 {
            return Err(PlyError::unsupported_input(format!(
                "{label} E57 index declares implausibly many packets."
            )));
        }
    }
    Ok(())
}

/// Decode one data packet into per-field value columns.
fn decode_packet(
    paged: &Paged,
    packet_physical: usize,
    fields: &[Field],
    records: usize,
    label: &str,
) -> Result<Vec<Vec<f64>>> {
    let logical = paged.physical_to_logical(packet_physical)?;
    let header = paged.read_logical(logical, 6)?;
    if header[0] != 1 {
        return Err(PlyError::invalid_input(format!(
            "{label} E57 packet at {packet_physical} has type {}, expected 1 \
             (data packet). The file is corrupt or uses an unsupported layout.",
            header[0]
        )));
    }
    let packet_length = u16_at(&header, 2) as usize + 1;
    let bytestream_count = u16_at(&header, 4) as usize;
    if bytestream_count < fields.len() {
        return Err(PlyError::unsupported_input(format!(
            "{label} E57 data packet holds {bytestream_count} bytestreams for \
             a {}-field prototype; ScanForge reads packets with one bytestream \
             per prototype field.",
            fields.len()
        )));
    }
    let lengths_bytes = paged.read_logical(logical + 6, bytestream_count * 2)?;
    let mut lengths = Vec::with_capacity(bytestream_count);
    for i in 0..bytestream_count {
        lengths.push(u16_at(&lengths_bytes, i * 2) as usize);
    }
    let buffers_start = logical + 6 + bytestream_count * 2;
    let declared_total = 6 + bytestream_count * 2 + lengths.iter().sum::<usize>();
    if declared_total > packet_length + 6 {
        // Tolerate packet-length conventions that exclude the
        // header; the buffer lengths are authoritative here.
        let _ = packet_length;
    }
    let mut columns: Vec<Vec<f64>> = Vec::with_capacity(fields.len());
    let mut cursor = buffers_start;
    for (index, f) in fields.iter().enumerate() {
        let buffer_length = lengths[index];
        let buffer = paged.read_logical(cursor, buffer_length)?;
        cursor += buffer_length;
        let expected = f.kind.byte_len(records);
        if !matches!(f.kind, FieldKind::Text) && buffer_length < expected {
            return Err(PlyError::truncated_input(format!(
                "{label} E57 bytestream for \"{}\" holds {buffer_length} bytes \
                 but {records} records need {expected}. The file is truncated \
                 or corrupt.",
                f.name
            )));
        }
        let mut column = Vec::with_capacity(records);
        match &f.kind {
            FieldKind::Float64 => {
                for i in 0..records {
                    column.push(f64_at(&buffer, i * 8));
                }
            }
            FieldKind::Float32 => {
                for i in 0..records {
                    column.push(f32_at(&buffer, i * 4) as f64);
                }
            }
            FieldKind::Integer { min, .. } => {
                let bits = f.kind.bits();
                for i in 0..records {
                    let raw = read_bits(&buffer, i * bits, bits) as i128;
                    column.push((*min as i128 + raw) as f64);
                }
            }
            FieldKind::ScaledInteger {
                min, scale, offset, ..
            } => {
                let bits = f.kind.bits();
                for i in 0..records {
                    let raw = read_bits(&buffer, i * bits, bits) as i128;
                    column.push((*min as i128 + raw) as f64 * scale + offset);
                }
            }
            FieldKind::Text => {
                column.resize(records, 0.0);
            }
        }
        columns.push(column);
    }
    Ok(columns)
}

fn pose_of(scan: &XmlNode) -> ([f64; 4], [f64; 3]) {
    let mut rotation = [1.0, 0.0, 0.0, 0.0]; // w, x, y, z
    let mut translation = [0.0; 3];
    if let Some(pose) = scan.child("pose") {
        if let Some(node) = pose.child("rotation") {
            for (i, name) in ["w", "x", "y", "z"].iter().enumerate() {
                if let Some(value) = node.child(name).and_then(|n| n.number()) {
                    rotation[i] = value;
                }
            }
        }
        if let Some(node) = pose.child("translation") {
            for (i, name) in ["x", "y", "z"].iter().enumerate() {
                if let Some(value) = node.child(name).and_then(|n| n.number()) {
                    translation[i] = value;
                }
            }
        }
    }
    (rotation, translation)
}

fn apply_pose(rotation: [f64; 4], translation: [f64; 3], p: [f64; 3]) -> [f64; 3] {
    let [w, x, y, z] = rotation;
    let length = (w * w + x * x + y * y + z * z).sqrt();
    if length == 0.0 || !length.is_finite() {
        return [
            p[0] + translation[0],
            p[1] + translation[1],
            p[2] + translation[2],
        ];
    }
    let (w, x, y, z) = (w / length, x / length, y / length, z / length);
    // v' = v + 2 * q_vec x (q_vec x v + w * v)
    let uv = [
        y * p[2] - z * p[1],
        z * p[0] - x * p[2],
        x * p[1] - y * p[0],
    ];
    let uuv = [
        y * uv[2] - z * uv[1],
        z * uv[0] - x * uv[2],
        x * uv[1] - y * uv[0],
    ];
    [
        p[0] + 2.0 * (w * uv[0] + uuv[0]) + translation[0],
        p[1] + 2.0 * (w * uv[1] + uuv[1]) + translation[1],
        p[2] + 2.0 * (w * uv[2] + uuv[2]) + translation[2],
    ]
}

// ---------------------------------------------------------------------------
// Minimal XML parser (capped; DOCTYPE/ENTITY rejected)
// ---------------------------------------------------------------------------

fn parse_xml(bytes: &[u8], label: &str) -> Result<XmlNode> {
    let text = String::from_utf8_lossy(bytes);
    if text.contains("<!DOCTYPE") || text.contains("<!ENTITY") {
        return Err(PlyError::unsupported_input(format!(
            "{label} E57 XML contains a DOCTYPE/ENTITY declaration; ScanForge \
             does not expand XML entities. Re-export the E57 without a DTD."
        )));
    }
    let bytes = text.as_bytes();
    let mut pos = 0usize;
    let mut stack: Vec<XmlNode> = vec![XmlNode {
        name: "#root".to_string(),
        ..XmlNode::default()
    }];
    let mut nodes = 0usize;
    while pos < bytes.len() {
        if bytes[pos] == b'<' {
            if text[pos..].starts_with("<!--") {
                pos = find_subslice(&text[pos..], "-->")
                    .map(|end| pos + end + 3)
                    .unwrap_or(bytes.len());
                continue;
            }
            if text[pos..].starts_with("<![CDATA[") {
                let start = pos + 9;
                let end = find_subslice(&text[start..], "]]>")
                    .map(|end| start + end)
                    .unwrap_or(bytes.len());
                if let Some(top) = stack.last_mut() {
                    top.text.push_str(&text[start..end]);
                }
                pos = (end + 3).min(bytes.len());
                continue;
            }
            if text[pos..].starts_with("<?") {
                pos = find_subslice(&text[pos..], "?>")
                    .map(|end| pos + end + 2)
                    .unwrap_or(bytes.len());
                continue;
            }
            let Some(close) = text[pos..].find('>') else {
                return Err(xml_error(label, "unterminated tag"));
            };
            let inside = &text[pos + 1..pos + close];
            pos += close + 1;
            if let Some(name) = inside.strip_prefix('/') {
                let name = local_name(name.trim());
                if stack.len() <= 1 {
                    return Err(xml_error(label, "unbalanced closing tag"));
                }
                let node = stack.pop().expect("stack checked");
                if node.name != name {
                    return Err(xml_error(
                        label,
                        &format!("closing tag </{name}> does not match <{}>", node.name),
                    ));
                }
                stack.last_mut().expect("root remains").children.push(node);
                continue;
            }
            let self_closing = inside.trim_end().ends_with('/');
            let inside = inside.trim_end().trim_end_matches('/');
            let mut parts = inside.splitn(2, char::is_whitespace);
            let name = local_name(parts.next().unwrap_or("").trim());
            if name.is_empty() {
                continue;
            }
            nodes += 1;
            if nodes > MAX_XML_NODES || stack.len() > 128 {
                return Err(PlyError::unsupported_input(format!(
                    "{label} E57 XML exceeds ScanForge's safety limits (node \
                     count or nesting depth)."
                )));
            }
            let attrs = parse_attrs(parts.next().unwrap_or(""));
            let node = XmlNode {
                name,
                attrs,
                ..XmlNode::default()
            };
            if self_closing {
                stack.last_mut().expect("root remains").children.push(node);
            } else {
                stack.push(node);
            }
        } else {
            let next = text[pos..]
                .find('<')
                .map(|at| pos + at)
                .unwrap_or(bytes.len());
            let chunk = decode_entities(&text[pos..next]);
            if let Some(top) = stack.last_mut() {
                if top.text.len() < (1 << 20) {
                    top.text.push_str(&chunk);
                }
            }
            pos = next;
        }
    }
    if stack.len() != 1 {
        return Err(xml_error(label, "unclosed elements at end of XML"));
    }
    let root = stack.pop().expect("root");
    root.children
        .into_iter()
        .next()
        .ok_or_else(|| xml_error(label, "empty XML section"))
}

fn local_name(name: &str) -> String {
    name.rsplit(':').next().unwrap_or(name).to_string()
}

fn parse_attrs(text: &str) -> Vec<(String, String)> {
    let mut attrs = Vec::new();
    let bytes = text.as_bytes();
    let mut pos = 0usize;
    while pos < bytes.len() {
        while pos < bytes.len() && bytes[pos].is_ascii_whitespace() {
            pos += 1;
        }
        if pos >= bytes.len() {
            break;
        }
        let name_start = pos;
        while pos < bytes.len() && bytes[pos] != b'=' && !bytes[pos].is_ascii_whitespace() {
            pos += 1;
        }
        let name = local_name(&text[name_start..pos]);
        while pos < bytes.len() && bytes[pos].is_ascii_whitespace() {
            pos += 1;
        }
        let mut value = String::new();
        if pos < bytes.len() && bytes[pos] == b'=' {
            pos += 1;
            while pos < bytes.len() && bytes[pos].is_ascii_whitespace() {
                pos += 1;
            }
            if pos < bytes.len() && (bytes[pos] == b'"' || bytes[pos] == b'\'') {
                let quote = bytes[pos];
                pos += 1;
                let value_start = pos;
                while pos < bytes.len() && bytes[pos] != quote {
                    pos += 1;
                }
                value = decode_entities(&text[value_start..pos]);
                pos = (pos + 1).min(bytes.len());
            }
        }
        if !name.is_empty() && attrs.len() < 64 {
            attrs.push((name, value));
        }
    }
    attrs
}

fn decode_entities(text: &str) -> String {
    if !text.contains('&') {
        return text.to_string();
    }
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(at) = rest.find('&') {
        out.push_str(&rest[..at]);
        let tail = &rest[at..];
        let Some(end) = tail.find(';').filter(|end| *end <= 12) else {
            out.push('&');
            rest = &rest[at + 1..];
            continue;
        };
        let entity = &tail[1..end];
        match entity {
            "amp" => out.push('&'),
            "lt" => out.push('<'),
            "gt" => out.push('>'),
            "quot" => out.push('"'),
            "apos" => out.push('\''),
            _ => {
                if let Some(hex) = entity
                    .strip_prefix("#x")
                    .or_else(|| entity.strip_prefix("#X"))
                {
                    if let Some(ch) = u32::from_str_radix(hex, 16).ok().and_then(char::from_u32) {
                        out.push(ch);
                    }
                } else if let Some(decimal) = entity.strip_prefix('#') {
                    if let Some(ch) = decimal.parse::<u32>().ok().and_then(char::from_u32) {
                        out.push(ch);
                    }
                } else {
                    out.push_str(&tail[..=end]);
                }
            }
        }
        rest = &tail[end + 1..];
    }
    out.push_str(rest);
    out
}

fn find_subslice(haystack: &str, needle: &str) -> Option<usize> {
    haystack.find(needle)
}

fn xml_error(label: &str, why: &str) -> PlyError {
    PlyError::invalid_input(format!(
        "{label} E57 XML is malformed: {why}. The file is corrupt; re-export \
         it from the source application."
    ))
}

fn u16_at(bytes: &[u8], at: usize) -> u16 {
    u16::from_le_bytes([bytes[at], bytes[at + 1]])
}
fn u64_at(bytes: &[u8], at: usize) -> u64 {
    let mut raw = [0u8; 8];
    raw.copy_from_slice(&bytes[at..at + 8]);
    u64::from_le_bytes(raw)
}
fn f32_at(bytes: &[u8], at: usize) -> f32 {
    f32::from_le_bytes([bytes[at], bytes[at + 1], bytes[at + 2], bytes[at + 3]])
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
