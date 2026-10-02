//! gzip container support (RFC 1952) for `.btf.gz`/`.gz` files, built on
//! top of [`super::inflate`]'s from-scratch DEFLATE decoder. Port of
//! Python's `gzip.open(path, "rt", ...)` call in `parser.py`'s
//! `_open_btf_text` — behavior, not implementation: this only needs to
//! read a single-member gzip stream (what any real BTFViewer `.gz` export
//! produces), not write one, and doesn't need to support the rarer
//! multi-member-concatenation case real gzip files may have.

use std::fmt;

use super::inflate::{inflate_limited, InflateError};

/// Largest decompressed output accepted (decompression-bomb guard; same
/// cap as bzip2 and ZIP members).
pub const MAX_OUTPUT_BYTES: usize = 4 * 1024 * 1024 * 1024;

const MAGIC: [u8; 2] = [0x1f, 0x8b];
const FLG_FTEXT: u8 = 0x01;
const FLG_FHCRC: u8 = 0x02;
const FLG_FEXTRA: u8 = 0x04;
const FLG_FNAME: u8 = 0x08;
const FLG_FCOMMENT: u8 = 0x10;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GzipError {
    NotGzip,
    UnsupportedCompressionMethod(u8),
    TruncatedHeader,
    TruncatedTrailer,
    Inflate(InflateError),
    Crc32Mismatch { expected: u32, actual: u32 },
    SizeMismatch { expected: u32, actual: u32 },
}

impl fmt::Display for GzipError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            GzipError::NotGzip => write!(f, "not a gzip stream (bad magic bytes)"),
            GzipError::UnsupportedCompressionMethod(cm) => {
                write!(f, "unsupported gzip compression method {cm} (only 8/DEFLATE is supported)")
            }
            GzipError::TruncatedHeader => write!(f, "truncated gzip header"),
            GzipError::TruncatedTrailer => write!(f, "truncated gzip trailer (CRC32/ISIZE)"),
            GzipError::Inflate(e) => write!(f, "gzip payload: {e}"),
            GzipError::Crc32Mismatch { expected, actual } => write!(
                f,
                "gzip CRC32 mismatch: header says {expected:#010x}, decompressed data is {actual:#010x}"
            ),
            GzipError::SizeMismatch { expected, actual } => write!(
                f,
                "gzip ISIZE mismatch: header says {expected} bytes, decompressed data is {actual} bytes"
            ),
        }
    }
}

impl std::error::Error for GzipError {}

impl From<InflateError> for GzipError {
    fn from(e: InflateError) -> Self {
        GzipError::Inflate(e)
    }
}

/// Whether `bytes` starts with the gzip magic (`\x1f\x8b`) — the same
/// sniff `_sniff_compression` uses before falling back to the file
/// extension. Callers should check this (or sniff by extension
/// themselves) before calling [`decompress`], which assumes it's already
/// been established that this is a gzip stream.
pub fn is_gzip(bytes: &[u8]) -> bool {
    bytes.starts_with(&MAGIC)
}

/// Decompresses a single-member gzip stream, verifying the trailer's
/// CRC32 and ISIZE against the actual decompressed output (V1's own
/// `gzip` module does the same verification implicitly via Python's
/// standard library — this reproduces that behavior explicitly, not as
/// extra hardening V1 lacks).
pub fn decompress(bytes: &[u8]) -> Result<Vec<u8>, GzipError> {
    if !is_gzip(bytes) {
        return Err(GzipError::NotGzip);
    }
    if bytes.len() < 10 {
        return Err(GzipError::TruncatedHeader);
    }
    let cm = bytes[2];
    if cm != 8 {
        return Err(GzipError::UnsupportedCompressionMethod(cm));
    }
    let flg = bytes[3];
    // bytes[4..8] MTIME, bytes[8] XFL, bytes[9] OS — not needed to decode.
    let mut pos = 10usize;

    if flg & FLG_FEXTRA != 0 {
        let xlen = read_u16_le(bytes, pos)? as usize;
        pos = pos.checked_add(2).ok_or(GzipError::TruncatedHeader)?;
        pos = pos.checked_add(xlen).ok_or(GzipError::TruncatedHeader)?;
        if pos > bytes.len() {
            return Err(GzipError::TruncatedHeader);
        }
    }
    if flg & FLG_FNAME != 0 {
        pos = skip_null_terminated(bytes, pos)?;
    }
    if flg & FLG_FCOMMENT != 0 {
        pos = skip_null_terminated(bytes, pos)?;
    }
    if flg & FLG_FHCRC != 0 {
        pos = pos.checked_add(2).ok_or(GzipError::TruncatedHeader)?;
        if pos > bytes.len() {
            return Err(GzipError::TruncatedHeader);
        }
    }
    // FTEXT (ASCII hint) carries no decoding requirement either way.
    let _ = flg & FLG_FTEXT;

    if bytes.len() < pos + 8 {
        return Err(GzipError::TruncatedTrailer);
    }
    let payload = &bytes[pos..bytes.len() - 8];
    let trailer = &bytes[bytes.len() - 8..];
    let expected_crc32 = u32::from_le_bytes([trailer[0], trailer[1], trailer[2], trailer[3]]);
    let expected_isize = u32::from_le_bytes([trailer[4], trailer[5], trailer[6], trailer[7]]);

    let decompressed = inflate_limited(payload, MAX_OUTPUT_BYTES)?;

    let actual_crc32 = crc32(&decompressed);
    if actual_crc32 != expected_crc32 {
        return Err(GzipError::Crc32Mismatch {
            expected: expected_crc32,
            actual: actual_crc32,
        });
    }
    let actual_isize = decompressed.len() as u32; // ISIZE is mod 2^32, matching a wrapping cast here.
    if actual_isize != expected_isize {
        return Err(GzipError::SizeMismatch {
            expected: expected_isize,
            actual: actual_isize,
        });
    }

    Ok(decompressed)
}

fn read_u16_le(bytes: &[u8], pos: usize) -> Result<u16, GzipError> {
    let b = bytes.get(pos..pos + 2).ok_or(GzipError::TruncatedHeader)?;
    Ok(u16::from_le_bytes([b[0], b[1]]))
}

fn skip_null_terminated(bytes: &[u8], pos: usize) -> Result<usize, GzipError> {
    let rest = bytes.get(pos..).ok_or(GzipError::TruncatedHeader)?;
    let nul = rest
        .iter()
        .position(|&b| b == 0)
        .ok_or(GzipError::TruncatedHeader)?;
    Ok(pos + nul + 1)
}

/// Wraps `data` in a valid gzip member using *stored* (uncompressed)
/// deflate blocks — enough for writing a `.btf.gz` slice without a
/// compressor. Readers (this crate, `gzip -d`, Python's `gzip`) accept it;
/// the output is larger than V1's zlib-compressed file but decodes to the
/// same bytes. `mtime` is 0, so the output is deterministic.
pub fn compress_stored(data: &[u8]) -> Vec<u8> {
    let mut out = vec![0x1f, 0x8b, 8, 0, 0, 0, 0, 0, 0, 0xff];
    out.extend_from_slice(&deflate_stored(data));
    out.extend_from_slice(&crc32(data).to_le_bytes());
    out.extend_from_slice(&(data.len() as u32).to_le_bytes());
    out
}

/// A raw DEFLATE stream of *stored* blocks (no compression) — the payload
/// [`compress_stored`] wraps in gzip, and what a PNG/zlib writer wraps in
/// zlib.
pub fn deflate_stored(data: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(data.len() + data.len() / 0xFFFF * 5 + 5);
    let mut chunks = data.chunks(0xFFFF).peekable();
    if chunks.peek().is_none() {
        out.extend_from_slice(&[1, 0, 0, 0xff, 0xff]);
    }
    while let Some(chunk) = chunks.next() {
        let last = chunks.peek().is_none();
        let len = chunk.len() as u16;
        out.push(u8::from(last));
        out.extend_from_slice(&len.to_le_bytes());
        out.extend_from_slice(&(!len).to_le_bytes());
        out.extend_from_slice(chunk);
    }
    out
}

/// IEEE CRC-32 (poly `0xEDB88320` reflected, init `0xFFFFFFFF`, final XOR
/// `0xFFFFFFFF`) — the checksum gzip's trailer uses. A small table built
/// on first use rather than a `const` array literal; this runs once per
/// file load, not per frame, so the tiny one-time setup cost doesn't
/// matter the way it would on a rendering hot path.
pub fn crc32(data: &[u8]) -> u32 {
    let table = crc32_table();
    let mut crc = 0xFFFF_FFFFu32;
    for &byte in data {
        let idx = ((crc ^ byte as u32) & 0xFF) as usize;
        crc = table[idx] ^ (crc >> 8);
    }
    crc ^ 0xFFFF_FFFF
}

fn crc32_table() -> [u32; 256] {
    let mut table = [0u32; 256];
    for (i, entry) in table.iter_mut().enumerate() {
        let mut c = i as u32;
        for _ in 0..8 {
            c = if c & 1 != 0 {
                0xEDB8_8320 ^ (c >> 1)
            } else {
                c >> 1
            };
        }
        *entry = c;
    }
    table
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn compress_stored_round_trips_through_decompress() {
        for data in [Vec::new(), b"hello\n".to_vec(), vec![b'x'; 200_000]] {
            let gz = compress_stored(&data);
            assert!(is_gzip(&gz));
            assert_eq!(decompress(&gz).expect("stored gzip decodes"), data);
        }
    }

    #[test]
    fn is_gzip_checks_the_magic_bytes_only() {
        assert!(is_gzip(&[0x1f, 0x8b, 0x08, 0x00]));
        assert!(!is_gzip(&[0x50, 0x4b])); // "PK" (zip)
        assert!(!is_gzip(&[]));
    }

    #[test]
    fn crc32_matches_known_test_vectors() {
        assert_eq!(crc32(b""), 0);
        assert_eq!(crc32(b"123456789"), 0xCBF4_3926);
        assert_eq!(
            crc32(b"The quick brown fox jumps over the lazy dog"),
            0x414F_A339
        );
    }

    #[test]
    fn decompress_rejects_non_gzip_input() {
        assert_eq!(decompress(b"not gzip"), Err(GzipError::NotGzip));
    }

    #[test]
    fn round_trips_a_real_gzip_file_made_by_python() {
        // Real gzip bytes for "hello, gzip!\n", produced with Python's
        // `gzip.compress(b"hello, gzip!\n", mtime=0)` — not hand-encoded.
        #[rustfmt::skip]
        let gz: [u8; 33] = [
            0x1f, 0x8b, 0x08, 0x00, 0x00, 0x00, 0x00, 0x00, 0x02, 0xff,
            0xcb, 0x48, 0xcd, 0xc9, 0xc9, 0xd7, 0x51, 0x48, 0xaf, 0xca,
            0x2c, 0x50, 0xe4, 0x02, 0x00, 0xf0, 0x5f, 0xd8, 0x40, 0x0d,
            0x00, 0x00, 0x00,
        ];
        assert_eq!(decompress(&gz).unwrap(), b"hello, gzip!\n");
    }
}
