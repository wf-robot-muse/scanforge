//! Minimal RGB image canvas, bitmap-font text, and PNG encoder.
//!
//! The core crate is zero-dependency (it must build identically for
//! desktop and WebAssembly), so the views exporter cannot pull in an
//! image crate. This module provides exactly what orthographic view
//! renders need:
//!
//! * [`Canvas`] — an RGB8 pixel buffer with depth-tested triangle/point
//!   rasterization helpers, lines, and text.
//! * A tiny embedded 5×7 bitmap font (uppercase, digits, and the
//!   punctuation dimension labels need) for scale bars and dimensions.
//! * [`encode_png`] — a PNG writer with a real DEFLATE compressor
//!   (fixed-Huffman LZ77, RFC 1951) over Sub-filtered scanlines. Stored
//!   (uncompressed) blocks would make a 2048px view ~9 MB; the LZ77
//!   pass keeps flat-shaded renders and annotation text small.

/// One RGB pixel.
pub type Rgb = [u8; 3];

/// An RGB8 image with an optional depth buffer for rasterization.
/// Depth convention: larger = nearer the viewer; `f32::NEG_INFINITY`
/// means "nothing drawn yet".
pub struct Canvas {
    /// Image width in pixels.
    pub width: u32,
    /// Image height in pixels.
    pub height: u32,
    pixels: Vec<u8>,
    depth: Vec<f32>,
}

impl Canvas {
    /// New canvas filled with `background`.
    pub fn new(width: u32, height: u32, background: Rgb) -> Self {
        let count = (width as usize) * (height as usize);
        let mut pixels = vec![0u8; count * 3];
        for chunk in pixels.as_chunks_mut::<3>().0 {
            chunk.copy_from_slice(&background);
        }
        Canvas {
            width,
            height,
            pixels,
            depth: vec![f32::NEG_INFINITY; count],
        }
    }

    /// Set one pixel unconditionally (annotations, lines).
    pub fn set(&mut self, x: i32, y: i32, color: Rgb) {
        if x < 0 || y < 0 || x >= self.width as i32 || y >= self.height as i32 {
            return;
        }
        let i = (y as usize * self.width as usize + x as usize) * 3;
        self.pixels[i..i + 3].copy_from_slice(&color);
    }

    /// Set one pixel if `depth` is nearer than what is already there.
    /// Returns true when the pixel was drawn.
    ///
    /// Ties (within a hair) go to the later draw: a marker panel flush
    /// with a wall — coplanar, so neither is nearer — must stay visible
    /// instead of z-fighting or losing to the wall drawn before it.
    /// The tolerance is far below any real wall thickness, so genuinely
    /// hidden geometry still loses.
    pub fn set_depth(&mut self, x: i32, y: i32, depth: f32, color: Rgb) -> bool {
        if x < 0 || y < 0 || x >= self.width as i32 || y >= self.height as i32 {
            return false;
        }
        let idx = y as usize * self.width as usize + x as usize;
        if depth < self.depth[idx] - 1e-4 {
            return false;
        }
        self.depth[idx] = depth;
        self.pixels[idx * 3..idx * 3 + 3].copy_from_slice(&color);
        true
    }

    /// Read one pixel (tests and thumbnails).
    pub fn get(&self, x: u32, y: u32) -> Rgb {
        let i = (y as usize * self.width as usize + x as usize) * 3;
        [self.pixels[i], self.pixels[i + 1], self.pixels[i + 2]]
    }

    /// Draw a straight line (Bresenham) with square brush radius
    /// `brush` (0 = 1px). Used for section segments and annotations.
    pub fn line(&mut self, x0: i32, y0: i32, x1: i32, y1: i32, brush: i32, color: Rgb) {
        let dx = (x1 - x0).abs();
        let sx = if x0 < x1 { 1 } else { -1 };
        let dy = -(y1 - y0).abs();
        let sy = if y0 < y1 { 1 } else { -1 };
        let mut err = dx + dy;
        let (mut x, mut y) = (x0, y0);
        loop {
            for oy in -brush..=brush {
                for ox in -brush..=brush {
                    self.set(x + ox, y + oy, color);
                }
            }
            if x == x1 && y == y1 {
                break;
            }
            let e2 = 2 * err;
            if e2 >= dy {
                err += dy;
                x += sx;
            }
            if e2 <= dx {
                err += dx;
                y += sy;
            }
        }
    }

    /// Filled rectangle (scale-bar blocks, title backing).
    pub fn fill_rect(&mut self, x: i32, y: i32, w: i32, h: i32, color: Rgb) {
        for yy in y..y + h {
            for xx in x..x + w {
                self.set(xx, yy, color);
            }
        }
    }

    /// Rasterize one depth-tested triangle with per-vertex colors
    /// (barycentric interpolation). Screen coordinates are pixels,
    /// `depth` is nearer-is-larger. Degenerate (zero-area) triangles
    /// draw nothing.
    pub fn triangle(&mut self, pts: [(f32, f32, f32, Rgb); 3]) {
        let [(x0, y0, d0, c0), (x1, y1, d1, c1), (x2, y2, d2, c2)] = pts;
        let area = (x1 - x0) * (y2 - y0) - (y1 - y0) * (x2 - x0);
        if area.abs() < 1e-9 {
            return;
        }
        let min_x = x0.min(x1).min(x2).floor().max(0.0) as i32;
        let max_x = x0.max(x1).max(x2).ceil().min(self.width as f32 - 1.0) as i32;
        let min_y = y0.min(y1).min(y2).floor().max(0.0) as i32;
        let max_y = y0.max(y1).max(y2).ceil().min(self.height as f32 - 1.0) as i32;
        if min_x > max_x || min_y > max_y {
            return;
        }
        for y in min_y..=max_y {
            for x in min_x..=max_x {
                let px = x as f32 + 0.5;
                let py = y as f32 + 0.5;
                // Barycentric weights via signed sub-areas.
                let w0 = ((x1 - px) * (y2 - py) - (y1 - py) * (x2 - px)) / area;
                let w1 = ((x2 - px) * (y0 - py) - (y2 - py) * (x0 - px)) / area;
                let w2 = 1.0 - w0 - w1;
                if w0 < -0.001 || w1 < -0.001 || w2 < -0.001 {
                    continue;
                }
                let depth = w0 * d0 + w1 * d1 + w2 * d2;
                let color = [
                    (w0 * c0[0] as f32 + w1 * c1[0] as f32 + w2 * c2[0] as f32).clamp(0.0, 255.0)
                        as u8,
                    (w0 * c0[1] as f32 + w1 * c1[1] as f32 + w2 * c2[1] as f32).clamp(0.0, 255.0)
                        as u8,
                    (w0 * c0[2] as f32 + w1 * c1[2] as f32 + w2 * c2[2] as f32).clamp(0.0, 255.0)
                        as u8,
                ];
                self.set_depth(x, y, depth, color);
            }
        }
    }

    /// Draw a depth-tested square splat of half-size `radius` pixels
    /// (point-cloud renders).
    pub fn splat(&mut self, x: i32, y: i32, radius: i32, depth: f32, color: Rgb) {
        for oy in -radius..=radius {
            for ox in -radius..=radius {
                self.set_depth(x + ox, y + oy, depth, color);
            }
        }
    }

    /// Pixel width of `text` at integer font `scale` (5px glyphs + 1px
    /// spacing, scaled).
    pub fn text_width(text: &str, scale: i32) -> i32 {
        if text.is_empty() {
            return 0;
        }
        (text.chars().count() as i32 * 6 - 1) * scale
    }

    /// Draw `text` with its top-left at (`x`, `y`). Lowercase is folded
    /// to uppercase (the embedded font is caps-only, like CAD lettering).
    pub fn text(&mut self, x: i32, y: i32, scale: i32, color: Rgb, text: &str) {
        let mut cx = x;
        for ch in text.chars() {
            let glyph = glyph(ch.to_ascii_uppercase());
            for (row, bits) in glyph.iter().enumerate() {
                for col in 0..5 {
                    if bits & (0x10 >> col) != 0 {
                        self.fill_rect(
                            cx + col * scale,
                            y + row as i32 * scale,
                            scale,
                            scale,
                            color,
                        );
                    }
                }
            }
            cx += 6 * scale;
        }
    }

    /// Draw `text` centered horizontally on `center_x`, top at `y`.
    pub fn text_centered(&mut self, center_x: i32, y: i32, scale: i32, color: Rgb, text: &str) {
        let w = Self::text_width(text, scale);
        self.text(center_x - w / 2, y, scale, color, text);
    }

    /// Encode as PNG bytes.
    pub fn to_png(&self) -> Vec<u8> {
        encode_png(self.width, self.height, &self.pixels)
    }
}

/// 5×7 glyphs, one byte per row, bits 0x10..0x01 left-to-right.
/// Covers A–Z, 0–9, and dimension punctuation; anything else is blank.
fn glyph(ch: char) -> [u8; 7] {
    match ch {
        'A' => [0x0E, 0x11, 0x11, 0x1F, 0x11, 0x11, 0x11],
        'B' => [0x1E, 0x11, 0x11, 0x1E, 0x11, 0x11, 0x1E],
        'C' => [0x0E, 0x11, 0x10, 0x10, 0x10, 0x11, 0x0E],
        'D' => [0x1C, 0x12, 0x11, 0x11, 0x11, 0x12, 0x1C],
        'E' => [0x1F, 0x10, 0x10, 0x1E, 0x10, 0x10, 0x1F],
        'F' => [0x1F, 0x10, 0x10, 0x1E, 0x10, 0x10, 0x10],
        'G' => [0x0E, 0x11, 0x10, 0x17, 0x11, 0x11, 0x0F],
        'H' => [0x11, 0x11, 0x11, 0x1F, 0x11, 0x11, 0x11],
        'I' => [0x0E, 0x04, 0x04, 0x04, 0x04, 0x04, 0x0E],
        'J' => [0x07, 0x02, 0x02, 0x02, 0x02, 0x12, 0x0C],
        'K' => [0x11, 0x12, 0x14, 0x18, 0x14, 0x12, 0x11],
        'L' => [0x10, 0x10, 0x10, 0x10, 0x10, 0x10, 0x1F],
        'M' => [0x11, 0x1B, 0x15, 0x15, 0x11, 0x11, 0x11],
        'N' => [0x11, 0x19, 0x15, 0x13, 0x11, 0x11, 0x11],
        'O' => [0x0E, 0x11, 0x11, 0x11, 0x11, 0x11, 0x0E],
        'P' => [0x1E, 0x11, 0x11, 0x1E, 0x10, 0x10, 0x10],
        'Q' => [0x0E, 0x11, 0x11, 0x11, 0x15, 0x12, 0x0D],
        'R' => [0x1E, 0x11, 0x11, 0x1E, 0x14, 0x12, 0x11],
        'S' => [0x0F, 0x10, 0x10, 0x0E, 0x01, 0x01, 0x1E],
        'T' => [0x1F, 0x04, 0x04, 0x04, 0x04, 0x04, 0x04],
        'U' => [0x11, 0x11, 0x11, 0x11, 0x11, 0x11, 0x0E],
        'V' => [0x11, 0x11, 0x11, 0x11, 0x11, 0x0A, 0x04],
        'W' => [0x11, 0x11, 0x11, 0x15, 0x15, 0x1B, 0x11],
        'X' => [0x11, 0x0A, 0x04, 0x04, 0x04, 0x0A, 0x11],
        'Y' => [0x11, 0x11, 0x0A, 0x04, 0x04, 0x04, 0x04],
        'Z' => [0x1F, 0x01, 0x02, 0x04, 0x08, 0x10, 0x1F],
        '0' => [0x0E, 0x11, 0x13, 0x15, 0x19, 0x11, 0x0E],
        '1' => [0x04, 0x0C, 0x04, 0x04, 0x04, 0x04, 0x0E],
        '2' => [0x0E, 0x11, 0x01, 0x02, 0x04, 0x08, 0x1F],
        '3' => [0x1F, 0x02, 0x04, 0x02, 0x01, 0x11, 0x0E],
        '4' => [0x02, 0x06, 0x0A, 0x12, 0x1F, 0x02, 0x02],
        '5' => [0x1F, 0x10, 0x1E, 0x01, 0x01, 0x11, 0x0E],
        '6' => [0x06, 0x08, 0x10, 0x1E, 0x11, 0x11, 0x0E],
        '7' => [0x1F, 0x01, 0x02, 0x04, 0x08, 0x08, 0x08],
        '8' => [0x0E, 0x11, 0x11, 0x0E, 0x11, 0x11, 0x0E],
        '9' => [0x0E, 0x11, 0x11, 0x0F, 0x01, 0x02, 0x0C],
        '.' => [0, 0, 0, 0, 0, 0x0C, 0x0C],
        ',' => [0, 0, 0, 0, 0x0C, 0x04, 0x08],
        '-' => [0, 0, 0, 0x1F, 0, 0, 0],
        '+' => [0, 0x04, 0x04, 0x1F, 0x04, 0x04, 0],
        '/' => [0x01, 0x01, 0x02, 0x04, 0x08, 0x10, 0x10],
        ':' => [0, 0x0C, 0x0C, 0, 0x0C, 0x0C, 0],
        '(' => [0x02, 0x04, 0x08, 0x08, 0x08, 0x04, 0x02],
        ')' => [0x08, 0x04, 0x02, 0x02, 0x02, 0x04, 0x08],
        '\'' => [0x04, 0x04, 0x08, 0, 0, 0, 0],
        '"' => [0x0A, 0x0A, 0x0A, 0, 0, 0, 0],
        _ => [0; 7],
    }
}

// ---------------------------------------------------------------------------
// PNG encoding: IHDR + IDAT (zlib/DEFLATE) + IEND, CRC32 per chunk.
// ---------------------------------------------------------------------------

const CRC_TABLE: [u32; 256] = {
    let mut table = [0u32; 256];
    let mut i = 0;
    while i < 256 {
        let mut c = i as u32;
        let mut k = 0;
        while k < 8 {
            c = if c & 1 != 0 {
                0xEDB8_8320 ^ (c >> 1)
            } else {
                c >> 1
            };
            k += 1;
        }
        table[i] = c;
        i += 1;
    }
    table
};

/// CRC-32 (PNG/ZIP polynomial), also used by the web ZIP bundle.
pub fn crc32(data: &[u8]) -> u32 {
    let mut crc = 0xFFFF_FFFFu32;
    for &b in data {
        crc = CRC_TABLE[((crc ^ b as u32) & 0xFF) as usize] ^ (crc >> 8);
    }
    crc ^ 0xFFFF_FFFF
}

fn adler32(data: &[u8]) -> u32 {
    let (mut a, mut b) = (1u32, 0u32);
    for chunk in data.chunks(5552) {
        for &byte in chunk {
            a += byte as u32;
            b += a;
        }
        a %= 65521;
        b %= 65521;
    }
    (b << 16) | a
}

fn write_chunk(out: &mut Vec<u8>, kind: &[u8; 4], data: &[u8]) {
    out.extend_from_slice(&(data.len() as u32).to_be_bytes());
    out.extend_from_slice(kind);
    out.extend_from_slice(data);
    let mut crc_data = Vec::with_capacity(4 + data.len());
    crc_data.extend_from_slice(kind);
    crc_data.extend_from_slice(data);
    out.extend_from_slice(&crc32(&crc_data).to_be_bytes());
}

/// Encode RGB8 pixels (row-major, `width*height*3` bytes) as a PNG.
/// Scanlines use the Sub filter (each byte minus the byte 3 positions
/// left), which turns flat shading and gradients into long zero runs
/// the LZ77 compressor crushes.
pub fn encode_png(width: u32, height: u32, rgb: &[u8]) -> Vec<u8> {
    debug_assert_eq!(rgb.len(), width as usize * height as usize * 3);
    let stride = width as usize * 3;
    let mut filtered = Vec::with_capacity((stride + 1) * height as usize);
    for y in 0..height as usize {
        filtered.push(1); // filter type Sub
        let row = &rgb[y * stride..(y + 1) * stride];
        for (i, &byte) in row.iter().enumerate() {
            let left = if i >= 3 { row[i - 3] } else { 0 };
            filtered.push(byte.wrapping_sub(left));
        }
    }
    let mut idat = Vec::new();
    idat.extend_from_slice(&[0x78, 0x9C]); // zlib header (32K window)
    idat.extend_from_slice(&deflate_fixed(&filtered));
    idat.extend_from_slice(&adler32(&filtered).to_be_bytes());

    let mut png = Vec::with_capacity(idat.len() + 64);
    png.extend_from_slice(&[137, 80, 78, 71, 13, 10, 26, 10]);
    let mut ihdr = Vec::with_capacity(13);
    ihdr.extend_from_slice(&width.to_be_bytes());
    ihdr.extend_from_slice(&height.to_be_bytes());
    ihdr.extend_from_slice(&[8, 2, 0, 0, 0]); // 8-bit truecolor
    write_chunk(&mut png, b"IHDR", &ihdr);
    write_chunk(&mut png, b"IDAT", &idat);
    write_chunk(&mut png, b"IEND", &[]);
    png
}

// ---------------------------------------------------------------------------
// DEFLATE (RFC 1951) fixed-Huffman compressor with greedy LZ77 matching.
// One block for the whole stream; hash chains over 3-byte sequences.
// ---------------------------------------------------------------------------

struct BitWriter {
    bytes: Vec<u8>,
    bit_buf: u32,
    bit_len: u32,
}

impl BitWriter {
    fn new() -> Self {
        BitWriter {
            bytes: Vec::new(),
            bit_buf: 0,
            bit_len: 0,
        }
    }

    /// Write `len` low bits of `value`, LSB-first (DEFLATE order for
    /// header fields and extra bits).
    fn bits(&mut self, value: u32, len: u32) {
        self.bit_buf |= value << self.bit_len;
        self.bit_len += len;
        while self.bit_len >= 8 {
            self.bytes.push((self.bit_buf & 0xFF) as u8);
            self.bit_buf >>= 8;
            self.bit_len -= 8;
        }
    }

    /// Write a Huffman code, which DEFLATE packs MSB-first.
    fn huffman(&mut self, code: u32, len: u32) {
        let reversed = code.reverse_bits() >> (32 - len);
        self.bits(reversed, len);
    }

    fn finish(mut self) -> Vec<u8> {
        if self.bit_len > 0 {
            self.bytes.push((self.bit_buf & 0xFF) as u8);
        }
        self.bytes
    }
}

/// Fixed literal/length code for `symbol` (0–287), per RFC 1951 §3.2.6.
fn fixed_literal_code(symbol: u32) -> (u32, u32) {
    match symbol {
        0..=143 => (0x30 + symbol, 8),
        144..=255 => (0x190 + (symbol - 144), 9),
        256..=279 => (symbol - 256, 7),
        _ => (0xC0 + (symbol - 280), 8),
    }
}

/// Length code table: (base length, extra bits) for symbols 257–285.
const LENGTH_CODES: [(u32, u32); 29] = [
    (3, 0),
    (4, 0),
    (5, 0),
    (6, 0),
    (7, 0),
    (8, 0),
    (9, 0),
    (10, 0),
    (11, 1),
    (13, 1),
    (15, 1),
    (17, 1),
    (19, 2),
    (23, 2),
    (27, 2),
    (31, 2),
    (35, 3),
    (43, 3),
    (51, 3),
    (59, 3),
    (67, 4),
    (83, 4),
    (99, 4),
    (115, 4),
    (131, 5),
    (163, 5),
    (195, 5),
    (227, 5),
    (258, 0),
];

/// Distance code table: (base distance, extra bits) for symbols 0–29.
const DIST_CODES: [(u32, u32); 30] = [
    (1, 0),
    (2, 0),
    (3, 0),
    (4, 0),
    (5, 1),
    (7, 1),
    (9, 2),
    (13, 2),
    (17, 3),
    (25, 3),
    (33, 4),
    (49, 4),
    (65, 5),
    (97, 5),
    (129, 6),
    (193, 6),
    (257, 7),
    (385, 7),
    (513, 8),
    (769, 8),
    (1025, 9),
    (1537, 9),
    (2049, 10),
    (3073, 10),
    (4097, 11),
    (6145, 11),
    (8193, 12),
    (12289, 12),
    (16385, 13),
    (24577, 13),
];

fn deflate_fixed(data: &[u8]) -> Vec<u8> {
    let mut w = BitWriter::new();
    w.bits(1, 1); // BFINAL
    w.bits(0b01, 2); // BTYPE = fixed Huffman

    // Hash chains: head[hash] = latest position, prev[pos] = previous
    // position with the same 3-byte hash. Window is 32 KiB.
    const HASH_BITS: u32 = 15;
    const HASH_SIZE: usize = 1 << HASH_BITS;
    let hash3 = |i: usize| -> usize {
        let v = (data[i] as u32) << 16 | (data[i + 1] as u32) << 8 | data[i + 2] as u32;
        ((v.wrapping_mul(0x9E37_79B1)) >> (32 - HASH_BITS)) as usize & (HASH_SIZE - 1)
    };
    let mut head = vec![usize::MAX; HASH_SIZE];
    let mut prev = vec![usize::MAX; data.len()];

    let mut i = 0usize;
    while i < data.len() {
        let mut best_len = 0usize;
        let mut best_dist = 0usize;
        if i + 3 <= data.len() {
            let h = hash3(i);
            let mut candidate = head[h];
            let mut chain = 0;
            while candidate != usize::MAX && i - candidate <= 32768 && chain < 64 {
                // Longest match at this candidate, capped at 258.
                let max_len = (data.len() - i).min(258);
                let mut len = 0;
                while len < max_len && data[candidate + len] == data[i + len] {
                    len += 1;
                }
                if len >= 3 && len > best_len {
                    best_len = len;
                    best_dist = i - candidate;
                    if len >= 258 {
                        break;
                    }
                }
                candidate = prev[candidate];
                chain += 1;
            }
            prev[i] = head[h];
            head[h] = i;
        }
        if best_len >= 3 {
            // Emit length symbol + extra bits.
            let (sym, extra_val, extra_bits) = length_symbol(best_len as u32);
            let (code, len) = fixed_literal_code(sym);
            w.huffman(code, len);
            if extra_bits > 0 {
                w.bits(extra_val, extra_bits);
            }
            // Distance symbol: fixed codes are 5 bits, value = symbol.
            let (dsym, dextra_val, dextra_bits) = dist_symbol(best_dist as u32);
            w.huffman(dsym, 5);
            if dextra_bits > 0 {
                w.bits(dextra_val, dextra_bits);
            }
            // Index the positions the match covers (skipping the last
            // two, which cannot start a 3-byte match usefully) so later
            // matches can reference inside this one.
            let end = i + best_len;
            let mut j = i + 1;
            while j + 3 <= data.len() && j < end.saturating_sub(2) {
                let h = hash3(j);
                prev[j] = head[h];
                head[h] = j;
                j += 1;
            }
            i = end;
        } else {
            let (code, len) = fixed_literal_code(data[i] as u32);
            w.huffman(code, len);
            i += 1;
        }
    }
    let (code, len) = fixed_literal_code(256); // end of block
    w.huffman(code, len);
    w.finish()
}

fn length_symbol(length: u32) -> (u32, u32, u32) {
    for (idx, &(base, extra)) in LENGTH_CODES.iter().enumerate() {
        let next = LENGTH_CODES.get(idx + 1).map(|c| c.0).unwrap_or(259);
        if length >= base && length < next {
            return (257 + idx as u32, length - base, extra);
        }
    }
    (285, 0, 0)
}

fn dist_symbol(dist: u32) -> (u32, u32, u32) {
    for (idx, &(base, extra)) in DIST_CODES.iter().enumerate() {
        let next = DIST_CODES.get(idx + 1).map(|c| c.0).unwrap_or(32769);
        if dist >= base && dist < next {
            return (idx as u32, dist - base, extra);
        }
    }
    (29, dist - 24577, 13)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn crc32_matches_png_check_value() {
        // Standard CRC-32 check: "123456789" -> 0xCBF43926.
        assert_eq!(crc32(b"123456789"), 0xCBF4_3926);
    }

    #[test]
    fn png_structure_and_signature() {
        let mut canvas = Canvas::new(4, 3, [255, 255, 255]);
        canvas.set(1, 1, [249, 115, 22]);
        let png = canvas.to_png();
        assert_eq!(&png[..8], &[137, 80, 78, 71, 13, 10, 26, 10]);
        assert_eq!(&png[12..16], b"IHDR");
        assert_eq!(u32::from_be_bytes(png[16..20].try_into().unwrap()), 4);
        assert_eq!(u32::from_be_bytes(png[20..24].try_into().unwrap()), 3);
        assert_eq!(&png[png.len() - 8..png.len() - 4], b"IEND");
    }

    #[test]
    fn flat_image_compresses_hard() {
        // A 512x512 flat image is 786 KB raw; DEFLATE must crush it.
        let canvas = Canvas::new(512, 512, [240, 240, 240]);
        let png = canvas.to_png();
        assert!(png.len() < 8192, "flat PNG was {} bytes", png.len());
    }

    #[test]
    fn coplanar_marker_drawn_after_wall_wins_the_tie() {
        // Wall first, flush marker panel second, same depth: the
        // marker must be visible (house test-file markers sit exactly
        // in the wall planes so overall dimensions stay exact).
        let mut canvas = Canvas::new(16, 16, [255, 255, 255]);
        let wall = [232, 220, 200];
        let marker = [220, 40, 40];
        canvas.triangle([
            (0.0, 0.0, 1.0, wall),
            (16.0, 0.0, 1.0, wall),
            (0.0, 16.0, 1.0, wall),
        ]);
        canvas.triangle([
            (2.0, 2.0, 1.0, marker),
            (10.0, 2.0, 1.0, marker),
            (2.0, 10.0, 1.0, marker),
        ]);
        assert_eq!(canvas.get(3, 3), marker, "flush marker visible");
        // Genuinely behind geometry still loses, even drawn later.
        canvas.triangle([
            (2.0, 2.0, 0.5, [0, 0, 255]),
            (10.0, 2.0, 0.5, [0, 0, 255]),
            (2.0, 10.0, 0.5, [0, 0, 255]),
        ]);
        assert_eq!(canvas.get(3, 3), marker, "hidden geometry stays hidden");
        // Point splats follow the same tie rule.
        canvas.splat(12, 12, 0, 2.0, wall);
        canvas.splat(12, 12, 0, 2.0, marker);
        assert_eq!(canvas.get(12, 12), marker);
    }

    #[test]
    fn text_width_and_render() {
        assert_eq!(Canvas::text_width("AB", 2), (6 * 2 - 1) * 2);
        let mut canvas = Canvas::new(64, 16, [255, 255, 255]);
        canvas.text(0, 0, 1, [0, 0, 0], "A1");
        // 'A' top row is 0x0E: columns 1..4 lit, column 0 dark.
        assert_eq!(canvas.get(0, 0), [255, 255, 255]);
        assert_eq!(canvas.get(1, 0), [0, 0, 0]);
    }
}
