#!/usr/bin/env bash
# Regenerate V1 golden outputs for one fixture (see tests/README.md).
# Usage (from BTFViewer/): rust/tests/gen_goldens.sh <fixture-name> <trace-file>
set -euo pipefail
name="$1"; trace="$2"
out="rust/tests/expected/$name"
mkdir -p "$out"
v1() {
  PYTHONPATH=rust/tests python3.13 -c "import qtstub, sys, runpy; sys.argv = ['btf_viewer.py'] + sys.argv[1:]; runpy.run_path('builds/btf_viewer.py', run_name='__main__')" "$@"
}
v1 info "$trace" --json > "$out/trace_model.json"
v1 migrations "$trace" > "$out/migrations.csv"
# Structural trace health (no CLI command in V1: call the function directly).
PYTHONPATH=rust/tests python3.13 - "$trace" > "$out/health.json" <<'PY'
import sys, json, runpy, qtstub
g = runpy.run_path('builds/btf_viewer.py', run_name='v1_lib')
print(json.dumps(g['build_trace_health_result'](g['_parse_btf'](sys.argv[1])), indent=2, sort_keys=True))
PY
tmp="$(mktemp -d)"
v1 report "$trace" -o "$tmp/report.json" --format json > /dev/null
v1 report "$trace" -o "$out/statistics.csv" --format csv > /dev/null
v1 perfetto "$trace" -o "$out/perfetto.json" > /dev/null
python3.13 - "$out" "$trace" "$tmp/report.json" <<'PY'
import json, sys
out, trace, report = sys.argv[1:4]
def dump(obj, path):
    open(path, "w").write(json.dumps(obj, indent=2, sort_keys=True) + "\n")
info = json.load(open(f"{out}/trace_model.json"))
info["file"] = trace.removeprefix("rust/")
dump(info, f"{out}/trace_model.json")
rep = json.load(open(report))
rep["generated"] = "<normalized-for-golden-fixture>"
dump(rep, f"{out}/report_snapshot.json")
dump(rep["findings"], f"{out}/findings.json")
dump(rep["investigation_findings"], f"{out}/investigation_findings.json")
PY
gzip -9 -n -f "$out/perfetto.json"
rm -rf "$tmp"
ls -la "$out"
