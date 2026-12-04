//! Migrations dialog (TODO §14, contextual Migration analysis): a
//! [`btf_analysis::migration::MigrationProfile`] as a summary line and a
//! table of display text.

use btf_analysis::migration::migration_profile;
use btf_analysis::sections::Target;
use btf_core::format::task_name::task_display_name;
use btf_core::format::time::format_time;
use btf_core::trace::Trace;

/// Rows beyond this are counted in the summary but not listed.
pub const MAX_ROWS: usize = 5000;

#[derive(Debug, Clone, PartialEq)]
pub struct MigrationView {
    pub target: Target,
    /// The task's display name or the core name.
    pub subject: String,
    pub summary: String,
    pub headers: Vec<&'static str>,
    pub rows: Vec<Vec<String>>,
    /// Parallel to `rows`: the migration follows a cross-core mutex hold.
    pub lock_bounce: Vec<bool>,
    /// Parallel to `rows`: (time, gap, merge key) to show on the timeline.
    pub at: Vec<(i64, i64, String)>,
    /// Matching migrations not listed (past [`MAX_ROWS`]).
    pub hidden: usize,
    pub corridor_scope: Option<(String, Option<(i64, i64)>)>,
}

pub fn task_name(trace: &Trace, mk: &str) -> String {
    task_display_name(trace.task_repr.get(mk).map_or(mk, String::as_str))
}

fn plural(n: usize, one: &str, many: &str) -> String {
    format!("{n} {}", if n == 1 { one } else { many })
}

/// `scope` limits the migrations to those at `lo..=hi`; times are shown
/// relative to `origin`, like the timeline ruler.
pub fn migrations(
    trace: &Trace,
    target: &Target,
    scope: Option<(i64, i64)>,
    origin: i64,
) -> MigrationView {
    let scale = trace.meta.time_scale();
    let p = migration_profile(trace, target, scope);
    let n = p.migrations.len();
    let mut parts = vec![plural(n, "migration", "migrations")];
    if n == 0 && scope.is_some() {
        parts[0].push_str(" in this scope");
    }
    if n > 0 {
        match target {
            Target::Task(_) => parts.push(format!(
                "{} ({})",
                plural(p.cores.len(), "core", "cores"),
                p.cores.join(", ")
            )),
            Target::Core(_) => {
                parts.push(format!("{} in · {} out", p.incoming, n - p.incoming));
                if let Some((mk, k)) = &p.busiest_task {
                    parts.push(format!("busiest task {} ({k})", task_name(trace, mk)));
                }
            }
        }
    }
    if let Some(((from, to), k)) = &p.busiest_corridor {
        parts.push(format!("busiest corridor {from} → {to} ({k})"));
    }
    if let Some(gap) = p.median_gap {
        parts.push(format!("median gap {}", format_time(gap, scale)));
    }
    if p.lock_bounces > 0 {
        parts.push(plural(p.lock_bounces, "lock bounce", "lock bounces"));
    }

    let listed = &p.migrations[..n.min(MAX_ROWS)];
    let bounce = |ns: i64| trace.lock_bounce_migration_ns.contains(&ns);
    MigrationView {
        target: target.clone(),
        subject: match target {
            Target::Task(mk) => task_name(trace, mk),
            Target::Core(c) => c.clone(),
        },
        summary: parts.join(" · "),
        headers: vec!["Time", "Task", "From", "To", "Gap", "Note"],
        rows: listed
            .iter()
            .map(|m| {
                vec![
                    format_time(m.ns - origin, scale),
                    task_name(trace, &m.merge_key),
                    m.from_core.to_string(),
                    m.to_core.to_string(),
                    format_time(m.gap_ns, scale),
                    if bounce(m.ns) { "Lock bounce" } else { "" }.to_string(),
                ]
            })
            .collect(),
        lock_bounce: listed.iter().map(|m| bounce(m.ns)).collect(),
        at: listed
            .iter()
            .map(|m| (m.ns, m.gap_ns, m.merge_key.to_string()))
            .collect(),
        hidden: n - listed.len(),
        corridor_scope: None,
    }
}

pub fn corridor_events(
    trace: &Trace,
    from: String,
    to: String,
    events: Vec<&btf_core::parser::migrations::Migration>,
    window: Option<(i64, i64)>,
    scope: String,
) -> MigrationView {
    let scale = trace.meta.time_scale();
    let n = events.len();
    let listed = &events[..n.min(MAX_ROWS)];
    let lock_bounce: Vec<_> = listed
        .iter()
        .map(|m| trace.lock_bounce_migration_ns.contains(&m.ns))
        .collect();
    let rows = listed
        .iter()
        .zip(&lock_bounce)
        .map(|(m, bounce)| {
            vec![
                format_time(m.ns - trace.time_min, scale),
                task_name(trace, &m.merge_key),
                m.from_core.to_string(),
                m.to_core.to_string(),
                format_time(m.gap_ns, scale),
                if *bounce {
                    "Handoff suspect".into()
                } else {
                    String::new()
                },
            ]
        })
        .collect();
    MigrationView {
        target: Target::Core(from.clone()),
        subject: format!("{from} → {to}"),
        summary: plural(n, "migration", "migrations"),
        headers: vec!["Time", "Task", "From", "To", "Gap", "Note"],
        rows,
        lock_bounce,
        at: listed
            .iter()
            .map(|m| (m.ns, m.gap_ns, m.merge_key.to_string()))
            .collect(),
        hidden: n - listed.len(),
        corridor_scope: Some((scope, window)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_summary_and_rows_describe_the_profile() {
        let t = Trace::from_text(
            "#timeScale ns\n\
             0,Core_0,0,T,A,0,resume,\n0,Core_1,0,T,B,0,resume,\n\
             100,Core_0,0,T,A,0,preempt,\n120,Core_1,0,T,B,0,preempt,\n\
             125,Core_0,0,T,B,0,resume,\n140,Core_0,0,T,B,0,preempt,\n\
             150,Core_1,0,T,A,0,resume,\n200,Core_1,0,T,A,0,preempt,\n\
             260,Core_0,0,T,A,0,resume,\n300,Core_0,0,T,A,0,preempt,\n",
        );
        let a = t.migrations[0].merge_key.to_string();

        let v = migrations(&t, &Target::Task(a.clone()), None, 0);
        assert_eq!(v.subject, "A");
        assert_eq!(v.rows.len(), 2);
        assert_eq!(v.rows[0][..4], ["100.000 ns", "A", "Core_0", "Core_1"]);
        let shifted = migrations(&t, &Target::Task(a.clone()), None, 40);
        assert_eq!(shifted.rows[0][0], "60.000 ns");
        assert_eq!(v.at[0], (100, 50, a.clone()));
        assert!(v.summary.starts_with("2 migrations · 2 cores (Core_0, Core_1) · busiest corridor Core_0 → Core_1 (1) · median gap "),
            "{}", v.summary);

        let core = migrations(&t, &Target::Core("Core_0".into()), None, 0);
        assert_eq!(core.rows.len(), 3);
        assert!(
            core.summary
                .starts_with("3 migrations · 2 in · 1 out · busiest task A (2) · "),
            "{}",
            core.summary
        );

        let none = migrations(&t, &Target::Task(a), Some((400, 500)), 0);
        assert_eq!(none.summary, "0 migrations in this scope");
        assert!(none.rows.is_empty() && none.hidden == 0);
    }
}
