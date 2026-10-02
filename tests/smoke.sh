#!/usr/bin/env bash
# Headless smoke test of a built btfviewer executable (TODO §31 smoke
# tests, headless CLI, Unicode and long paths). Run from BTFViewer/rust:
#
#   tests/smoke.sh target/release/btfviewer
#
# Needs no display and no GPU: every command here is headless, and
# `snapshot` renders with the software renderer.
set -euo pipefail

BIN=${1:?usage: tests/smoke.sh path/to/btfviewer}
TRACES=tests/traces
OUT=$(mktemp -d)
trap 'rm -rf "$OUT"' EXIT

step() { printf '== %s\n' "$*"; }

step version
"$BIN" version | grep '^btfviewer ' > /dev/null

step "info on plain, gzip, bzip2 and zip-member traces"
"$BIN" info "$TRACES/smp_basic.btf" | grep '^Migrations: ' > /dev/null
"$BIN" info "$TRACES/compressed_trace.btf.gz" --json | grep '"segments"' > /dev/null
"$BIN" info "$TRACES/compressed_trace.btf.bz2" --json | grep '"segments"' > /dev/null
"$BIN" info "$TRACES/archive_trace.btf.zip" --json | grep '"segments"' > /dev/null

step "Unicode and long path"
# Nested Unicode directory names, well past Windows' 260-character MAX_PATH.
DEEP="$OUT"
for i in 1 2 3 4 5 6; do
  DEEP="$DEEP/追蹤資料-trace-données-$i-abcdefghijklmnopqrstuvwxyz0123456789"
done
mkdir -p "$DEEP"
cp "$TRACES/smp_basic.btf" "$DEEP/範例 trace ü.btf"
if [ "${#DEEP}" -le 260 ]; then
  echo "path is only ${#DEEP} characters" >&2
  exit 1
fi
"$BIN" info "$DEEP/範例 trace ü.btf" | grep '^Migrations: 610' > /dev/null
"$BIN" report "$DEEP/範例 trace ü.btf" -o "$DEEP/報告.html" --format html
test -s "$DEEP/報告.html"

step "reports and exports"
"$BIN" findings "$TRACES/smp_basic.btf" --json > "$OUT/findings.json"
"$BIN" migrations "$TRACES/smp_basic.btf" -o "$OUT/migrations.csv"
"$BIN" perfetto "$TRACES/smp_basic.btf" -o "$OUT/perfetto.json"
"$BIN" compare "$TRACES/smp_basic.btf" "$TRACES/smp_migration.btf" -o "$OUT/compare.html" --format html
for f in findings.json migrations.csv perfetto.json compare.html; do
  test -s "$OUT/$f"
done

step "software-rendered timeline snapshot"
"$BIN" snapshot "$TRACES/smp_basic.btf" -o "$OUT/timeline.png" --view timeline
test "$(head -c 8 "$OUT/timeline.png" | od -An -tx1 | tr -d ' \n')" = 89504e470d0a1a0a

step "malformed input fails cleanly"
if "$BIN" info "$OUT/does-not-exist.btf" > /dev/null 2>&1; then
  echo "a missing trace must fail" >&2
  exit 1
fi

echo "smoke test passed"
