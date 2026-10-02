//! A from-scratch bzip2 decompressor for `.btf.bz2` traces (V1 reads them
//! with Python's `bz2` module). Dependency-free like [`super::inflate`].
//!
//! Decodes the whole format: stream header, per-block Huffman tables and
//! selectors, RUNA/RUNB zero runs, move-to-front, inverse Burrows–Wheeler,
//! the final run-length pass, per-block and combined CRCs, and
//! concatenated streams (what `pbzip2` writes; Python's `bz2` accepts
//! them too). The long-deprecated "randomised" block mode is refused with
//! an error rather than silently mis-decoded. Output is capped (bomb
//! protection) like [`super::zip`].

use std::fmt;

/// Refuse to decompress past this many bytes (4 GiB).
pub const MAX_OUTPUT_BYTES: usize = 4 * 1024 * 1024 * 1024;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Bzip2Error {
    NotBzip2,
    UnexpectedEnd,
    BadBlockMagic,
    RandomisedBlock,
    BadHuffmanTable,
    BadSelector,
    BadOrigPtr,
    BlockTooLarge,
    BlockCrcMismatch,
    StreamCrcMismatch,
    OutputLimitExceeded,
}

impl fmt::Display for Bzip2Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Bzip2Error::NotBzip2 => "not a bzip2 stream",
            Bzip2Error::UnexpectedEnd => "unexpected end of bzip2 data",
            Bzip2Error::BadBlockMagic => "corrupt bzip2 block header",
            Bzip2Error::RandomisedBlock => "randomised bzip2 blocks are not supported",
            Bzip2Error::BadHuffmanTable => "corrupt bzip2 Huffman table",
            Bzip2Error::BadSelector => "corrupt bzip2 selector list",
            Bzip2Error::BadOrigPtr => "corrupt bzip2 block (BWT origin out of range)",
            Bzip2Error::BlockTooLarge => "bzip2 block exceeds its declared size",
            Bzip2Error::BlockCrcMismatch => "bzip2 block CRC mismatch",
            Bzip2Error::StreamCrcMismatch => "bzip2 stream CRC mismatch",
            Bzip2Error::OutputLimitExceeded => "decompressed data exceeds the size limit",
        })
    }
}

impl std::error::Error for Bzip2Error {}

/// `BZh` + a block-size digit.
pub fn is_bzip2(bytes: &[u8]) -> bool {
    bytes.len() >= 4 && bytes.starts_with(b"BZh") && (b'1'..=b'9').contains(&bytes[3])
}

struct Bits<'a> {
    data: &'a [u8],
    pos: usize, // bit position
}

impl<'a> Bits<'a> {
    fn bit(&mut self) -> Result<u32, Bzip2Error> {
        let byte = *self
            .data
            .get(self.pos >> 3)
            .ok_or(Bzip2Error::UnexpectedEnd)?;
        let b = (byte >> (7 - (self.pos & 7))) & 1;
        self.pos += 1;
        Ok(b as u32)
    }

    fn bits(&mut self, n: u32) -> Result<u32, Bzip2Error> {
        let mut v = 0;
        for _ in 0..n {
            v = (v << 1) | self.bit()?;
        }
        Ok(v)
    }

    fn u64_bits(&mut self, n: u32) -> Result<u64, Bzip2Error> {
        let mut v = 0u64;
        for _ in 0..n {
            v = (v << 1) | self.bit()? as u64;
        }
        Ok(v)
    }
}

/// Big-endian (non-reflected) CRC-32, poly 0x04C11DB7 — bzip2's checksum.
fn crc_table() -> [u32; 256] {
    let mut table = [0u32; 256];
    for (i, e) in table.iter_mut().enumerate() {
        let mut c = (i as u32) << 24;
        for _ in 0..8 {
            c = if c & 0x8000_0000 != 0 {
                (c << 1) ^ 0x04C1_1DB7
            } else {
                c << 1
            };
        }
        *e = c;
    }
    table
}

/// Canonical Huffman decoder for one bzip2 table (lengths 1..=20).
struct Huffman {
    first: [u32; 22],
    count: [u32; 22],
    offset: [usize; 22],
    symbols: Vec<u16>,
}

impl Huffman {
    fn new(lengths: &[u8]) -> Result<Self, Bzip2Error> {
        let mut count = [0u32; 22];
        for &l in lengths {
            if !(1..=20).contains(&l) {
                return Err(Bzip2Error::BadHuffmanTable);
            }
            count[l as usize] += 1;
        }
        // Canonical codes: assigned in length order, symbol order within a
        // length (bzip2's `hbAssignCodes`). `first[l]` is the first code of
        // length `l`; `offset[l]` indexes that length's symbols.
        let mut first = [0u32; 22];
        let mut offset = [0usize; 22];
        let mut next = 0u32;
        let mut off = 0usize;
        for l in 1..=20 {
            first[l] = next;
            next = (next + count[l]) << 1;
            offset[l] = off;
            off += count[l] as usize;
        }
        let mut symbols = vec![0u16; lengths.len()];
        let mut fill = offset;
        for (sym, &l) in lengths.iter().enumerate() {
            symbols[fill[l as usize]] = sym as u16;
            fill[l as usize] += 1;
        }
        Ok(Huffman {
            first,
            count,
            offset,
            symbols,
        })
    }

    fn decode(&self, bits: &mut Bits) -> Result<u16, Bzip2Error> {
        let mut code = 0u32;
        for l in 1..=20 {
            code = (code << 1) | bits.bit()?;
            let idx = code.wrapping_sub(self.first[l]);
            if code >= self.first[l] && idx < self.count[l] {
                return Ok(self.symbols[self.offset[l] + idx as usize]);
            }
        }
        Err(Bzip2Error::BadHuffmanTable)
    }
}

/// Decompresses a complete `.bz2` file (one or more concatenated streams).
pub fn decompress(data: &[u8]) -> Result<Vec<u8>, Bzip2Error> {
    if !is_bzip2(data) {
        return Err(Bzip2Error::NotBzip2);
    }
    let table = crc_table();
    let mut out = Vec::new();
    let mut bits = Bits { data, pos: 0 };
    loop {
        // Stream header: "BZh" + level.
        if bits.bits(24)? != 0x42_5A_68 {
            return Err(Bzip2Error::NotBzip2);
        }
        let level = bits.bits(8)?;
        if !(b'1' as u32..=b'9' as u32).contains(&level) {
            return Err(Bzip2Error::NotBzip2);
        }
        let max_block = (level - b'0' as u32) as usize * 100_000;
        let mut combined: u32 = 0;
        loop {
            let magic = bits.u64_bits(48)?;
            if magic == 0x1772_4538_5090 {
                let stream_crc = bits.bits(32)?;
                if stream_crc != combined {
                    return Err(Bzip2Error::StreamCrcMismatch);
                }
                break;
            }
            if magic != 0x3141_5926_5359 {
                return Err(Bzip2Error::BadBlockMagic);
            }
            let block_crc = bits.bits(32)?;
            let start = out.len();
            decode_block(&mut bits, max_block, &mut out)?;
            let mut crc = 0xFFFF_FFFFu32;
            for &b in &out[start..] {
                crc = (crc << 8) ^ table[((crc >> 24) ^ b as u32) as usize];
            }
            if !crc != block_crc {
                return Err(Bzip2Error::BlockCrcMismatch);
            }
            combined = combined.rotate_left(1) ^ block_crc;
        }
        // Streams end on a byte boundary; another may follow.
        let next = bits.pos.div_ceil(8);
        if next >= data.len() || !is_bzip2(&data[next..]) {
            return Ok(out);
        }
        bits.pos = next * 8;
    }
}

fn decode_block(bits: &mut Bits, max_block: usize, out: &mut Vec<u8>) -> Result<(), Bzip2Error> {
    if bits.bit()? == 1 {
        return Err(Bzip2Error::RandomisedBlock);
    }
    let orig_ptr = bits.bits(24)? as usize;

    // Symbol map: 16 ranges × 16 symbols.
    let used_ranges = bits.bits(16)?;
    let mut seq_to_unseq: Vec<u8> = Vec::new();
    for i in 0..16 {
        if used_ranges & (0x8000 >> i) != 0 {
            let used = bits.bits(16)?;
            for j in 0..16 {
                if used & (0x8000 >> j) != 0 {
                    seq_to_unseq.push((i * 16 + j) as u8);
                }
            }
        }
    }
    if seq_to_unseq.is_empty() {
        return Err(Bzip2Error::BadHuffmanTable);
    }
    let alpha_size = seq_to_unseq.len() + 2;

    let n_groups = bits.bits(3)? as usize;
    if !(2..=6).contains(&n_groups) {
        return Err(Bzip2Error::BadHuffmanTable);
    }
    let n_selectors = bits.bits(15)? as usize;
    if n_selectors == 0 {
        return Err(Bzip2Error::BadSelector);
    }
    let mut mtf_groups: Vec<u8> = (0..n_groups as u8).collect();
    let mut selectors = Vec::with_capacity(n_selectors);
    for _ in 0..n_selectors {
        let mut j = 0;
        while bits.bit()? == 1 {
            j += 1;
            if j >= n_groups {
                return Err(Bzip2Error::BadSelector);
            }
        }
        let g = mtf_groups.remove(j);
        mtf_groups.insert(0, g);
        selectors.push(g);
    }

    let mut tables = Vec::with_capacity(n_groups);
    for _ in 0..n_groups {
        let mut lengths = vec![0u8; alpha_size];
        let mut len = bits.bits(5)? as i32;
        for l in lengths.iter_mut() {
            loop {
                if !(1..=20).contains(&len) {
                    return Err(Bzip2Error::BadHuffmanTable);
                }
                if bits.bit()? == 0 {
                    break;
                }
                len += if bits.bit()? == 0 { 1 } else { -1 };
            }
            *l = len as u8;
        }
        tables.push(Huffman::new(&lengths)?);
    }

    // Huffman → MTF/RLE2 symbols → byte stream `tt` of BWT output.
    let eob = (alpha_size - 1) as u16;
    let mut mtf: Vec<u8> = (0..seq_to_unseq.len() as u8).collect();
    let mut counts = [0usize; 256];
    let mut tt: Vec<u8> = Vec::new();
    let mut run: usize = 0;
    let mut run_bit: usize = 1;
    let mut group_pos = 0;
    let mut sel_idx = 0;
    let flush_run = |run: &mut usize,
                     run_bit: &mut usize,
                     tt: &mut Vec<u8>,
                     counts: &mut [usize; 256],
                     mtf: &[u8]|
     -> Result<(), Bzip2Error> {
        if *run > 0 {
            let b = seq_to_unseq[mtf[0] as usize];
            if tt.len() + *run > max_block {
                return Err(Bzip2Error::BlockTooLarge);
            }
            tt.extend(std::iter::repeat(b).take(*run));
            counts[b as usize] += *run;
            *run = 0;
        }
        *run_bit = 1;
        Ok(())
    };
    loop {
        if group_pos == 0 {
            if sel_idx >= selectors.len() {
                return Err(Bzip2Error::BadSelector);
            }
            group_pos = 50;
            sel_idx += 1;
        }
        group_pos -= 1;
        let sym = tables[selectors[sel_idx - 1] as usize].decode(bits)?;
        if sym <= 1 {
            // RUNA (0) / RUNB (1): bijective base-2 zero-run length.
            run += run_bit << sym;
            run_bit <<= 1;
            if run > max_block {
                return Err(Bzip2Error::BlockTooLarge);
            }
            continue;
        }
        flush_run(&mut run, &mut run_bit, &mut tt, &mut counts, &mtf)?;
        if sym == eob {
            break;
        }
        let idx = (sym - 1) as usize;
        if idx >= mtf.len() {
            return Err(Bzip2Error::BadHuffmanTable);
        }
        let v = mtf.remove(idx);
        mtf.insert(0, v);
        let b = seq_to_unseq[v as usize];
        if tt.len() >= max_block {
            return Err(Bzip2Error::BlockTooLarge);
        }
        tt.push(b);
        counts[b as usize] += 1;
    }
    if orig_ptr >= tt.len().max(1) {
        return Err(Bzip2Error::BadOrigPtr);
    }

    // Inverse BWT.
    let mut start = [0usize; 256];
    let mut sum = 0;
    for (s, &c) in start.iter_mut().zip(counts.iter()) {
        *s = sum;
        sum += c;
    }
    let mut next = vec![0u32; tt.len()];
    for (i, &b) in tt.iter().enumerate() {
        next[start[b as usize]] = i as u32;
        start[b as usize] += 1;
    }

    // Walk the BWT and undo the initial run-length pass (4 equal bytes
    // followed by a repeat count).
    let mut pos = next[orig_ptr] as usize;
    let mut last: Option<u8> = None;
    let mut same = 0;
    for _ in 0..tt.len() {
        let b = tt[pos];
        pos = next[pos] as usize;
        if same == 4 {
            let extra = b as usize;
            if out.len() + extra > MAX_OUTPUT_BYTES {
                return Err(Bzip2Error::OutputLimitExceeded);
            }
            let rep = last.expect("a run of 4 has a byte");
            out.extend(std::iter::repeat(rep).take(extra));
            same = 0;
            last = None;
            continue;
        }
        if Some(b) == last {
            same += 1;
        } else {
            last = Some(b);
            same = 1;
        }
        if out.len() >= MAX_OUTPUT_BYTES {
            return Err(Bzip2Error::OutputLimitExceeded);
        }
        out.push(b);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hex(s: &str) -> Vec<u8> {
        (0..s.len())
            .step_by(2)
            .map(|i| u8::from_str_radix(&s[i..i + 2], 16).unwrap())
            .collect()
    }

    #[test]
    fn decodes_a_small_stream_generated_by_python_bz2() {
        // bz2.compress(b'hello hello hello hello world\n' * 3 + b'a' * 39 + b'b', 9)
        let data = hex(
            "425a683931415926535946cf2f5a000013518000104800364490802000310340d01150\
             68c44340c06a29a0744ca16d83c01f36c3f17724538509046cf2f5a0",
        );
        let mut want = b"hello hello hello hello world\n".repeat(3);
        want.extend_from_slice(&[b'a'; 39]);
        want.push(b'b');
        assert_eq!(decompress(&data).unwrap(), want);
    }

    #[test]
    fn decodes_an_empty_stream_and_concatenated_streams() {
        let empty = hex("425a683917724538509000000000");
        assert_eq!(decompress(&empty).unwrap(), b"");
        let one = hex(
            "425a683931415926535946cf2f5a000013518000104800364490802000310340d01150\
             68c44340c06a29a0744ca16d83c01f36c3f17724538509046cf2f5a0",
        );
        let mut two = one.clone();
        two.extend_from_slice(&one);
        let single = decompress(&one).unwrap();
        assert_eq!(decompress(&two).unwrap(), [single.clone(), single].concat());
    }

    #[test]
    fn a_corrupted_payload_is_rejected() {
        let mut data = hex(
            "425a683931415926535946cf2f5a000013518000104800364490802000310340d01150\
             68c44340c06a29a0744ca16d83c01f36c3f17724538509046cf2f5a0",
        );
        data[30] ^= 0x10;
        assert!(decompress(&data).is_err());
    }

    #[test]
    fn corrupted_input_errors_instead_of_panicking() {
        let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/traces");
        let bz = std::fs::read(dir.join("compressed_trace.btf.bz2")).unwrap();
        // Deterministic xorshift so the test is reproducible.
        let mut x: u64 = 0x9E37_79B9_7F4A_7C15;
        for _ in 0..64 {
            let mut data = bz[..bz.len().min(4096)].to_vec();
            for _ in 0..4 {
                x ^= x << 13;
                x ^= x >> 7;
                x ^= x << 17;
                let i = 4 + (x as usize) % (data.len() - 4);
                data[i] ^= (x >> 32) as u8 | 1;
            }
            let _ = decompress(&data); // must not panic
        }
    }

    #[test]
    fn decodes_the_multi_block_fixture_to_the_plain_trace() {
        let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/traces");
        let bz = std::fs::read(dir.join("compressed_trace.btf.bz2")).unwrap();
        let plain = std::fs::read(dir.join("smp_basic.btf")).unwrap();
        assert_eq!(decompress(&bz).unwrap(), plain);
    }
}
