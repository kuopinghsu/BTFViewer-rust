import sys, json, runpy, os
sys.path.insert(0, 'rust/tests')
import qtstub  # noqa
g = runpy.run_path('builds/btf_viewer.py', run_name='v1_lib')
out = sys.argv[1]
trace = g['_parse_btf']('rust/tests/traces/smp_basic.btf')
ident = g['trace_identity'](trace, 'smp_basic.btf')
new, addb, adde, link = g['new_investigation'], g['add_bookmark'], g['add_evidence'], g['link_bookmarks']

# 1. Built through V1's API.
inv = new(title="Why is Med[93] late?", trace_identity=ident, analysis_range={"start": 1100000, "end": 1150000})
inv = addb(inv, type="observation", title="Med blocked 9 ms", note="see gap", refs=[
    {"kind": "finding", "rule_id": "blocking", "label": "Blocking"},
    {"kind": "entity", "entity": "Med[93]", "label": "Med[93]"},
    {"kind": "range", "range": {"start": 1100000, "end": 1120000}, "time": 1110000, "label": "gap"},
    {"kind": "metric", "metric": "Blocking Time", "label": "Blocking Time"}])
inv = addb(inv, type="hypothesis", title="Priority inversion", note="Low holds the mutex")
inv = adde(inv, title="Low held mutex 8 ms", note="hold", role="supporting", source="Statistics", kind="measured",
           author="btfviewer", refs=[{"kind": "metric", "metric": "Mutex Hold", "label": "h"}], task="Low[92]", core="Core_1",
           value=8.13, unit="ms", scope={"start": 1100000, "end": 1120000}, trace_id=ident["hash"], created_at="2026-01-01T00:00:00Z")
inv = adde(inv, title="int value", role="supporting", source="Timeline", kind="derived", author="user", value=5,
           refs=[{"kind": "range", "range": {"start": 1, "end": 2}}])
inv = adde(inv, title="AI claims measured", role="contradicting", source="AI suggestion", kind="measured", author="ai",
           refs=[{"kind": "finding", "rule_id": "blocking"}])
inv = adde(inv, title="no refs measured", role="supporting", kind="measured", author="user")
inv = addb(inv, type="verification", title="Check mutex owner")
inv = addb(inv, type="conclusion", title="Boost Low", refs=[{"kind": "finding", "rule_id": "blocking"}])
ids = [b["id"] for b in inv["bookmarks"]]
inv = link(inv, ids[0], ids[1], "supports") if False else link(inv, ids[0], ids[1], "supports")
inv = link(inv, ids[2], ids[1], "verifies")
inv = link(inv, ids[3], ids[1], "contradicts")
inv = g['set_conclusion'](inv, "  Boost priority of Low  ")
inv = g['add_unresolved_question'](inv, "Does it repeat?")
inv = g['add_unresolved_question'](inv, "Does it repeat?")
inv = g['set_status'](inv, "ready_to_conclude", updated_at="2026-01-02T00:00:00Z")
open(f"{out}/api.json", "w").write(g['dump_investigation'](inv))

# 2. Blank + minimal.
open(f"{out}/blank.json", "w").write(g['dump_investigation'](new()))
open(f"{out}/titled.json", "w").write(g['dump_investigation'](new(title="T")))

# 3. Scaffolded from findings.
findings = [
  {"id": "f1", "rule_id": "blocking", "title": "Off-CPU gaps", "text": "long gaps", "severity": "warning", "entities": ["Med[93]", "Low[92]"], "affected_range": {"start": 10, "end": 20}, "inspect": "Blocking Time"},
  {"id": "f2", "rule_id": "migration", "title": "Migrations", "text": "many", "severity": "error", "entities": [], "inspect": ""},
  {"id": "f3", "rule_id": "info_rule", "title": "FYI", "text": "", "severity": "info"},
]
inv = g['scaffold_investigation_from_findings'](new(title="S", trace_identity=ident), findings=findings, cursor_range={"start": 5, "end": 9})
open(f"{out}/scaffold.json", "w").write(g['dump_investigation'](inv))

# 4. Legacy / messy raw documents (V1 loads and repairs them).
raws = {
 "legacy1": {"title": "old", "bookmarks": [
    {"id": "a", "type": "supporting", "title": "A", "refs": [{"kind": "finding", "rule_id": "x"}]},
    {"id": "b", "type": "supporting", "title": "B", "note": "n"},
    {"id": "c", "type": "hypothesis", "title": "H"}], "conclusion": "done", "links": [{"from": "a", "to": "c", "relation": "supports"}]},
 "messy1": {"title": 123, "conclusion": None, "future": {"a": [1, 2, {"b": None}]}, "unresolved_questions": ["a", 5, "", None],
    "bookmarks": [{"id": 9, "type": "Hypothesis", "seq": "3", "note": False, "refs": [{"kind": "range", "range": {"start": "5", "end": 9.9}, "time": "7.5"}]},
                  {"id": "9", "type": "nonsense", "title": "  ", "evidence": {"source": "AI suggestion", "kind": "measured", "value": "3.5", "scope": {"start": 1, "end": None}}},
                  "not-a-dict", None,
                  {"type": "supporting", "title": "Dup Title!!", "refs": [{"kind": "metric", "label": "Only Label"}, {"kind": "entity", "label": "Ent"}, {"kind": "zzz"}]},
                  {"type": "supporting", "title": "Dup Title!!"}],
    "links": [{"from": "9", "to": "supporting-dup-title", "relation": "SUPPORTS"}, {"from": "9", "to": "9"}, {"from": "9", "to": "ghost"}, {"from": "9", "to": "supporting-dup-title", "relation": "contradicts"}],
    "status": "CLOSED", "next_seq": 99},
 "messy2": {"bookmarks": 7, "links": {"a": 1}, "trace_identity": {"file": "x.btf", "hash": "abc", "time_scale": "ns", "event_count": "12", "span": {"start": 1, "end": 2}}, "analysis_range": {"start": 5, "end": 8}},
 "status_derive": {"bookmarks": [{"type": "hypothesis", "title": "h"}], "unresolved_questions": []},
 "status_bad": {"status": "flying", "unresolved_questions": ["q"]},
 "float_seq": {"bookmarks": [{"id": "a", "type": "observation", "seq": 2.7}, {"id": "b", "type": "observation", "seq": 0}, {"id": "c", "type": "observation", "seq": -3}]},
}
for k, v in raws.items():
    open(f"{out}/raw_{k}.json", "w").write(json.dumps(v))
for k, txt in {"notjson": "hello", "empty": "", "array": "[1,2]", "number": "5"}.items():
    open(f"{out}/raw_{k}.json", "w").write(txt)
print(len(os.listdir(out)), "files")
