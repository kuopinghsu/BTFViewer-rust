//! Minimal ZIP reader for `.btf.zip` traces — enough to list members and
//! extract one stored or deflated `.btf` member, matching what V1 does with
//! `zipfile` in `_open_btf_text` / `_pick_zip_btf_member` /
//! `_list_zip_btf_members`. Dependency-free, like [`super::gzip`].
//!
//! Hardening V1 does not have (TODO §6/§26 asks for it as a new
//! requirement): an entry-count cap, a per-member decompressed-size cap
//! enforced *while* inflating (bomb protection), CRC and size checks, and
//! member names that are absolute or contain `..` are never selected. ZIP64
//! archives are rejected with a clear error rather than misread.

use std::fmt;

use super::inflate::{inflate_limited, InflateError};

/// V1's `archive.zip::member.btf` path syntax (`_ZIP_MEMBER_SEP`).
pub const ZIP_MEMBER_SEP: &str = "::";

/// Refuse archives listing more entries than this.
pub const MAX_ZIP_ENTRIES: usize = 10_000;

/// Refuse to inflate a member past this many bytes (4 GiB).
pub const MAX_MEMBER_BYTES: u64 = 4 * 1024 * 1024 * 1024;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ZipError {
    NotAZip,
    Truncated,
    Zip64Unsupported,
    TooManyEntries(usize),
    UnsupportedMethod(u16),
    Encrypted,
    MemberTooLarge(u64),
    NoBtfMember(String),
    MemberNotFound(String),
    UnsafeMemberName(String),
    SizeMismatch,
    CrcMismatch,
    Inflate(InflateError),
}

impl fmt::Display for ZipError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ZipError::NotAZip => write!(f, "not a ZIP archive"),
            ZipError::Truncated => write!(f, "truncated or corrupt ZIP archive"),
            ZipError::Zip64Unsupported => write!(f, "ZIP64 archives are not supported"),
            ZipError::TooManyEntries(n) => {
                write!(f, "ZIP archive lists {n} entries (limit {MAX_ZIP_ENTRIES})")
            }
            ZipError::UnsupportedMethod(m) => {
                write!(f, "unsupported ZIP compression method {m}")
            }
            ZipError::Encrypted => write!(f, "encrypted ZIP members are not supported"),
            ZipError::MemberTooLarge(n) => {
                write!(
                    f,
                    "ZIP member expands to {n} bytes (limit {MAX_MEMBER_BYTES})"
                )
            }
            ZipError::NoBtfMember(msg) => f.write_str(msg),
            ZipError::MemberNotFound(name) => write!(f, "ZIP member not found: {name}"),
            ZipError::UnsafeMemberName(name) => write!(f, "unsafe ZIP member name: {name}"),
            ZipError::SizeMismatch => write!(f, "ZIP member size does not match its header"),
            ZipError::CrcMismatch => write!(f, "ZIP member CRC-32 mismatch"),
            ZipError::Inflate(InflateError::OutputLimitExceeded) => {
                write!(f, "ZIP member expands past {MAX_MEMBER_BYTES} bytes")
            }
            ZipError::Inflate(e) => write!(f, "ZIP member: {e}"),
        }
    }
}

impl std::error::Error for ZipError {}

/// One central-directory entry.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ZipEntry {
    pub name: String,
    method: u16,
    flags: u16,
    crc32: u32,
    compressed_size: u64,
    uncompressed_size: u64,
    local_header_offset: u64,
}

impl ZipEntry {
    pub fn uncompressed_size(&self) -> u64 {
        self.uncompressed_size
    }

    pub fn compressed_size(&self) -> u64 {
        self.compressed_size
    }

    /// A directory entry (name ends with `/`).
    pub fn is_dir(&self) -> bool {
        self.name.ends_with('/')
    }
}

/// `PK` — the magic `_sniff_compression` checks.
pub fn is_zip(bytes: &[u8]) -> bool {
    bytes.starts_with(b"PK")
}

fn u16_at(b: &[u8], i: usize) -> Result<u16, ZipError> {
    b.get(i..i + 2)
        .map(|s| u16::from_le_bytes([s[0], s[1]]))
        .ok_or(ZipError::Truncated)
}

fn u32_at(b: &[u8], i: usize) -> Result<u32, ZipError> {
    b.get(i..i + 4)
        .map(|s| u32::from_le_bytes([s[0], s[1], s[2], s[3]]))
        .ok_or(ZipError::Truncated)
}

/// Every entry in the central directory, in archive order.
pub fn list_entries(bytes: &[u8]) -> Result<Vec<ZipEntry>, ZipError> {
    if !is_zip(bytes) {
        return Err(ZipError::NotAZip);
    }
    // End-of-central-directory record: last occurrence of PK\x05\x06 within
    // the final 22 + 65535 (max comment) bytes.
    let floor = bytes.len().saturating_sub(22 + 0xFFFF);
    let eocd = (floor..bytes.len().saturating_sub(21))
        .rev()
        .find(|&i| bytes[i..i + 4] == [0x50, 0x4b, 0x05, 0x06])
        .ok_or(ZipError::Truncated)?;
    let count = u16_at(bytes, eocd + 10)?;
    let cd_offset = u32_at(bytes, eocd + 16)?;
    if count == 0xFFFF || cd_offset == 0xFFFF_FFFF {
        return Err(ZipError::Zip64Unsupported);
    }
    let count = count as usize;
    if count > MAX_ZIP_ENTRIES {
        return Err(ZipError::TooManyEntries(count));
    }
    let mut entries = Vec::with_capacity(count);
    let mut p = cd_offset as usize;
    for _ in 0..count {
        if u32_at(bytes, p)? != 0x0201_4b50 {
            return Err(ZipError::Truncated);
        }
        let flags = u16_at(bytes, p + 8)?;
        let method = u16_at(bytes, p + 10)?;
        let crc32 = u32_at(bytes, p + 16)?;
        let compressed_size = u32_at(bytes, p + 20)?;
        let uncompressed_size = u32_at(bytes, p + 24)?;
        let name_len = u16_at(bytes, p + 28)? as usize;
        let extra_len = u16_at(bytes, p + 30)? as usize;
        let comment_len = u16_at(bytes, p + 32)? as usize;
        let local_header_offset = u32_at(bytes, p + 42)?;
        if compressed_size == 0xFFFF_FFFF
            || uncompressed_size == 0xFFFF_FFFF
            || local_header_offset == 0xFFFF_FFFF
        {
            return Err(ZipError::Zip64Unsupported);
        }
        let raw_name = bytes
            .get(p + 46..p + 46 + name_len)
            .ok_or(ZipError::Truncated)?;
        // Bit 11: UTF-8 names; otherwise CP437, which is ASCII for the
        // characters real trace names use — decoded lossily either way.
        let name = String::from_utf8_lossy(raw_name).into_owned();
        entries.push(ZipEntry {
            name,
            method,
            flags,
            crc32,
            compressed_size: compressed_size as u64,
            uncompressed_size: uncompressed_size as u64,
            local_header_offset: local_header_offset as u64,
        });
        p += 46 + name_len + extra_len + comment_len;
    }
    Ok(entries)
}

/// A member name that is absolute or climbs out with `..` — never a
/// legitimate trace inside an archive.
pub fn is_unsafe_member_name(name: &str) -> bool {
    let n = name.replace('\\', "/");
    n.starts_with('/')
        || n.as_bytes().get(1) == Some(&b':')
        || n.split('/').any(|part| part == "..")
}

/// Port of `_list_zip_btf_members`: plain `.btf` file members (not
/// `.btf.gz`/`.btf.bz2`, not directories), top-level first, then by
/// lowercase name. Unsafe names are dropped.
pub fn list_btf_members(entries: &[ZipEntry]) -> Vec<String> {
    let mut members: Vec<String> = entries
        .iter()
        .map(|e| e.name.clone())
        .filter(|n| !n.is_empty() && !n.ends_with('/') && !n.ends_with('\\'))
        .filter(|n| {
            let l = n.to_lowercase();
            l.ends_with(".btf") && !l.ends_with(".btf.gz") && !l.ends_with(".btf.bz2")
        })
        .filter(|n| !is_unsafe_member_name(n))
        .collect();
    members.sort_by_key(|n| (n.matches(['/', '\\']).count(), n.to_lowercase()));
    members
}

/// Port of `_zip_no_btf_message`.
fn no_btf_message(entries: &[ZipEntry]) -> String {
    let mut files: Vec<&str> = entries
        .iter()
        .map(|e| e.name.as_str())
        .filter(|n| !n.is_empty() && !n.ends_with('/') && !n.ends_with('\\'))
        .collect();
    if files.is_empty() {
        return "ZIP archive contains no files".to_string();
    }
    files.sort_unstable();
    let more = if files.len() > 8 { "…" } else { "" };
    format!(
        "ZIP archive has no .btf member (found: {}{more})",
        files[..files.len().min(8)].join(", ")
    )
}

/// Port of `_pick_zip_btf_member`: the only `.btf` member, or — when there
/// are several — the alphabetically first top-level one (else first
/// overall).
pub fn pick_btf_member(entries: &[ZipEntry]) -> Result<String, ZipError> {
    let members = list_btf_members(entries);
    match members.len() {
        0 => Err(ZipError::NoBtfMember(no_btf_message(entries))),
        1 => Ok(members[0].clone()),
        _ => {
            let mut top: Vec<&String> = members
                .iter()
                .filter(|n| !n.contains('/') && !n.contains('\\'))
                .collect();
            if top.is_empty() {
                top = members.iter().collect();
            }
            top.sort();
            Ok(top[0].clone())
        }
    }
}

/// Decompresses member `name` (stored or deflated), verifying size and
/// CRC-32 and capping output at [`MAX_MEMBER_BYTES`].
pub fn read_member(bytes: &[u8], entries: &[ZipEntry], name: &str) -> Result<Vec<u8>, ZipError> {
    if is_unsafe_member_name(name) {
        return Err(ZipError::UnsafeMemberName(name.to_string()));
    }
    let entry = entries
        .iter()
        .find(|e| e.name == name)
        .ok_or_else(|| ZipError::MemberNotFound(name.to_string()))?;
    if entry.flags & 1 != 0 {
        return Err(ZipError::Encrypted);
    }
    if entry.uncompressed_size > MAX_MEMBER_BYTES {
        return Err(ZipError::MemberTooLarge(entry.uncompressed_size));
    }
    let lh = entry.local_header_offset as usize;
    if u32_at(bytes, lh)? != 0x0403_4b50 {
        return Err(ZipError::Truncated);
    }
    let name_len = u16_at(bytes, lh + 26)? as usize;
    let extra_len = u16_at(bytes, lh + 28)? as usize;
    let start = lh + 30 + name_len + extra_len;
    let data = bytes
        .get(start..start + entry.compressed_size as usize)
        .ok_or(ZipError::Truncated)?;
    let out = match entry.method {
        0 => data.to_vec(),
        8 => inflate_limited(data, entry.uncompressed_size as usize).map_err(ZipError::Inflate)?,
        m => return Err(ZipError::UnsupportedMethod(m)),
    };
    if out.len() as u64 != entry.uncompressed_size {
        return Err(ZipError::SizeMismatch);
    }
    if super::gzip::crc32(&out) != entry.crc32 {
        return Err(ZipError::CrcMismatch);
    }
    Ok(out)
}

/// Writes a ZIP archive holding `members` (name, bytes) as **stored**
/// (uncompressed) entries. There is no compressor in this workspace, but
/// stored entries are ordinary ZIP: Python's `zipfile`, `unzip` and every
/// archiver read them. Every entry carries the fixed 1980-01-01 timestamp and
/// mode `0644` (as V1's workspace writer does), so saving the same content
/// twice gives identical bytes.
///
/// Fails for a member or archive that would need ZIP64 (≥ 4 GiB or ≥ 65535
/// entries), which the reader does not support either.
pub fn write_stored_archive(members: &[(String, Vec<u8>)]) -> Result<Vec<u8>, ZipError> {
    if members.len() >= 0xFFFF {
        return Err(ZipError::TooManyEntries(members.len()));
    }
    // MS-DOS date: (year-1980) << 9 | month << 5 | day → 1980-01-01.
    const DOS_DATE_1980_01_01: u16 = (1 << 5) | 1;
    // Version needed 2.0; made by Unix (3) so the external attributes hold a mode.
    let (version_needed, made_by): (u16, u16) = (20, (3 << 8) | 20);
    let external_attr: u32 = 0o100644 << 16;
    let mut out: Vec<u8> = Vec::new();
    let mut central: Vec<u8> = Vec::new();
    for (name, data) in members {
        if data.len() as u64 >= 0xFFFF_FFFF
            || out.len() as u64 >= 0xFFFF_FFFF
            || name.len() > 0xFFFF
        {
            return Err(ZipError::Zip64Unsupported);
        }
        let crc = super::gzip::crc32(data);
        let offset = out.len() as u32;
        // Local file header.
        out.extend_from_slice(&0x0403_4b50u32.to_le_bytes());
        out.extend_from_slice(&version_needed.to_le_bytes());
        out.extend_from_slice(&0x0800u16.to_le_bytes()); // flags: UTF-8 names
        out.extend_from_slice(&0u16.to_le_bytes()); // method: stored
        out.extend_from_slice(&0u16.to_le_bytes()); // time 00:00:00
        out.extend_from_slice(&DOS_DATE_1980_01_01.to_le_bytes());
        out.extend_from_slice(&crc.to_le_bytes());
        out.extend_from_slice(&(data.len() as u32).to_le_bytes());
        out.extend_from_slice(&(data.len() as u32).to_le_bytes());
        out.extend_from_slice(&(name.len() as u16).to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes()); // extra length
        out.extend_from_slice(name.as_bytes());
        out.extend_from_slice(data);
        // Central directory entry.
        central.extend_from_slice(&0x0201_4b50u32.to_le_bytes());
        central.extend_from_slice(&made_by.to_le_bytes());
        central.extend_from_slice(&version_needed.to_le_bytes());
        central.extend_from_slice(&0x0800u16.to_le_bytes());
        central.extend_from_slice(&0u16.to_le_bytes());
        central.extend_from_slice(&0u16.to_le_bytes());
        central.extend_from_slice(&DOS_DATE_1980_01_01.to_le_bytes());
        central.extend_from_slice(&crc.to_le_bytes());
        central.extend_from_slice(&(data.len() as u32).to_le_bytes());
        central.extend_from_slice(&(data.len() as u32).to_le_bytes());
        central.extend_from_slice(&(name.len() as u16).to_le_bytes());
        central.extend_from_slice(&0u16.to_le_bytes()); // extra
        central.extend_from_slice(&0u16.to_le_bytes()); // comment
        central.extend_from_slice(&0u16.to_le_bytes()); // disk
        central.extend_from_slice(&0u16.to_le_bytes()); // internal attrs
        central.extend_from_slice(&external_attr.to_le_bytes());
        central.extend_from_slice(&offset.to_le_bytes());
        central.extend_from_slice(name.as_bytes());
    }
    let cd_offset = out.len();
    if (cd_offset + central.len()) as u64 >= 0xFFFF_FFFF {
        return Err(ZipError::Zip64Unsupported);
    }
    out.extend_from_slice(&central);
    // End of central directory.
    out.extend_from_slice(&0x0605_4b50u32.to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes());
    out.extend_from_slice(&(members.len() as u16).to_le_bytes());
    out.extend_from_slice(&(members.len() as u16).to_le_bytes());
    out.extend_from_slice(&(central.len() as u32).to_le_bytes());
    out.extend_from_slice(&(cd_offset as u32).to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes());
    Ok(out)
}

/// Split V1's `archive.zip::member.btf` syntax (`_split_zip_member_path`):
/// `(archive, Some(member))`, or `(path, None)` when there is no `::` past
/// position 0.
pub fn split_member_path(path: &str) -> (&str, Option<&str>) {
    match path.find(ZIP_MEMBER_SEP) {
        Some(i) if i > 0 => (&path[..i], Some(&path[i + ZIP_MEMBER_SEP.len()..])),
        _ => (path, None),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Builds a ZIP with stored members (method 0) — enough to exercise
    /// the directory walk, member picking, and CRC checks.
    fn stored_zip(members: &[(&str, &[u8])]) -> Vec<u8> {
        let mut out = Vec::new();
        let mut central = Vec::new();
        for (name, data) in members {
            let offset = out.len() as u32;
            let crc = super::super::gzip::crc32(data);
            let mut local = vec![0x50, 0x4b, 0x03, 0x04, 20, 0, 0, 0, 0, 0, 0, 0, 0, 0];
            local.extend_from_slice(&crc.to_le_bytes());
            local.extend_from_slice(&(data.len() as u32).to_le_bytes());
            local.extend_from_slice(&(data.len() as u32).to_le_bytes());
            local.extend_from_slice(&(name.len() as u16).to_le_bytes());
            local.extend_from_slice(&0u16.to_le_bytes());
            local.extend_from_slice(name.as_bytes());
            local.extend_from_slice(data);
            out.extend_from_slice(&local);
            let mut cd = vec![0x50, 0x4b, 0x01, 0x02, 20, 0, 20, 0, 0, 0, 0, 0, 0, 0, 0, 0];
            cd.extend_from_slice(&crc.to_le_bytes());
            cd.extend_from_slice(&(data.len() as u32).to_le_bytes());
            cd.extend_from_slice(&(data.len() as u32).to_le_bytes());
            cd.extend_from_slice(&(name.len() as u16).to_le_bytes());
            cd.extend_from_slice(&[0; 12]);
            cd.extend_from_slice(&offset.to_le_bytes());
            cd.extend_from_slice(name.as_bytes());
            central.extend_from_slice(&cd);
        }
        let cd_offset = out.len() as u32;
        out.extend_from_slice(&central);
        out.extend_from_slice(&[0x50, 0x4b, 0x05, 0x06, 0, 0, 0, 0]);
        out.extend_from_slice(&(members.len() as u16).to_le_bytes());
        out.extend_from_slice(&(members.len() as u16).to_le_bytes());
        out.extend_from_slice(&(central.len() as u32).to_le_bytes());
        out.extend_from_slice(&cd_offset.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out
    }

    #[test]
    fn picks_the_top_level_btf_member_and_reads_it() {
        let zip = stored_zip(&[
            ("notes.txt", b"x"),
            ("sub/b.btf", b"nested"),
            ("B.btf", b"upper"),
            ("a.btf", b"lower"),
            ("c.btf.gz", b"skip"),
            ("../evil.btf", b"no"),
        ]);
        let entries = list_entries(&zip).unwrap();
        assert_eq!(list_btf_members(&entries), ["a.btf", "B.btf", "sub/b.btf"]);
        // `sorted(top)` is case-sensitive: "B.btf" < "a.btf".
        assert_eq!(pick_btf_member(&entries).unwrap(), "B.btf");
        assert_eq!(read_member(&zip, &entries, "sub/b.btf").unwrap(), b"nested");
        assert!(matches!(
            read_member(&zip, &entries, "../evil.btf"),
            Err(ZipError::UnsafeMemberName(_))
        ));
    }

    #[test]
    fn reports_v1s_message_when_no_btf_member_exists() {
        let zip = stored_zip(&[("readme.md", b"x")]);
        let entries = list_entries(&zip).unwrap();
        assert_eq!(
            pick_btf_member(&entries).unwrap_err().to_string(),
            "ZIP archive has no .btf member (found: readme.md)"
        );
    }

    #[test]
    fn a_corrupted_member_fails_its_crc_check() {
        let mut zip = stored_zip(&[("t.btf", b"hello")]);
        let pos = zip.windows(5).position(|w| w == b"hello").unwrap();
        zip[pos] = b'j';
        let entries = list_entries(&zip).unwrap();
        assert_eq!(
            read_member(&zip, &entries, "t.btf"),
            Err(ZipError::CrcMismatch)
        );
    }

    #[test]
    fn splits_v1s_member_path_syntax() {
        assert_eq!(
            split_member_path("a.zip::x/y.btf"),
            ("a.zip", Some("x/y.btf"))
        );
        assert_eq!(split_member_path("plain.btf"), ("plain.btf", None));
        assert_eq!(split_member_path("::odd"), ("::odd", None));
    }

    #[test]
    fn the_writer_output_reads_back_and_is_reproducible() {
        let members: Vec<(String, Vec<u8>)> = vec![
            ("manifest.json".into(), b"{}\n".to_vec()),
            ("trace/source.btf".into(), b"1,2,3\n".repeat(1000)),
            ("empty".into(), Vec::new()),
            (
                "attachments/\u{e9}.txt".into(),
                "non-ascii name".as_bytes().to_vec(),
            ),
        ];
        let a = write_stored_archive(&members).unwrap();
        assert_eq!(
            a,
            write_stored_archive(&members).unwrap(),
            "same input, same bytes"
        );
        let entries = list_entries(&a).unwrap();
        assert_eq!(entries.len(), 4);
        for (name, data) in &members {
            assert_eq!(&read_member(&a, &entries, name).unwrap(), data, "{name}");
        }
        assert_eq!(entries[1].uncompressed_size(), 6000);
        assert_eq!(entries[1].compressed_size(), 6000, "stored");
        assert!(!entries[0].is_dir());
        // It is a well-formed empty archive too.
        assert!(list_entries(&write_stored_archive(&[]).unwrap())
            .unwrap()
            .is_empty());
    }
}
