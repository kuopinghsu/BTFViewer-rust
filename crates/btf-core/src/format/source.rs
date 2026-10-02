//! Reading a `.btf` file from disk into text — magic-byte compression
//! sniffing plus lossy UTF-8 decoding, matching `parser.py`'s
//! `_open_btf_text`. Plain, gzip, bzip2, and ZIP (including V1's
//! `archive.zip::member.btf` syntax) and embedded `.btfw` workspaces are
//! implemented.

use std::fmt;
use std::io;
use std::path::Path;

use super::bzip2::{self, Bzip2Error};
use super::gzip::{self, GzipError};
use super::zip::{self, ZipError};
use crate::parser::{parse_lines_cancellable, parse_reader_cancellable, ParsedLines};

#[derive(Debug)]
pub enum LoadSourceError {
    Io(io::Error),
    Gzip(GzipError),
    Zip(ZipError),
    Bzip2(Bzip2Error),
    /// The file is larger than [`MAX_TRACE_FILE_BYTES`].
    TooLarge(u64),
}

/// V1 `_MAX_TRACE_FILE_BYTES`: files above 2 GiB are refused before
/// reading (memory-exhaustion guard).
pub const MAX_TRACE_FILE_BYTES: u64 = 2 * 1024 * 1024 * 1024;

impl fmt::Display for LoadSourceError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            LoadSourceError::Io(e) => write!(f, "{e}"),
            LoadSourceError::Gzip(e) => write!(f, "{e}"),
            LoadSourceError::Zip(e) => write!(f, "{e}"),
            LoadSourceError::Bzip2(e) => write!(f, "{e}"),
            LoadSourceError::TooLarge(n) => write!(
                f,
                "Trace file is too large ({:.0} MB, max {} MB)",
                *n as f64 / (1024.0 * 1024.0),
                MAX_TRACE_FILE_BYTES / (1024 * 1024)
            ),
        }
    }
}

impl std::error::Error for LoadSourceError {}

impl From<io::Error> for LoadSourceError {
    fn from(e: io::Error) -> Self {
        LoadSourceError::Io(e)
    }
}

impl From<Bzip2Error> for LoadSourceError {
    fn from(e: Bzip2Error) -> Self {
        LoadSourceError::Bzip2(e)
    }
}

impl From<ZipError> for LoadSourceError {
    fn from(e: ZipError) -> Self {
        LoadSourceError::Zip(e)
    }
}

impl From<GzipError> for LoadSourceError {
    fn from(e: GzipError) -> Self {
        LoadSourceError::Gzip(e)
    }
}

/// Reads `path`, transparently gzip-decompressing it when its first bytes
/// are the gzip magic (the same magic-byte sniff `_sniff_compression`
/// does, checked before falling back to the file extension — which this
/// function doesn't need to fall back to, since it only distinguishes
/// "gzip" from "not gzip," not gzip/bz2/zip/plain), then lossily decodes
/// the result as UTF-8 (invalid sequences become U+FFFD). Matches V1's
/// own `errors="replace"`, applied on every one of `_open_btf_text`'s
/// branches — compressed and plain alike.
///
/// A ZIP archive yields the member V1's `_pick_zip_btf_member` picks, or
/// the one named with V1's `archive.zip::member.btf` syntax.
pub fn load_source(path: &Path) -> Result<String, LoadSourceError> {
    let text = path.to_string_lossy();
    let (archive, member) = zip::split_member_path(&text);
    check_size(std::fs::metadata(archive)?.len())?;
    load_bytes(std::fs::read(archive)?, member)
}

/// Reads and tokenizes `path` in one pass ([`load_source`] followed by
/// [`parse_lines_cancellable`]). A plain-text trace is streamed line by
/// line, so its text is never held whole; a compressed or archived trace
/// is decoded into memory first. `Ok(None)` when `progress` cancels.
pub fn parse_source_cancellable(
    path: &Path,
    mut progress: impl FnMut(f64) -> bool,
) -> Result<Option<ParsedLines>, LoadSourceError> {
    let text = path.to_string_lossy();
    let (archive, member) = zip::split_member_path(&text);
    let len = std::fs::metadata(archive)?.len();
    check_size(len)?;
    let mut reader = io::BufReader::with_capacity(1 << 20, std::fs::File::open(archive)?);
    let head = io::BufRead::fill_buf(&mut reader)?;
    let packed =
        member.is_some() || gzip::is_gzip(head) || head.starts_with(b"BZh") || zip::is_zip(head);
    if !packed {
        return Ok(parse_reader_cancellable(reader, len, progress)?);
    }
    let mut bytes = Vec::with_capacity(len as usize);
    io::Read::read_to_end(&mut reader, &mut bytes)?;
    let text = load_bytes(bytes, member)?;
    if !progress(0.0) {
        return Ok(None);
    }
    Ok(parse_lines_cancellable(&text, progress))
}

fn check_size(len: u64) -> Result<(), LoadSourceError> {
    if len > MAX_TRACE_FILE_BYTES {
        return Err(LoadSourceError::TooLarge(len));
    }
    Ok(())
}

/// [`load_source`] over bytes already in memory (a workspace member,
/// a downloaded file): same magic-byte sniffing and lossy UTF-8 decoding.
/// `member` names a ZIP entry (V1's `archive.zip::member` suffix).
pub fn load_bytes(bytes: Vec<u8>, member: Option<&str>) -> Result<String, LoadSourceError> {
    let raw = if let Some(member) = member {
        let entries = zip::list_entries(&bytes)?;
        zip::read_member(&bytes, &entries, member)?
    } else if gzip::is_gzip(&bytes) {
        gzip::decompress(&bytes)?
    } else if bytes.starts_with(b"BZh") {
        bzip2::decompress(&bytes)?
    } else if zip::is_zip(&bytes) {
        let entries = zip::list_entries(&bytes)?;
        let workspace = entries.iter().any(|entry| entry.name == "manifest.json");
        let picked = if workspace {
            pick_workspace_trace(&entries)?
        } else {
            zip::pick_btf_member(&entries)?
        };
        let member = zip::read_member(&bytes, &entries, &picked)?;
        if workspace && (gzip::is_gzip(&member) || member.starts_with(b"BZh")) {
            return load_bytes(member, None);
        }
        member
    } else {
        bytes
    };
    // Valid UTF-8 (the usual case) keeps its buffer instead of copying it.
    Ok(String::from_utf8(raw)
        .unwrap_or_else(|e| String::from_utf8_lossy(e.as_bytes()).into_owned()))
}

fn pick_workspace_trace(entries: &[zip::ZipEntry]) -> Result<String, ZipError> {
    if entries.iter().any(|entry| entry.name == "trace/source.btf") {
        return Ok("trace/source.btf".to_owned());
    }
    let mut traces = entries
        .iter()
        .filter(|entry| {
            entry.name.starts_with("trace/")
                && !entry.is_dir()
                && !zip::is_unsafe_member_name(&entry.name)
        })
        .map(|entry| entry.name.clone())
        .collect::<Vec<_>>();
    traces.sort();
    traces.into_iter().next().ok_or_else(|| {
        ZipError::NoBtfMember(
            "workspace contains no embedded trace (it may reference an external file)".to_owned(),
        )
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn traces() -> std::path::PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/traces")
    }

    #[test]
    fn loads_bzip2_and_zip_fixtures_like_the_plain_files() {
        let plain = load_source(&traces().join("smp_basic.btf")).unwrap();
        let single = load_source(&traces().join("basic_single_core.btf")).unwrap();
        assert_eq!(
            load_source(&traces().join("compressed_trace.btf.bz2")).unwrap(),
            plain
        );
        // Default pick: the top-level member (V1's `_pick_zip_btf_member`).
        let zip = traces().join("archive_trace.btf.zip");
        assert_eq!(load_source(&zip).unwrap(), plain);
        let member = format!("{}::nested/basic_single_core.btf", zip.display());
        assert_eq!(load_source(Path::new(&member)).unwrap(), single);
        let missing = format!("{}::nope.btf", zip.display());
        assert!(load_source(Path::new(&missing)).is_err());
    }

    #[test]
    fn loads_a_real_gzip_fixture_transparently() {
        let path = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../tests/traces/compressed_trace.btf.gz");
        let gz_text = load_source(&path).expect("decompress compressed_trace.btf.gz");

        let plain_path =
            Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/traces/smp_basic.btf");
        let plain_text = load_source(&plain_path).expect("read smp_basic.btf");

        assert_eq!(gz_text, plain_text);
    }

    #[test]
    fn bytes_load_exactly_like_files() {
        let dir = traces();
        for name in [
            "smp_basic.btf",
            "compressed_trace.btf.gz",
            "compressed_trace.btf.bz2",
        ] {
            let bytes = std::fs::read(dir.join(name)).unwrap();
            assert_eq!(
                load_bytes(bytes, None).unwrap(),
                load_source(&dir.join(name)).unwrap(),
                "{name}"
            );
        }
    }

    #[test]
    fn loads_the_embedded_trace_from_a_v1_workspace() {
        let workspace =
            Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/workspaces/v1_embed.btfw");
        let plain = load_source(&traces().join("smp_basic.btf")).unwrap();
        assert_eq!(load_source(&workspace).unwrap(), plain);

        let referenced =
            Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/workspaces/v1_ref.btfw");
        assert!(load_source(&referenced)
            .unwrap_err()
            .to_string()
            .contains("no embedded trace"));
    }

    #[test]
    fn workspace_embedded_compressed_trace_is_decoded() {
        let trace = b"#timeScale us\n1,Core_0,0,T,A,0,resume,\n";
        let compressed = gzip::compress_stored(trace);
        let workspace = zip::write_stored_archive(&[
            (
                "manifest.json".to_owned(),
                br#"{"schema":"btf-viewer-workspace/1"}"#.to_vec(),
            ),
            ("trace/source.btf.gz".to_owned(), compressed),
        ])
        .unwrap();
        assert_eq!(load_bytes(workspace, None).unwrap().as_bytes(), trace);
    }

    #[test]
    fn files_over_the_v1_size_limit_are_refused() {
        assert!(check_size(MAX_TRACE_FILE_BYTES).is_ok());
        let err = check_size(MAX_TRACE_FILE_BYTES + 1).unwrap_err();
        assert!(err
            .to_string()
            .starts_with("Trace file is too large (2048 MB, max 2048 MB)"));
    }

    #[test]
    fn a_missing_file_is_an_io_error() {
        let path = Path::new("/nonexistent/definitely/not/a/real/path.btf");
        assert!(matches!(load_source(path), Err(LoadSourceError::Io(_))));
        assert!(matches!(
            parse_source_cancellable(path, |_| true),
            Err(LoadSourceError::Io(_))
        ));
    }

    fn parse_whole(path: &Path) -> ParsedLines {
        crate::parser::parse_lines(&load_source(path).unwrap())
    }

    #[test]
    fn streaming_a_trace_parses_it_exactly_like_reading_it_whole() {
        let mut names: Vec<_> = std::fs::read_dir(traces())
            .unwrap()
            .map(|e| e.unwrap().file_name().into_string().unwrap())
            .filter(|n| n.contains(".btf"))
            .collect();
        names.sort();
        assert!(names.len() >= 17, "{names:?}");
        for name in names {
            let path = traces().join(&name);
            let streamed = parse_source_cancellable(&path, |_| true).unwrap().unwrap();
            assert_eq!(streamed, parse_whole(&path), "{name}");
        }
        let member = format!(
            "{}::nested/basic_single_core.btf",
            traces().join("archive_trace.btf.zip").display()
        );
        let streamed = parse_source_cancellable(Path::new(&member), |_| true)
            .unwrap()
            .unwrap();
        assert_eq!(streamed, parse_whole(Path::new(&member)));
    }

    #[test]
    fn streaming_keeps_line_numbers_and_replacement_characters() {
        let dir = std::env::temp_dir().join(format!("btf-stream-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("odd.btf");
        let mut bytes = b"#timeScale ns\r\n\r\n10,Core_0,0,T,T\xffA,0,resume,\r\n".to_vec();
        bytes.extend_from_slice(b"oops,Core_0,0,T,A,0,preempt,\nshort,row\n");
        bytes.extend_from_slice(b"20,Core_0,0,T,T\xc3\xa9A,0,preempt,caf\xc3");
        std::fs::write(&path, &bytes).unwrap();
        let streamed = parse_source_cancellable(&path, |_| true).unwrap().unwrap();
        assert_eq!(streamed, parse_whole(&path));
        assert_eq!(&**streamed.events.get(0).target, "T\u{fffd}A");
        assert_eq!(&**streamed.events.get(1).note, "caf\u{fffd}");
        let lines: Vec<_> = streamed.diagnostics.iter().map(|d| d.line_number).collect();
        assert_eq!(lines, [4, 5]);
        assert!(parse_source_cancellable(&path, |_| false)
            .unwrap()
            .is_none());
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
