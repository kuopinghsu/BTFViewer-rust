//! A from-scratch DEFLATE decompressor (RFC 1951), used by [`super::gzip`]
//! to read `.btf.gz` files. Implemented here rather than pulling in a
//! `flate2`/`miniz_oxide` dependency because this crate stays
//! dependency-free by design (see the workspace `Cargo.toml`) — the same
//! reasoning that led every BTF text-format grammar in this crate to be
//! hand-written instead of using `regex`.
//!
//! Covers the whole of RFC 1951: stored, fixed-Huffman, and
//! dynamic-Huffman blocks, LZ77 length/distance back-references, and the
//! code-length run-length encoding (symbols 16/17/18) dynamic blocks use
//! to compress their own Huffman tables. Does not implement any of the
//! *container* formats built on top of DEFLATE (gzip, zlib, PNG, …) —
//! that's [`super::gzip`]'s job.

use std::collections::HashMap;
use std::fmt;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum InflateError {
    UnexpectedEndOfInput,
    ReservedBlockType,
    StoredBlockLengthMismatch,
    InvalidHuffmanCode,
    TooManyCodeLengths,
    DistanceTooFar,
    /// The stream would inflate past the caller's output cap (see
    /// [`inflate_limited`]) — decompression-bomb protection.
    OutputLimitExceeded,
}

impl fmt::Display for InflateError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let msg = match self {
            InflateError::UnexpectedEndOfInput => "unexpected end of DEFLATE input",
            InflateError::ReservedBlockType => "reserved DEFLATE block type (BTYPE=3)",
            InflateError::StoredBlockLengthMismatch => "stored block LEN/NLEN mismatch",
            InflateError::InvalidHuffmanCode => "invalid Huffman code in DEFLATE stream",
            InflateError::TooManyCodeLengths => "dynamic block declared too many code lengths",
            InflateError::DistanceTooFar => {
                "back-reference distance exceeds output produced so far"
            }
            InflateError::OutputLimitExceeded => "decompressed data exceeds the size limit",
        };
        f.write_str(msg)
    }
}

impl std::error::Error for InflateError {}

/// Reads a DEFLATE bitstream LSB-first within each byte. RFC 1951 §3.1.1:
/// "packing bits from LSB to MSB" for the byte stream itself, and — a
/// separate rule — "Huffman codes are packed starting with the
/// most-significant bit of the code," which is why [`HuffmanTable::decode`]
/// builds its running `code` value MSB-first from bits that this reader
/// still hands out LSB-of-byte-first; the two rules aren't in conflict,
/// they describe different things (byte-to-bit unpacking vs. how a
/// multi-bit Huffman code's *own* bits are ordered within the unpacked
/// stream).
struct BitReader<'a> {
    data: &'a [u8],
    byte_pos: usize,
    bit_pos: u8, // 0..=7, next bit to read within data[byte_pos], LSB = bit 0.
}

impl<'a> BitReader<'a> {
    fn new(data: &'a [u8]) -> Self {
        BitReader {
            data,
            byte_pos: 0,
            bit_pos: 0,
        }
    }

    fn read_bit(&mut self) -> Result<u32, InflateError> {
        let byte = *self
            .data
            .get(self.byte_pos)
            .ok_or(InflateError::UnexpectedEndOfInput)?;
        let bit = (byte >> self.bit_pos) & 1;
        self.bit_pos += 1;
        if self.bit_pos == 8 {
            self.bit_pos = 0;
            self.byte_pos += 1;
        }
        Ok(bit as u32)
    }

    /// Reads `n` bits (`n <= 32`) as a little-endian integer — the "data
    /// element" packing rule, for anything that isn't itself a Huffman
    /// code (block headers, HLIT/HDIST/HCLEN, extra-bit fields, stored
    /// block lengths).
    fn read_bits(&mut self, n: u32) -> Result<u32, InflateError> {
        let mut value = 0u32;
        for i in 0..n {
            value |= self.read_bit()? << i;
        }
        Ok(value)
    }

    /// Discards any partial byte so the next read starts at a byte
    /// boundary — required before a stored block's LEN/NLEN fields.
    fn align_to_byte(&mut self) {
        if self.bit_pos != 0 {
            self.bit_pos = 0;
            self.byte_pos += 1;
        }
    }

    fn read_bytes(&mut self, n: usize) -> Result<&'a [u8], InflateError> {
        debug_assert_eq!(self.bit_pos, 0, "read_bytes requires byte alignment");
        let end = self
            .byte_pos
            .checked_add(n)
            .filter(|&e| e <= self.data.len())
            .ok_or(InflateError::UnexpectedEndOfInput)?;
        let slice = &self.data[self.byte_pos..end];
        self.byte_pos = end;
        Ok(slice)
    }
}

/// A canonical Huffman decode table built from a per-symbol code-length
/// array, per RFC 1951 §3.2.2. `lengths[sym] == 0` means "symbol unused."
struct HuffmanTable {
    /// `(code_length, code_value) -> symbol`. A `HashMap` keyed this way
    /// (rather than a length-indexed array of code->symbol maps) keeps the
    /// decode loop in [`HuffmanTable::decode`] uniform regardless of
    /// alphabet size; this runs once per file load, not once per rendered
    /// frame, so a hash lookup per bit is not a hot-path performance
    /// concern the way it would be for the LOD timeline renderer.
    codes: HashMap<(u8, u16), u16>,
    max_len: u8,
}

impl HuffmanTable {
    fn from_lengths(lengths: &[u8]) -> Result<HuffmanTable, InflateError> {
        let max_len = lengths.iter().copied().max().unwrap_or(0);
        if max_len == 0 {
            return Ok(HuffmanTable {
                codes: HashMap::new(),
                max_len: 0,
            });
        }
        let mut bl_count = vec![0u32; max_len as usize + 1];
        for &len in lengths {
            if len > 0 {
                bl_count[len as usize] += 1;
            }
        }
        let mut next_code = vec![0u32; max_len as usize + 1];
        let mut code = 0u32;
        for bits in 1..=max_len as usize {
            code = (code + bl_count[bits - 1]) << 1;
            next_code[bits] = code;
        }
        let mut codes = HashMap::new();
        for (sym, &len) in lengths.iter().enumerate() {
            if len == 0 {
                continue;
            }
            let assigned = next_code[len as usize];
            next_code[len as usize] += 1;
            if assigned > u16::MAX as u32 {
                return Err(InflateError::InvalidHuffmanCode);
            }
            codes.insert((len, assigned as u16), sym as u16);
        }
        Ok(HuffmanTable { codes, max_len })
    }

    fn decode(&self, bits: &mut BitReader) -> Result<u16, InflateError> {
        let mut code: u16 = 0;
        for len in 1..=self.max_len {
            code = (code << 1) | bits.read_bit()? as u16;
            if let Some(&sym) = self.codes.get(&(len, code)) {
                return Ok(sym);
            }
        }
        Err(InflateError::InvalidHuffmanCode)
    }
}

/// RFC 1951 §3.2.6's fixed literal/length code lengths: 0-143 -> 8 bits,
/// 144-255 -> 9 bits, 256-279 -> 7 bits, 280-287 -> 8 bits.
fn fixed_lit_len_table() -> HuffmanTable {
    let mut lengths = [0u8; 288];
    for (sym, len) in lengths.iter_mut().enumerate() {
        *len = match sym {
            0..=143 => 8,
            144..=255 => 9,
            256..=279 => 7,
            _ => 8,
        };
    }
    HuffmanTable::from_lengths(&lengths).expect("fixed literal/length table is always valid")
}

/// RFC 1951 §3.2.6's fixed distance code lengths: all 30 codes get 5 bits
/// (the alphabet only defines 30 of the 32 possible 5-bit codes; the
/// other two never appear in a well-formed stream).
fn fixed_dist_table() -> HuffmanTable {
    let lengths = [5u8; 30];
    HuffmanTable::from_lengths(&lengths).expect("fixed distance table is always valid")
}

/// `(base_length, extra_bits)` for length code `257 + index`. RFC 1951
/// §3.2.5.
const LENGTH_TABLE: [(u32, u32); 29] = [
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

/// `(base_distance, extra_bits)` for distance code `index`. RFC 1951
/// §3.2.5.
const DISTANCE_TABLE: [(u32, u32); 30] = [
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

/// The order RFC 1951 §3.2.7 lists the 19 code-length-alphabet lengths in
/// a dynamic block's header — not numeric order, so it needs its own
/// table.
const CODE_LENGTH_ORDER: [usize; 19] = [
    16, 17, 18, 0, 8, 7, 9, 6, 10, 5, 11, 4, 12, 3, 13, 2, 14, 1, 15,
];

/// Decompresses a raw DEFLATE stream (no gzip/zlib header — see
/// [`super::gzip::decompress`] for that). Port of RFC 1951's decoding
/// algorithm end to end.
pub fn inflate(data: &[u8]) -> Result<Vec<u8>, InflateError> {
    inflate_limited(data, usize::MAX)
}

/// [`inflate`] that fails with [`InflateError::OutputLimitExceeded`] as
/// soon as the output would exceed `limit` bytes, so a small hostile
/// archive can't expand into unbounded memory.
pub fn inflate_limited(data: &[u8], limit: usize) -> Result<Vec<u8>, InflateError> {
    let mut bits = BitReader::new(data);
    let mut out: Vec<u8> = Vec::new();

    loop {
        let bfinal = bits.read_bit()?;
        let btype = bits.read_bits(2)?;
        match btype {
            0 => inflate_stored_block(&mut bits, &mut out, limit)?,
            1 => inflate_huffman_block(
                &mut bits,
                &fixed_lit_len_table(),
                &fixed_dist_table(),
                &mut out,
                limit,
            )?,
            2 => {
                let (lit_len_table, dist_table) = read_dynamic_tables(&mut bits)?;
                inflate_huffman_block(&mut bits, &lit_len_table, &dist_table, &mut out, limit)?;
            }
            _ => return Err(InflateError::ReservedBlockType),
        }
        if bfinal == 1 {
            break;
        }
    }

    Ok(out)
}

fn inflate_stored_block(
    bits: &mut BitReader,
    out: &mut Vec<u8>,
    limit: usize,
) -> Result<(), InflateError> {
    bits.align_to_byte();
    let len_bytes = bits.read_bytes(4)?;
    let len = u16::from_le_bytes([len_bytes[0], len_bytes[1]]);
    let nlen = u16::from_le_bytes([len_bytes[2], len_bytes[3]]);
    if nlen != !len {
        return Err(InflateError::StoredBlockLengthMismatch);
    }
    if out.len() + len as usize > limit {
        return Err(InflateError::OutputLimitExceeded);
    }
    out.extend_from_slice(bits.read_bytes(len as usize)?);
    Ok(())
}

fn inflate_huffman_block(
    bits: &mut BitReader,
    lit_len_table: &HuffmanTable,
    dist_table: &HuffmanTable,
    out: &mut Vec<u8>,
    limit: usize,
) -> Result<(), InflateError> {
    loop {
        if out.len() >= limit {
            // Only an end-of-block symbol may follow once the cap is reached.
            if lit_len_table.decode(bits)? == 256 {
                return Ok(());
            }
            return Err(InflateError::OutputLimitExceeded);
        }
        let symbol = lit_len_table.decode(bits)?;
        match symbol {
            0..=255 => out.push(symbol as u8),
            256 => return Ok(()), // end of block
            257..=285 => {
                let (base, extra_bits) = LENGTH_TABLE[(symbol - 257) as usize];
                let length = base + bits.read_bits(extra_bits)?;

                let dist_symbol = dist_table.decode(bits)?;
                let (dbase, dextra_bits) = *DISTANCE_TABLE
                    .get(dist_symbol as usize)
                    .ok_or(InflateError::InvalidHuffmanCode)?;
                let distance = dbase + bits.read_bits(dextra_bits)?;

                if distance as usize > out.len() {
                    return Err(InflateError::DistanceTooFar);
                }
                if out.len() + length as usize > limit {
                    return Err(InflateError::OutputLimitExceeded);
                }
                let start = out.len() - distance as usize;
                for i in 0..length as usize {
                    out.push(out[start + i]);
                }
            }
            _ => return Err(InflateError::InvalidHuffmanCode), // 286/287: unused
        }
    }
}

/// Reads a dynamic block's header (RFC 1951 §3.2.7) and builds the two
/// Huffman tables it describes.
fn read_dynamic_tables(bits: &mut BitReader) -> Result<(HuffmanTable, HuffmanTable), InflateError> {
    let hlit = bits.read_bits(5)? + 257;
    let hdist = bits.read_bits(5)? + 1;
    let hclen = bits.read_bits(4)? + 4;

    let mut code_length_lengths = [0u8; 19];
    for i in 0..hclen as usize {
        code_length_lengths[CODE_LENGTH_ORDER[i]] = bits.read_bits(3)? as u8;
    }
    let code_length_table = HuffmanTable::from_lengths(&code_length_lengths)?;

    let total = (hlit + hdist) as usize;
    let mut lengths: Vec<u8> = Vec::with_capacity(total);
    while lengths.len() < total {
        let symbol = code_length_table.decode(bits)?;
        match symbol {
            0..=15 => lengths.push(symbol as u8),
            16 => {
                let &prev = lengths.last().ok_or(InflateError::InvalidHuffmanCode)?;
                let repeat = 3 + bits.read_bits(2)?;
                for _ in 0..repeat {
                    lengths.push(prev);
                }
            }
            17 => {
                let repeat = 3 + bits.read_bits(3)?;
                lengths.resize(lengths.len() + repeat as usize, 0);
            }
            18 => {
                let repeat = 11 + bits.read_bits(7)?;
                lengths.resize(lengths.len() + repeat as usize, 0);
            }
            _ => return Err(InflateError::InvalidHuffmanCode),
        }
        if lengths.len() > total {
            return Err(InflateError::TooManyCodeLengths);
        }
    }

    let lit_len_table = HuffmanTable::from_lengths(&lengths[..hlit as usize])?;
    let dist_table = HuffmanTable::from_lengths(&lengths[hlit as usize..])?;
    Ok((lit_len_table, dist_table))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn inflates_a_single_stored_block() {
        // BFINAL=1, BTYPE=00 (stored), then byte-aligned LEN/NLEN/data.
        // Header bits "1 00" packed LSB-first into one byte: bit0=1
        // (BFINAL), bits1-2=00 (BTYPE) -> byte value 0b00000001 = 0x01.
        let mut data = vec![0x01u8];
        let payload = b"hello, deflate!";
        data.extend_from_slice(&(payload.len() as u16).to_le_bytes());
        data.extend_from_slice(&(!(payload.len() as u16)).to_le_bytes());
        data.extend_from_slice(payload);
        assert_eq!(inflate(&data).unwrap(), payload);
    }

    #[test]
    fn a_stored_block_length_mismatch_is_rejected() {
        let mut data = vec![0x01u8];
        data.extend_from_slice(&5u16.to_le_bytes());
        data.extend_from_slice(&5u16.to_le_bytes()); // should be !5, not 5
        data.extend_from_slice(b"abcde");
        assert_eq!(inflate(&data), Err(InflateError::StoredBlockLengthMismatch));
    }

    #[test]
    fn huffman_table_round_trips_a_small_canonical_code() {
        // RFC 1951 §3.2.2's own worked example: symbols A/B/C/D with
        // lengths 2/1/3/3 -> codes 10/0/110/111.
        let lengths = [2u8, 1, 3, 3];
        let table = HuffmanTable::from_lengths(&lengths).unwrap();
        assert_eq!(table.codes[&(1, 0b0)], 1); // B
        assert_eq!(table.codes[&(2, 0b10)], 0); // A
        assert_eq!(table.codes[&(3, 0b110)], 2); // C
        assert_eq!(table.codes[&(3, 0b111)], 3); // D
    }

    #[test]
    fn a_reserved_block_type_is_rejected() {
        // BFINAL=1, BTYPE=11 (reserved): bits "1 11" -> 0b00000111 = 0x07.
        assert_eq!(inflate(&[0x07]), Err(InflateError::ReservedBlockType));
    }

    #[test]
    fn inflates_a_fixed_huffman_block_with_back_references() {
        // Real raw-DEFLATE bytes for a repeated phrase, generated with
        // Python's `zlib.compressobj(9, zlib.DEFLATED, -15)` (wbits=-15 ==
        // raw DEFLATE, no zlib header/trailer) — exercises fixed-Huffman
        // literals *and* the LZ77 length/distance back-reference path
        // (the phrase repeats 3 times), not hand-encoded bit-by-bit.
        #[rustfmt::skip]
        let compressed: [u8; 25] = [
            43, 201, 72, 85, 40, 44, 205, 76, 206, 86, 72, 42, 202, 47, 207,
            83, 72, 203, 175, 80, 40, 33, 78, 12, 0,
        ];
        let expected = b"the quick brown fox the quick brown fox the quick brown fox";
        assert_eq!(inflate(&compressed).unwrap(), expected);
    }

    #[test]
    fn inflates_a_dynamic_huffman_block() {
        // Real raw-DEFLATE bytes (same tool/settings as the fixed-Huffman
        // test above, level 6) for a longer, skewed-frequency text chosen
        // because it makes zlib actually emit BTYPE=2 — confirmed by
        // checking the compressed output's own BTYPE field while
        // generating this vector, not assumed. Exercises the code-length
        // run-length symbols (16/17/18) and both custom tables, not just
        // the fixed ones the test above covers.
        let text = "the quick brown fox jumps over the lazy dog ".repeat(3)
            + &"zzz qqq xxx yyy wwww vvvv uuuu ".repeat(5)
            + &"a".repeat(68);
        #[rustfmt::skip]
        let compressed: [u8; 72] = [
            197, 202, 201, 13, 128, 48, 12, 68, 209, 86, 166, 181, 176, 239,
            198, 33, 139, 237, 234, 177, 168, 1, 196, 187, 141, 254, 164, 169,
            7, 231, 185, 93, 209, 68, 170, 7, 6, 18, 44, 121, 63, 47, 80, 233,
            35, 146, 231, 45, 152, 162, 163, 241, 25, 95, 124, 205, 12, 204,
            12, 17, 129, 170, 162, 58, 20, 135, 236, 126, 205, 225, 5, 55,
        ];
        assert_eq!(inflate(&compressed).unwrap(), text.as_bytes());
    }
}
