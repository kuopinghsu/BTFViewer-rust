#!/usr/bin/env python3
"""Write tests/traces/large_lod.btf.gz: 2 cores, 4 tasks, 10,000 segments
per task, so a fitted timeline row holds more than 3 spans per pixel even
on a 2,000-pixel-wide (HiDPI) timeline and the renderer has to draw LOD
groups. Deterministic (fixed seed, gzip without a timestamp).

Usage (from BTFViewer/rust): python3 tests/traces/gen_large_lod.py
"""
import gzip
import random

random.seed(20261001)
SEGMENTS_PER_TASK = 10000
lines = [
    "#version 2.2.0",
    "#creator gen_large_lod.py",
    "#timeScale ns",
]
events = []
for core in range(2):
    tasks = [f"Dense{2 * core}[{2 * core + 1}]", f"Dense{2 * core + 1}[{2 * core + 2}]"]
    t = 100 + core * 7
    for name in tasks:
        events.append((t, 0, f"{t},Core_{core},0,T,{name},0,preempt,create pri:{2 + core}"))
        t += 10
    for i in range(SEGMENTS_PER_TASK * 2):
        name = tasks[i % 2]
        start = t + random.randrange(5, 40)
        end = start + random.randrange(20, 400)
        events.append((start, 1, f"{start},Core_{core},0,T,{name},0,resume,"))
        events.append((end, 0, f"{end},Core_{core},0,T,{name},0,preempt,"))
        t = end
events.sort(key=lambda e: (e[0], e[1]))
lines += [e[2] for e in events]
data = ("\n".join(lines) + "\n").encode()
with open("tests/traces/large_lod.btf.gz", "wb") as f:
    f.write(gzip.compress(data, compresslevel=9, mtime=0))
