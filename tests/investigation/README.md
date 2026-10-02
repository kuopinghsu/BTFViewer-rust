# Investigation goldens (V1 parity)

`inputs/*.json` are investigation files — some built through V1's own API
(`api.json`, `scaffold.json`, `blank.json`), some deliberately messy or legacy
(`raw_*.json`). `expected/*.json` is what **live V1**'s
`dump_investigation(load_investigation(text))` writes for each (no trailing
newline). `crates/btf-report/src/investigation.rs` reads every input and
requires byte-identical output.

`raw_messy2.json` (`"bookmarks": 7`) is omitted: V1 itself raises
`TypeError` on it, while V2 treats it as an empty list.

Regenerate from `BTFViewer/` (needs Python 3.13):

    python3.13 rust/tests/investigation/gen_corpus.py <dir>     # writes inputs
    python3.13 rust/tests/investigation/v1_dump.py <input.json> # V1's output
