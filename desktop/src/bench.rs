//! `btfviewer bench-timeline` — the TODO §13 performance gate for the
//! timeline renderer: synthetic traces of 100k / 1M / 10M segments with
//! hundreds of task rows and 32+ cores, timed for index + LOD build and for
//! per-frame rendering at 1920×1080 across fit, deep zoom-out, rapid zoom,
//! and random pans. Run it in release mode (`cargo run --release -p
//! btfviewer -- bench-timeline`).

use std::time::Instant;

use btf_core::index::{RowSpans, TimelineIndex, TimelineRow};

use crate::timeline::{FrameStats, Overlays, Renderer, Theme, ViewMode, Viewport};

/// Deterministic xorshift64*.
struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 >> 12;
        self.0 ^= self.0 << 25;
        self.0 ^= self.0 >> 27;
        self.0.wrapping_mul(0x2545_F491_4F6C_DD1D)
    }

    fn below(&mut self, n: u64) -> u64 {
        self.next() % n.max(1)
    }
}

/// A synthetic SMP schedule: every core back-to-back runs slices of random
/// tasks (1..=200 µs, with occasional idle gaps).
pub fn synthetic_index(segments: usize, tasks: usize, cores: usize, seed: u64) -> TimelineIndex {
    let mut rng = Rng(seed | 1);
    let mut by_task: Vec<Vec<(i64, i64, u32)>> = vec![Vec::new(); tasks];
    let mut by_core: Vec<Vec<(i64, i64, u32)>> = vec![Vec::new(); cores];
    let mut clock = vec![0i64; cores];
    for i in 0..segments {
        let core = i % cores;
        let task = rng.below(tasks as u64) as u32;
        let len = 1 + rng.below(200) as i64;
        let gap = if rng.below(8) == 0 {
            rng.below(50) as i64
        } else {
            0
        };
        let start = clock[core] + gap;
        let end = start + len;
        clock[core] = end;
        by_task[task as usize].push((start, end, task));
        by_core[core].push((start, end, task));
    }
    let time_max = clock.iter().copied().max().unwrap_or(1);
    TimelineIndex {
        task_rows: by_task
            .into_iter()
            .enumerate()
            .map(|(i, s)| {
                TimelineRow::new(
                    format!("Task{i}"),
                    format!("Task{i}"),
                    Some(i as u32),
                    RowSpans::new(s),
                )
            })
            .collect(),
        core_rows: by_core
            .into_iter()
            .enumerate()
            .map(|(i, s)| {
                TimelineRow::new(
                    format!("Core_{i}"),
                    format!("Core_{i}"),
                    None,
                    RowSpans::new(s),
                )
            })
            .collect(),
        core_task_rows: Vec::new(),
        sti_rows: Vec::new(),
        interval_rows: Vec::new(),
        task_labels: (0..tasks).map(|i| format!("Task{i}")).collect(),
        task_is_system: vec![false; tasks],
        time_min: 0,
        time_max,
    }
}

struct Timing {
    frames: usize,
    total_ms: f64,
    max_ms: f64,
    last: FrameStats,
}

fn time_frames(
    index: &TimelineIndex,
    mode: ViewMode,
    viewports: &[Viewport],
    w: u32,
    h: u32,
) -> Timing {
    let mut renderer = Renderer::new();
    let mut buf = vec![0u8; w as usize * h as usize * 4];
    let rows = mode.rows(index, true, &[]);
    let mut t = Timing {
        frames: 0,
        total_ms: 0.0,
        max_ms: 0.0,
        last: FrameStats::default(),
    };
    for vp in viewports {
        let start = Instant::now();
        t.last = renderer.render(
            index,
            &rows,
            vp,
            &Overlays::default(),
            &Theme::DARK,
            w,
            h,
            &mut buf,
        );
        let ms = start.elapsed().as_secs_f64() * 1000.0;
        t.frames += 1;
        t.total_ms += ms;
        t.max_ms = t.max_ms.max(ms);
    }
    t
}

/// Runs the gate and prints a table; returns `true` when every scenario's
/// worst frame is under `budget_ms`.
pub fn run(sizes: &[usize], budget_ms: f64) -> bool {
    let (w, h) = (1920u32, 1080u32);
    let mut ok = true;
    println!(
        "{:>10} {:>6} {:>5} {:>9} {:>12} {:<28} {:>9} {:>9} {:>10}",
        "segments",
        "tasks",
        "cores",
        "build ms",
        "lod groups",
        "scenario",
        "avg ms",
        "max ms",
        "drawn"
    );
    for &n in sizes {
        let (tasks, cores) = (500, 64);
        let start = Instant::now();
        let index = synthetic_index(n, tasks, cores, 0x5eed_0000 + n as u64);
        let build_ms = start.elapsed().as_secs_f64() * 1000.0;
        let lod: usize = index
            .task_rows
            .iter()
            .chain(&index.core_rows)
            .map(|r| r.lod.stored_groups())
            .sum();
        let span = index.time_max as f64;
        // Every frame includes the pinned CPU-load strip, as in the GUI.
        let fit = Viewport {
            t0: 0.0,
            t1: span,
            scroll_px: 0.0,
            row_px: 20,
            top_px: 40,
        };
        let mut rng = Rng(0xfeed + n as u64);
        let mut scenarios: Vec<(&str, ViewMode, Vec<Viewport>)> = Vec::new();
        scenarios.push(("task view, fit", ViewMode::Task, vec![fit; 20]));
        scenarios.push((
            "core view, fit",
            ViewMode::Core,
            vec![Viewport { row_px: 16, ..fit }; 20],
        ));
        // Rapid zoom: 60 frames from fit to 1e-6 of the span and back.
        let zoom: Vec<Viewport> = (0..60)
            .map(|i| {
                let k = if i < 30 { i } else { 59 - i } as f64;
                let s = span * 10f64.powf(-k / 5.0);
                let c = span * 0.37;
                Viewport {
                    t0: c - s / 2.0,
                    t1: c + s / 2.0,
                    ..fit
                }
            })
            .collect();
        scenarios.push(("task view, rapid zoom", ViewMode::Task, zoom.clone()));
        scenarios.push(("core view, rapid zoom", ViewMode::Core, zoom));
        // Random pans at a mid zoom (1% of the span) and vertical scrolls.
        let pans: Vec<Viewport> = (0..60)
            .map(|_| {
                let s = span * 0.01;
                let t0 = rng.below(span as u64) as f64;
                Viewport {
                    t0,
                    t1: t0 + s,
                    scroll_px: rng.below((tasks * 20) as u64) as f64,
                    ..fit
                }
            })
            .collect();
        scenarios.push(("task view, random pan", ViewMode::Task, pans));
        for (i, (name, mode, vps)) in scenarios.into_iter().enumerate() {
            let t = time_frames(&index, mode, &vps, w, h);
            let drawn = t.last.raw_spans + t.last.lod_groups;
            if t.max_ms > budget_ms {
                ok = false;
            }
            let (seg, ta, co, b, l) = if i == 0 {
                (
                    n.to_string(),
                    tasks.to_string(),
                    cores.to_string(),
                    format!("{build_ms:.0}"),
                    lod.to_string(),
                )
            } else {
                Default::default()
            };
            println!(
                "{seg:>10} {ta:>6} {co:>5} {b:>9} {l:>12} {name:<28} {:>9.2} {:>9.2} {drawn:>10}",
                t.total_ms / t.frames as f64,
                t.max_ms,
            );
        }
    }
    println!(
        "\nframe budget {budget_ms} ms at {w}x{h}: {}",
        if ok { "PASS" } else { "FAIL" }
    );
    ok
}
