//! Export a timestamp-range slice of BTF text. Port of V1's
//! `btf_slice.filter_btf_text_to_range` / `_filter_btf_lines` (the path the
//! `slice` CLI actually takes — its `reconstruct_btf_slice` fallback only
//! runs when the filtered text is empty, which cannot happen because the
//! output always starts with a `#sliced` line).

use super::try_parse_btf_int;

/// Keep `#` meta lines, `C` (set_frequency) lines, and every event whose
/// timestamp is in `[lo, hi]` (swapped if reversed), prefixed by a
/// `#sliced lo-hi` marker. Lines are split with Python's universal
/// newlines (`\n`, `\r\n`, lone `\r`) and stripped. Returns the text
/// (newline-terminated) and the number of kept events.
pub fn filter_btf_text_to_range(text: &str, lo: i64, hi: i64) -> (String, usize) {
    let (lo, hi) = if hi < lo { (hi, lo) } else { (lo, hi) };
    let mut out = vec![format!("#sliced {lo}-{hi}")];
    let mut kept = 0;
    let normalized = text.replace("\r\n", "\n").replace('\r', "\n");
    for line in normalized.split('\n') {
        let stripped = line.trim();
        if stripped.is_empty() {
            continue;
        }
        if stripped.starts_with('#') {
            out.push(stripped.to_string());
            continue;
        }
        let parts: Vec<&str> = stripped.splitn(9, ',').collect();
        if parts.len() < 4 {
            continue;
        }
        if parts[3].trim() == "C" {
            out.push(stripped.to_string());
            continue;
        }
        let Some(t) = try_parse_btf_int(parts[0].trim()) else {
            continue;
        };
        if lo <= t && t <= hi {
            out.push(stripped.to_string());
            kept += 1;
        }
    }
    let mut text = out.join("\n");
    text.push('\n');
    (text, kept)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keeps_meta_frequency_lines_and_in_range_events_only() {
        let text =
            "#timeScale us\r\n10,Core_0,0,T,A,0,resume,\r20,Core_0,0,C,f,0,set_frequency,1\n\
                    30,Core_0,0,T,A,0,preempt,\n  \nbad\n0x28,Core_0,0,T,B,0,resume,\n";
        let (out, kept) = filter_btf_text_to_range(text, 40, 25);
        assert_eq!(
            out,
            "#sliced 25-40\n#timeScale us\n20,Core_0,0,C,f,0,set_frequency,1\n\
             30,Core_0,0,T,A,0,preempt,\n0x28,Core_0,0,T,B,0,resume,\n"
        );
        assert_eq!(kept, 2);
    }
}
