//! Zero-dependency baseline JFIF/SOF0 JPEG encoder (YCbCr 4:2:0) and image
//! scaler for native screen handoff frames. Keeps release binaries small and
//! avoids external native codec dependencies across Linux and macOS CI builds.

use std::sync::LazyLock;

/// Source pixel layout for raw screen capture buffers.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PixelFormat {
    Rgb24,
    Bgr24,
    Rgba32,
    Bgra32,
    Argb32,
    Abgr32,
}

impl PixelFormat {
    pub const fn bytes_per_pixel(self) -> usize {
        match self {
            Self::Rgb24 | Self::Bgr24 => 3,
            Self::Rgba32 | Self::Bgra32 | Self::Argb32 | Self::Abgr32 => 4,
        }
    }
}

/// Convert and downscale a raw framebuffer into tightly packed RGB24 bytes.
/// Preserves aspect ratio so `out_width <= max_width` and `out_height <= max_height`.
#[allow(clippy::too_many_arguments)]
pub fn downscale_to_rgb(
    src: &[u8],
    src_width: u32,
    src_height: u32,
    stride: usize,
    format: PixelFormat,
    y_invert: bool,
    max_width: u32,
    max_height: u32,
) -> anyhow::Result<(Vec<u8>, u32, u32)> {
    anyhow::ensure!(
        src_width > 0 && src_height > 0 && max_width > 0 && max_height > 0,
        "Invalid frame dimensions"
    );
    let bpp = format.bytes_per_pixel();
    let min_stride = (src_width as usize)
        .checked_mul(bpp)
        .ok_or_else(|| anyhow::anyhow!("Stride overflow"))?;
    anyhow::ensure!(stride >= min_stride, "Framebuffer stride smaller than row");
    let needed = stride
        .checked_mul(src_height as usize)
        .ok_or_else(|| anyhow::anyhow!("Framebuffer size overflow"))?;
    anyhow::ensure!(src.len() >= needed, "Framebuffer shorter than dimensions");

    let scale_x = (max_width as f64 / src_width as f64).min(1.0);
    let scale_y = (max_height as f64 / src_height as f64).min(1.0);
    let scale = scale_x.min(scale_y);
    let out_w = ((src_width as f64 * scale).round() as u32).clamp(1, max_width);
    let out_h = ((src_height as f64 * scale).round() as u32).clamp(1, max_height);

    let mut rgb = vec![0u8; (out_w as usize) * (out_h as usize) * 3];
    let sw = src_width as usize;
    let sh = src_height as usize;
    let ow = out_w as usize;
    let oh = out_h as usize;

    // Fast path: 1:1 copy without resampling.
    if ow == sw && oh == sh {
        for y in 0..oh {
            let sy = if y_invert { sh - 1 - y } else { y };
            let row = &src[sy * stride..sy * stride + sw * bpp];
            let dst_row = &mut rgb[y * ow * 3..(y + 1) * ow * 3];
            for x in 0..ow {
                let (r, g, b) = read_rgb(row, x * bpp, format);
                let o = x * 3;
                dst_row[o] = r;
                dst_row[o + 1] = g;
                dst_row[o + 2] = b;
            }
        }
        return Ok((rgb, out_w, out_h));
    }

    // 2x2 area-averaged sampling gives crisp text when shrinking high-DPI displays
    // while staying fast enough for interactive 8 fps pull loops.
    for y in 0..oh {
        let sy0 = (y * sh) / oh;
        let sy1 = ((y * sh + sh / 2) / oh).min(sh - 1);
        let ry0 = if y_invert { sh - 1 - sy0 } else { sy0 };
        let ry1 = if y_invert { sh - 1 - sy1 } else { sy1 };
        let row0 = &src[ry0 * stride..ry0 * stride + sw * bpp];
        let row1 = &src[ry1 * stride..ry1 * stride + sw * bpp];
        let dst_row = &mut rgb[y * ow * 3..(y + 1) * ow * 3];
        for x in 0..ow {
            let sx0 = (x * sw) / ow;
            let sx1 = ((x * sw + sw / 2) / ow).min(sw - 1);
            let (r0, g0, b0) = read_rgb(row0, sx0 * bpp, format);
            let (r1, g1, b1) = read_rgb(row0, sx1 * bpp, format);
            let (r2, g2, b2) = read_rgb(row1, sx0 * bpp, format);
            let (r3, g3, b3) = read_rgb(row1, sx1 * bpp, format);
            let o = x * 3;
            dst_row[o] =
                ((u16::from(r0) + u16::from(r1) + u16::from(r2) + u16::from(r3) + 2) >> 2) as u8;
            dst_row[o + 1] =
                ((u16::from(g0) + u16::from(g1) + u16::from(g2) + u16::from(g3) + 2) >> 2) as u8;
            dst_row[o + 2] =
                ((u16::from(b0) + u16::from(b1) + u16::from(b2) + u16::from(b3) + 2) >> 2) as u8;
        }
    }
    Ok((rgb, out_w, out_h))
}

#[inline(always)]
fn read_rgb(row: &[u8], off: usize, format: PixelFormat) -> (u8, u8, u8) {
    match format {
        PixelFormat::Rgb24 | PixelFormat::Rgba32 => (row[off], row[off + 1], row[off + 2]),
        PixelFormat::Bgr24 | PixelFormat::Bgra32 => (row[off + 2], row[off + 1], row[off]),
        PixelFormat::Argb32 => (row[off + 1], row[off + 2], row[off + 3]),
        PixelFormat::Abgr32 => (row[off + 3], row[off + 2], row[off + 1]),
    }
}

/// Fast 64-bit FNV-1a content hash for unchanged-frame detection.
pub fn frame_hash(rgb: &[u8], width: u32, height: u32) -> u64 {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for b in width.to_le_bytes().into_iter().chain(height.to_le_bytes()) {
        h ^= u64::from(b);
        h = h.wrapping_mul(0x0000_0100_0000_01b3);
    }
    // Sample densely enough to catch single-character cursor/text edits while
    // hashing 1280x720 RGB in under 0.3 ms.
    let step = if rgb.len() > 262_144 { 3 } else { 1 };
    let mut i = 0;
    while i < rgb.len() {
        h ^= u64::from(rgb[i]);
        h = h.wrapping_mul(0x0000_0100_0000_01b3);
        i += step;
    }
    h
}

/// Encode RGB24 into a baseline JPEG, stepping down quality if needed to stay
/// inside `max_bytes` for responsive mobile/WebRTC transport.
pub fn encode_rgb_budgeted(
    rgb: &[u8],
    width: u32,
    height: u32,
    initial_quality: u8,
    max_bytes: usize,
) -> anyhow::Result<Vec<u8>> {
    let mut quality = initial_quality.clamp(20, 92);
    let mut data = encode_rgb(rgb, width, height, quality)?;
    while data.len() > max_bytes && quality > 22 {
        quality = quality.saturating_sub(14).max(20);
        data = encode_rgb(rgb, width, height, quality)?;
    }
    Ok(data)
}

/// Standard JPEG zigzag scan order (maps zigzag index -> row-major 8x8 index).
#[rustfmt::skip]
const ZIGZAG: [usize; 64] = [
     0,  1,  8, 16,  9,  2,  3, 10,
    17, 24, 32, 25, 18, 11,  4,  5,
    12, 19, 26, 33, 40, 48, 41, 34,
    27, 20, 13,  6,  7, 14, 21, 28,
    35, 42, 49, 56, 57, 50, 43, 36,
    29, 22, 15, 23, 30, 37, 44, 51,
    58, 59, 52, 45, 38, 31, 39, 46,
    53, 60, 61, 54, 47, 55, 62, 63,
];

/// ITU-T T.81 Annex K.1 luminance quantization table (natural order).
#[rustfmt::skip]
const LUMA_QTABLE: [u8; 64] = [
    16, 11, 10, 16,  24,  40,  51,  61,
    12, 12, 14, 19,  26,  58,  60,  55,
    14, 13, 16, 24,  40,  57,  69,  56,
    14, 17, 22, 29,  51,  87,  80,  62,
    18, 22, 37, 56,  68, 109, 103,  77,
    24, 35, 55, 64,  81, 104, 113,  92,
    49, 64, 78, 87, 103, 121, 120, 101,
    72, 92, 95, 98, 112, 100, 103,  99,
];

/// ITU-T T.81 Annex K.1 chrominance quantization table (natural order).
#[rustfmt::skip]
const CHROMA_QTABLE: [u8; 64] = [
    17, 18, 24, 47, 99, 99, 99, 99,
    18, 21, 26, 66, 99, 99, 99, 99,
    24, 26, 56, 99, 99, 99, 99, 99,
    47, 66, 99, 99, 99, 99, 99, 99,
    99, 99, 99, 99, 99, 99, 99, 99,
    99, 99, 99, 99, 99, 99, 99, 99,
    99, 99, 99, 99, 99, 99, 99, 99,
    99, 99, 99, 99, 99, 99, 99, 99,
];

// ITU-T T.81 Annex K.3 standard Huffman tables.
const DC_LUMA_BITS: [u8; 16] = [0, 1, 5, 1, 1, 1, 1, 1, 1, 0, 0, 0, 0, 0, 0, 0];
const DC_LUMA_VALS: [u8; 12] = [0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11];

const DC_CHROMA_BITS: [u8; 16] = [0, 3, 1, 1, 1, 1, 1, 1, 1, 1, 1, 0, 0, 0, 0, 0];
const DC_CHROMA_VALS: [u8; 12] = [0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11];

const AC_LUMA_BITS: [u8; 16] = [0, 2, 1, 3, 3, 2, 4, 3, 5, 5, 4, 4, 0, 0, 1, 125];
#[rustfmt::skip]
const AC_LUMA_VALS: [u8; 162] = [
    0x01, 0x02, 0x03, 0x00, 0x04, 0x11, 0x05, 0x12,
    0x21, 0x31, 0x41, 0x06, 0x13, 0x51, 0x61, 0x07,
    0x22, 0x71, 0x14, 0x32, 0x81, 0x91, 0xa1, 0x08,
    0x23, 0x42, 0xb1, 0xc1, 0x15, 0x52, 0xd1, 0xf0,
    0x24, 0x33, 0x62, 0x72, 0x82, 0x09, 0x0a, 0x16,
    0x17, 0x18, 0x19, 0x1a, 0x25, 0x26, 0x27, 0x28,
    0x29, 0x2a, 0x34, 0x35, 0x36, 0x37, 0x38, 0x39,
    0x3a, 0x43, 0x44, 0x45, 0x46, 0x47, 0x48, 0x49,
    0x4a, 0x53, 0x54, 0x55, 0x56, 0x57, 0x58, 0x59,
    0x5a, 0x63, 0x64, 0x65, 0x66, 0x67, 0x68, 0x69,
    0x6a, 0x73, 0x74, 0x75, 0x76, 0x77, 0x78, 0x79,
    0x7a, 0x83, 0x84, 0x85, 0x86, 0x87, 0x88, 0x89,
    0x8a, 0x92, 0x93, 0x94, 0x95, 0x96, 0x97, 0x98,
    0x99, 0x9a, 0xa2, 0xa3, 0xa4, 0xa5, 0xa6, 0xa7,
    0xa8, 0xa9, 0xaa, 0xb2, 0xb3, 0xb4, 0xb5, 0xb6,
    0xb7, 0xb8, 0xb9, 0xba, 0xc2, 0xc3, 0xc4, 0xc5,
    0xc6, 0xc7, 0xc8, 0xc9, 0xca, 0xd2, 0xd3, 0xd4,
    0xd5, 0xd6, 0xd7, 0xd8, 0xd9, 0xda, 0xe1, 0xe2,
    0xe3, 0xe4, 0xe5, 0xe6, 0xe7, 0xe8, 0xe9, 0xea,
    0xf1, 0xf2, 0xf3, 0xf4, 0xf5, 0xf6, 0xf7, 0xf8,
    0xf9, 0xfa,
];

const AC_CHROMA_BITS: [u8; 16] = [0, 2, 1, 2, 4, 4, 3, 4, 7, 5, 4, 4, 0, 1, 2, 119];
#[rustfmt::skip]
const AC_CHROMA_VALS: [u8; 162] = [
    0x00, 0x01, 0x02, 0x03, 0x11, 0x04, 0x05, 0x21,
    0x31, 0x06, 0x12, 0x41, 0x51, 0x07, 0x61, 0x71,
    0x13, 0x22, 0x32, 0x81, 0x08, 0x14, 0x42, 0x91,
    0xa1, 0xb1, 0xc1, 0x09, 0x23, 0x33, 0x52, 0xf0,
    0x15, 0x62, 0x72, 0xd1, 0x0a, 0x16, 0x24, 0x34,
    0xe1, 0x25, 0xf1, 0x17, 0x18, 0x19, 0x1a, 0x26,
    0x27, 0x28, 0x29, 0x2a, 0x35, 0x36, 0x37, 0x38,
    0x39, 0x3a, 0x43, 0x44, 0x45, 0x46, 0x47, 0x48,
    0x49, 0x4a, 0x53, 0x54, 0x55, 0x56, 0x57, 0x58,
    0x59, 0x5a, 0x63, 0x64, 0x65, 0x66, 0x67, 0x68,
    0x69, 0x6a, 0x73, 0x74, 0x75, 0x76, 0x77, 0x78,
    0x79, 0x7a, 0x82, 0x83, 0x84, 0x85, 0x86, 0x87,
    0x88, 0x89, 0x8a, 0x92, 0x93, 0x94, 0x95, 0x96,
    0x97, 0x98, 0x99, 0x9a, 0xa2, 0xa3, 0xa4, 0xa5,
    0xa6, 0xa7, 0xa8, 0xa9, 0xaa, 0xb2, 0xb3, 0xb4,
    0xb5, 0xb6, 0xb7, 0xb8, 0xb9, 0xba, 0xc2, 0xc3,
    0xc4, 0xc5, 0xc6, 0xc7, 0xc8, 0xc9, 0xca, 0xd2,
    0xd3, 0xd4, 0xd5, 0xd6, 0xd7, 0xd8, 0xd9, 0xda,
    0xe2, 0xe3, 0xe4, 0xe5, 0xe6, 0xe7, 0xe8, 0xe9,
    0xea, 0xf2, 0xf3, 0xf4, 0xf5, 0xf6, 0xf7, 0xf8,
    0xf9, 0xfa,
];

struct HuffTable {
    codes: [(u16, u8); 256],
}

fn build_huff(bits: &[u8; 16], vals: &[u8]) -> HuffTable {
    let mut codes = [(0u16, 0u8); 256];
    let mut code: u16 = 0;
    let mut idx = 0;
    for (len_idx, &count) in bits.iter().enumerate() {
        let bit_len = (len_idx + 1) as u8;
        for _ in 0..count {
            let sym = vals[idx] as usize;
            codes[sym] = (code, bit_len);
            code = code.wrapping_add(1);
            idx += 1;
        }
        code <<= 1;
    }
    HuffTable { codes }
}

struct Tables {
    dc_luma: HuffTable,
    dc_chroma: HuffTable,
    ac_luma: HuffTable,
    ac_chroma: HuffTable,
    /// Precomputed 1D DCT basis matrix: `cos_basis[u][x] = c(u) * cos((2x+1)u*pi/16) * 0.5`.
    cos_basis: [[f32; 8]; 8],
}

static TABLES: LazyLock<Tables> = LazyLock::new(|| {
    let mut cos_basis = [[0.0f32; 8]; 8];
    let inv_sqrt2 = std::f64::consts::FRAC_1_SQRT_2;
    for (u, row) in cos_basis.iter_mut().enumerate() {
        let cu = if u == 0 { inv_sqrt2 } else { 1.0 };
        for (x, cell) in row.iter_mut().enumerate() {
            let angle = ((2 * x + 1) as f64 * u as f64 * std::f64::consts::PI) / 16.0;
            *cell = (0.5 * cu * angle.cos()) as f32;
        }
    }
    Tables {
        dc_luma: build_huff(&DC_LUMA_BITS, &DC_LUMA_VALS),
        dc_chroma: build_huff(&DC_CHROMA_BITS, &DC_CHROMA_VALS),
        ac_luma: build_huff(&AC_LUMA_BITS, &AC_LUMA_VALS),
        ac_chroma: build_huff(&AC_CHROMA_BITS, &AC_CHROMA_VALS),
        cos_basis,
    }
});

fn scale_qtable(base: &[u8; 64], quality: u8) -> ([u8; 64], [f32; 64]) {
    let q = quality.clamp(1, 100) as i32;
    let scale = if q < 50 { 5000 / q } else { 200 - q * 2 };
    let mut zigzag_bytes = [0u8; 64];
    let mut inv_zigzag = [0.0f32; 64];
    for i in 0..64 {
        let v = ((i32::from(base[ZIGZAG[i]]) * scale + 50) / 100).clamp(1, 255) as u8;
        zigzag_bytes[i] = v;
        inv_zigzag[i] = 1.0 / f32::from(v);
    }
    (zigzag_bytes, inv_zigzag)
}

struct BitWriter<'a> {
    out: &'a mut Vec<u8>,
    buf: u32,
    bits: u8,
}

impl<'a> BitWriter<'a> {
    fn new(out: &'a mut Vec<u8>) -> Self {
        Self {
            out,
            buf: 0,
            bits: 0,
        }
    }

    #[inline(always)]
    fn write_bits(&mut self, value: u16, count: u8) {
        self.buf = (self.buf << count) | u32::from(value);
        self.bits += count;
        while self.bits >= 8 {
            self.bits -= 8;
            let byte = ((self.buf >> self.bits) & 0xFF) as u8;
            self.out.push(byte);
            if byte == 0xFF {
                self.out.push(0x00);
            }
        }
    }

    fn flush(mut self) {
        if self.bits > 0 {
            let pad = 8 - self.bits;
            self.write_bits((1u16 << pad) - 1, pad);
        }
    }
}

#[inline(always)]
fn bit_category(v: i32) -> (u8, u16) {
    let abs = v.unsigned_abs();
    let cat = (32 - abs.leading_zeros()) as u8;
    let bits = if v >= 0 {
        abs as u16
    } else {
        (v + (1 << cat) - 1) as u16
    };
    (cat, bits)
}

#[inline]
fn encode_block(
    block: &[f32; 64],
    inv_q: &[f32; 64],
    dc_table: &HuffTable,
    ac_table: &HuffTable,
    prev_dc: &mut i32,
    bw: &mut BitWriter<'_>,
) {
    let basis = &TABLES.cos_basis;
    // Separable 2D FDCT: rows first, then columns.
    let mut tmp = [0.0f32; 64];
    for y in 0..8 {
        let row = &block[y * 8..y * 8 + 8];
        for u in 0..8 {
            let c = &basis[u];
            tmp[y * 8 + u] = row[0] * c[0]
                + row[1] * c[1]
                + row[2] * c[2]
                + row[3] * c[3]
                + row[4] * c[4]
                + row[5] * c[5]
                + row[6] * c[6]
                + row[7] * c[7];
        }
    }
    let mut freq = [0.0f32; 64];
    for u in 0..8 {
        for v in 0..8 {
            let c = &basis[v];
            freq[v * 8 + u] = tmp[u] * c[0]
                + tmp[8 + u] * c[1]
                + tmp[16 + u] * c[2]
                + tmp[24 + u] * c[3]
                + tmp[32 + u] * c[4]
                + tmp[40 + u] * c[5]
                + tmp[48 + u] * c[6]
                + tmp[56 + u] * c[7];
        }
    }

    let mut q = [0i32; 64];
    for i in 0..64 {
        q[i] = (freq[ZIGZAG[i]] * inv_q[i]).round() as i32;
    }

    // DC coefficient (differential).
    let diff = q[0] - *prev_dc;
    *prev_dc = q[0];
    if diff == 0 {
        let (code, len) = dc_table.codes[0];
        bw.write_bits(code, len);
    } else {
        let (cat, bits) = bit_category(diff);
        let (code, len) = dc_table.codes[cat as usize];
        bw.write_bits(code, len);
        bw.write_bits(bits, cat);
    }

    // AC coefficients (run-length encoded).
    let mut last_nz = 63usize;
    while last_nz > 0 && q[last_nz] == 0 {
        last_nz -= 1;
    }
    if last_nz == 0 {
        let (code, len) = ac_table.codes[0x00];
        bw.write_bits(code, len);
        return;
    }
    let mut run = 0usize;
    for &coeff in &q[1..=last_nz] {
        if coeff == 0 {
            run += 1;
            if run == 16 {
                let (code, len) = ac_table.codes[0xF0];
                bw.write_bits(code, len);
                run = 0;
            }
        } else {
            let (cat, bits) = bit_category(coeff);
            let sym = ((run as u8) << 4) | cat;
            let (code, len) = ac_table.codes[sym as usize];
            bw.write_bits(code, len);
            bw.write_bits(bits, cat);
            run = 0;
        }
    }
    if last_nz < 63 {
        let (code, len) = ac_table.codes[0x00];
        bw.write_bits(code, len);
    }
}

fn write_dqt(out: &mut Vec<u8>, id: u8, table: &[u8; 64]) {
    out.extend_from_slice(&[0xFF, 0xDB, 0x00, 0x43, id]);
    out.extend_from_slice(table);
}

fn write_dht(out: &mut Vec<u8>, class_id: u8, bits: &[u8; 16], vals: &[u8]) {
    let len = (2 + 1 + 16 + vals.len()) as u16;
    out.extend_from_slice(&[0xFF, 0xC4]);
    out.extend_from_slice(&len.to_be_bytes());
    out.push(class_id);
    out.extend_from_slice(bits);
    out.extend_from_slice(vals);
}

/// Encode tightly packed RGB24 pixels into a baseline JFIF/SOF0 JPEG byte vector.
pub fn encode_rgb(rgb: &[u8], width: u32, height: u32, quality: u8) -> anyhow::Result<Vec<u8>> {
    anyhow::ensure!(
        width > 0 && height > 0 && width <= 16384 && height <= 16384,
        "JPEG dimensions out of range"
    );
    let expected = (width as usize)
        .checked_mul(height as usize)
        .and_then(|n| n.checked_mul(3))
        .ok_or_else(|| anyhow::anyhow!("RGB size overflow"))?;
    anyhow::ensure!(rgb.len() >= expected, "RGB buffer too small");

    let tables = &*TABLES;
    let (luma_q, inv_luma_q) = scale_qtable(&LUMA_QTABLE, quality);
    let (chroma_q, inv_chroma_q) = scale_qtable(&CHROMA_QTABLE, quality);

    let mut out = Vec::with_capacity((expected / 10).max(4096));
    // SOI + APP0 (JFIF 1.1)
    out.extend_from_slice(&[
        0xFF, 0xD8, 0xFF, 0xE0, 0x00, 0x10, b'J', b'F', b'I', b'F', 0x00, 0x01, 0x01, 0x00, 0x00,
        0x01, 0x00, 0x01, 0x00, 0x00,
    ]);
    write_dqt(&mut out, 0, &luma_q);
    write_dqt(&mut out, 1, &chroma_q);

    // SOF0 (Baseline DCT, 3 components, YCbCr 4:2:0)
    out.extend_from_slice(&[0xFF, 0xC0, 0x00, 0x11, 0x08]);
    out.extend_from_slice(&(height as u16).to_be_bytes());
    out.extend_from_slice(&(width as u16).to_be_bytes());
    out.extend_from_slice(&[
        0x03, // 3 components
        0x01, 0x22, 0x00, // Y: 2x2 sampling, QT 0
        0x02, 0x11, 0x01, // Cb: 1x1 sampling, QT 1
        0x03, 0x11, 0x01, // Cr: 1x1 sampling, QT 1
    ]);

    write_dht(&mut out, 0x00, &DC_LUMA_BITS, &DC_LUMA_VALS);
    write_dht(&mut out, 0x10, &AC_LUMA_BITS, &AC_LUMA_VALS);
    write_dht(&mut out, 0x01, &DC_CHROMA_BITS, &DC_CHROMA_VALS);
    write_dht(&mut out, 0x11, &AC_CHROMA_BITS, &AC_CHROMA_VALS);

    // SOS
    out.extend_from_slice(&[
        0xFF, 0xDA, 0x00, 0x0C, 0x03, 0x01, 0x00, 0x02, 0x11, 0x03, 0x11, 0x00, 0x3F, 0x00,
    ]);

    let w = width as usize;
    let h = height as usize;
    let mut prev_y = 0i32;
    let mut prev_cb = 0i32;
    let mut prev_cr = 0i32;

    let mut bw = BitWriter::new(&mut out);
    let mut y_blocks = [[0.0f32; 64]; 4];
    let mut cb_block = [0.0f32; 64];
    let mut cr_block = [0.0f32; 64];

    for mcu_y in (0..h).step_by(16) {
        for mcu_x in (0..w).step_by(16) {
            for cy in 0..8 {
                let py0 = (mcu_y + cy * 2).min(h - 1);
                let py1 = (mcu_y + cy * 2 + 1).min(h - 1);
                let row0 = py0 * w * 3;
                let row1 = py1 * w * 3;
                let by_sub = (cy >> 2) * 2;
                let local_y0 = (cy & 3) * 2;
                let local_y1 = local_y0 + 1;

                for cx in 0..8 {
                    let px0 = (mcu_x + cx * 2).min(w - 1);
                    let px1 = (mcu_x + cx * 2 + 1).min(w - 1);
                    let bx_sub = cx >> 2;
                    let blk = by_sub + bx_sub;
                    let lx0 = (cx & 3) * 2;
                    let lx1 = lx0 + 1;

                    let p00 = row0 + px0 * 3;
                    let p01 = row0 + px1 * 3;
                    let p10 = row1 + px0 * 3;
                    let p11 = row1 + px1 * 3;

                    let (r00, g00, b00) = (
                        f32::from(rgb[p00]),
                        f32::from(rgb[p00 + 1]),
                        f32::from(rgb[p00 + 2]),
                    );
                    let (r01, g01, b01) = (
                        f32::from(rgb[p01]),
                        f32::from(rgb[p01 + 1]),
                        f32::from(rgb[p01 + 2]),
                    );
                    let (r10, g10, b10) = (
                        f32::from(rgb[p10]),
                        f32::from(rgb[p10 + 1]),
                        f32::from(rgb[p10 + 2]),
                    );
                    let (r11, g11, b11) = (
                        f32::from(rgb[p11]),
                        f32::from(rgb[p11 + 1]),
                        f32::from(rgb[p11 + 2]),
                    );

                    y_blocks[blk][local_y0 * 8 + lx0] =
                        0.299 * r00 + 0.587 * g00 + 0.114 * b00 - 128.0;
                    y_blocks[blk][local_y0 * 8 + lx1] =
                        0.299 * r01 + 0.587 * g01 + 0.114 * b01 - 128.0;
                    y_blocks[blk][local_y1 * 8 + lx0] =
                        0.299 * r10 + 0.587 * g10 + 0.114 * b10 - 128.0;
                    y_blocks[blk][local_y1 * 8 + lx1] =
                        0.299 * r11 + 0.587 * g11 + 0.114 * b11 - 128.0;

                    let r = 0.25 * (r00 + r01 + r10 + r11);
                    let g = 0.25 * (g00 + g01 + g10 + g11);
                    let b = 0.25 * (b00 + b01 + b10 + b11);
                    cb_block[cy * 8 + cx] = -0.168736 * r - 0.331264 * g + 0.5 * b;
                    cr_block[cy * 8 + cx] = 0.5 * r - 0.418688 * g - 0.081312 * b;
                }
            }

            for block in &y_blocks {
                encode_block(
                    block,
                    &inv_luma_q,
                    &tables.dc_luma,
                    &tables.ac_luma,
                    &mut prev_y,
                    &mut bw,
                );
            }
            encode_block(
                &cb_block,
                &inv_chroma_q,
                &tables.dc_chroma,
                &tables.ac_chroma,
                &mut prev_cb,
                &mut bw,
            );
            encode_block(
                &cr_block,
                &inv_chroma_q,
                &tables.dc_chroma,
                &tables.ac_chroma,
                &mut prev_cr,
                &mut bw,
            );
        }
    }
    bw.flush();
    // EOI
    out.extend_from_slice(&[0xFF, 0xD9]);
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn encodes_valid_jfif_baseline_jpeg_including_non_multiple_of_16_dimensions() {
        for (w, h) in [(17u32, 19u32), (320, 180), (640, 360)] {
            let mut rgb = vec![0u8; (w * h * 3) as usize];
            for y in 0..h {
                for x in 0..w {
                    let i = ((y * w + x) * 3) as usize;
                    rgb[i] = ((x * 255) / w.max(1)) as u8;
                    rgb[i + 1] = ((y * 255) / h.max(1)) as u8;
                    rgb[i + 2] = 180;
                }
            }
            let jpeg = encode_rgb(&rgb, w, h, 72).unwrap();
            assert_eq!(&jpeg[..2], &[0xFF, 0xD8], "SOI");
            assert_eq!(&jpeg[jpeg.len() - 2..], &[0xFF, 0xD9], "EOI");
            // Locate SOF0 marker and verify exact width/height fields.
            let sof = jpeg
                .windows(2)
                .position(|win| win == [0xFF, 0xC0])
                .expect("SOF0 marker");
            let encoded_h = u16::from_be_bytes([jpeg[sof + 5], jpeg[sof + 6]]);
            let encoded_w = u16::from_be_bytes([jpeg[sof + 7], jpeg[sof + 8]]);
            assert_eq!(u32::from(encoded_w), w);
            assert_eq!(u32::from(encoded_h), h);
        }
    }

    #[test]
    fn downscales_bgra_with_y_invert_and_preserves_colors() {
        // 4x4 BGRA buffer: top row (y=0 in memory) is red when inverted -> bottom row.
        // Bottom row (y=3 in memory) is green when inverted -> top row.
        let mut bgra = vec![0u8; 4 * 4 * 4];
        for y in 0..4 {
            for x in 0..4 {
                let off = (y * 4 + x) * 4;
                if y < 2 {
                    bgra[off] = 0; // B
                    bgra[off + 1] = 0; // G
                    bgra[off + 2] = 240; // R
                    bgra[off + 3] = 255; // A
                } else {
                    bgra[off] = 0;
                    bgra[off + 1] = 220;
                    bgra[off + 2] = 0;
                    bgra[off + 3] = 255;
                }
            }
        }
        let (rgb, ow, oh) =
            downscale_to_rgb(&bgra, 4, 4, 16, PixelFormat::Bgra32, true, 2, 2).unwrap();
        assert_eq!((ow, oh), (2, 2));
        // Top-left pixel should be green (from bottom half of inverted source).
        assert!(rgb[1] > 200 && rgb[0] < 10);
        // Bottom-left pixel should be red (from top half of inverted source).
        let bl = 2 * 3;
        assert!(rgb[bl] > 200 && rgb[bl + 1] < 10);
    }

    #[test]
    fn budgeted_encoder_shrinks_quality_when_over_budget() {
        let mut rgb = vec![0u8; 640 * 360 * 3];
        // High-frequency pseudo-random noise stresses JPEG size.
        let mut x: u32 = 0x1234_5678;
        for byte in &mut rgb {
            x ^= x << 13;
            x ^= x >> 17;
            x ^= x << 5;
            *byte = (x & 0xFF) as u8;
        }
        let high = encode_rgb(&rgb, 640, 360, 88).unwrap();
        let budgeted = encode_rgb_budgeted(&rgb, 640, 360, 88, high.len() / 2).unwrap();
        assert!(budgeted.len() < high.len());
    }
}
