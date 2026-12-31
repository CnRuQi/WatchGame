use std::fs;
use std::path::Path;

use crate::controller::OverlayError;

const PNG_SIGNATURE: [u8; 8] = [137, 80, 78, 71, 13, 10, 26, 10];
const MAX_STORED_BLOCK: usize = 65_535;

/// Compute IEEE 802.3 CRC-32 used by PNG chunks.
fn crc32(chunk_type: &[u8; 4], data: &[u8]) -> u32 {
    let mut crc = 0xFFFF_FFFFu32;
    for &byte in chunk_type.iter().chain(data.iter()) {
        crc ^= byte as u32;
        for _ in 0..8 {
            let mask = (crc & 1).wrapping_neg();
            crc = (crc >> 1) ^ (0xEDB8_8320 & mask);
        }
    }
    !crc
}

/// Compute Adler-32 checksum required at the tail of a zlib stream.
fn adler32(data: &[u8]) -> u32 {
    const MOD_ADLER: u32 = 65_521;
    let mut a = 1u32;
    let mut b = 0u32;
    for &byte in data {
        a = (a + byte as u32) % MOD_ADLER;
        b = (b + a) % MOD_ADLER;
    }
    (b << 16) | a
}

fn push_chunk(out: &mut Vec<u8>, chunk_type: &[u8; 4], data: &[u8]) {
    let len = data.len() as u32;
    out.extend_from_slice(&len.to_be_bytes());
    out.extend_from_slice(chunk_type);
    out.extend_from_slice(data);
    let crc = crc32(chunk_type, data);
    out.extend_from_slice(&crc.to_be_bytes());
}

/// Encode a straight 8-bit RGBA buffer into a compliant lossless PNG byte stream
/// using stored DEFLATE blocks (zero external dependencies).
pub fn encode_rgba_png(rgba: &[u8], width: u32, height: u32) -> Result<Vec<u8>, OverlayError> {
    if width == 0 || height == 0 {
        return Err(OverlayError::Png(
            "image dimensions must be non-zero".to_string(),
        ));
    }
    let row_bytes = (width as usize)
        .checked_mul(4)
        .ok_or_else(|| OverlayError::Png("image width overflow".to_string()))?;
    let expected_len = row_bytes
        .checked_mul(height as usize)
        .ok_or_else(|| OverlayError::Png("image byte size overflow".to_string()))?;
    if rgba.len() != expected_len {
        return Err(OverlayError::Png(format!(
            "buffer length mismatch: got {}, expected {expected_len}",
            rgba.len()
        )));
    }

    // Build unfiltered scanlines: filter byte 0x00 followed by RGBA row data.
    let raw_row_len = row_bytes
        .checked_add(1)
        .ok_or_else(|| OverlayError::Png("scanline size overflow".to_string()))?;
    let raw_len = raw_row_len
        .checked_mul(height as usize)
        .ok_or_else(|| OverlayError::Png("raw scanline buffer overflow".to_string()))?;
    let mut raw = Vec::with_capacity(raw_len);
    for row in rgba.chunks_exact(row_bytes) {
        raw.push(0);
        raw.extend_from_slice(row);
    }

    // Wrap raw scanlines in a minimal valid zlib stream with stored DEFLATE blocks.
    let block_count = raw.len().div_ceil(MAX_STORED_BLOCK).max(1);
    let mut zlib = Vec::with_capacity(2 + raw.len() + block_count * 5 + 4);
    zlib.push(0x78); // CM=8 (deflate), CINFO=7 (32K window)
    zlib.push(0x01); // FCHECK valid for 0x7801 (no compression, no preset dict)

    let chunks: Vec<&[u8]> = raw.chunks(MAX_STORED_BLOCK).collect();
    for (idx, chunk) in chunks.iter().enumerate() {
        let is_last = idx + 1 == chunks.len();
        zlib.push(if is_last { 0x01 } else { 0x00 }); // BFINAL + BTYPE=00 (stored)
        let len = chunk.len() as u16;
        let nlen = !len;
        zlib.extend_from_slice(&len.to_le_bytes());
        zlib.extend_from_slice(&nlen.to_le_bytes());
        zlib.extend_from_slice(chunk);
    }
    zlib.extend_from_slice(&adler32(&raw).to_be_bytes());

    let mut ihdr = [0u8; 13];
    ihdr[0..4].copy_from_slice(&width.to_be_bytes());
    ihdr[4..8].copy_from_slice(&height.to_be_bytes());
    ihdr[8] = 8; // bit depth
    ihdr[9] = 6; // color type RGBA
    ihdr[10] = 0; // compression method deflate
    ihdr[11] = 0; // filter method adaptive
    ihdr[12] = 0; // interlace none

    let mut png = Vec::with_capacity(PNG_SIGNATURE.len() + 25 + zlib.len() + 24);
    png.extend_from_slice(&PNG_SIGNATURE);
    push_chunk(&mut png, b"IHDR", &ihdr);
    push_chunk(&mut png, b"IDAT", &zlib);
    push_chunk(&mut png, b"IEND", &[]);
    Ok(png)
}

/// Encode a straight RGBA8 pixel buffer and write it as a PNG file at `path`.
pub fn write_rgba_png(
    path: &Path,
    rgba: &[u8],
    width: u32,
    height: u32,
) -> Result<(), OverlayError> {
    let bytes = encode_rgba_png(rgba, width, height)?;
    if let Some(parent) = path.parent() {
        if !parent.as_os_str().is_empty() {
            fs::create_dir_all(parent)
                .map_err(|e| OverlayError::Png(format!("create_dir_all failed: {e}")))?;
        }
    }
    fs::write(path, &bytes).map_err(|e| OverlayError::Png(format!("write failed: {e}")))
}
