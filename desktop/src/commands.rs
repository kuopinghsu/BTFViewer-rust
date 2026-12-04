//! Headless CLI command dispatch. Behavioral reference:
//! `btf_viewer_pkg/cli.py`. Target commands (V1 parity):
//!
//! ```text
//! btfviewer trace.btf
//! btfviewer info trace.btf
//! btfviewer report trace.btf -o report.html
//! btfviewer compare baseline.btf candidate.btf
//! btfviewer migrations trace.btf
//! ```
//!
//! Potential V2 additions: `stats --json`, `findings --json`,
//! `verify baseline.btf candidate.btf`. Must not initialize Slint.
//!
//! Implemented commands include `info`, `migrations`, `findings`, `report`,
//! `health`, `verify`, `compare`, `investigation`, `workspace`, `slice`,
//! `perfetto`, and `snapshot`. See each `run_*` function for details.

use btf_analysis::findings::analysis_findings;
use btf_analysis::timing::{
    tick_health_report, DeadlineBudgetAnalysis, TickHealth, TickHealthReport,
};
use btf_core::format::gzip::compress_stored;
use btf_core::format::slice::filter_btf_text_to_range;
use btf_core::format::source::load_source;
use btf_core::trace::{Scope, Trace};
use btf_report::csv::{migrations_csv, statistics_csv};
use btf_report::json::report::{stats_report_json, tick_health_lower, utc_now_iso};
use btf_report::json::{finding_to_json, severity_str, JsonValue};
use btf_report::perfetto::{perfetto_trace, Window as PerfettoWindow};
use btf_report::time::format_time;

/// Runs a CLI subcommand and returns the process exit code.
pub fn run_cli(args: &[String]) -> i32 {
    match args {
        [cmd, rest @ ..] if cmd == "info" => run_info(rest),
        [cmd, rest @ ..] if cmd == "migrations" => run_migrations(rest),
        [cmd, rest @ ..] if cmd == "findings" => run_findings(rest),
        [cmd, rest @ ..] if cmd == "report" => run_report(rest),
        [cmd, rest @ ..] if cmd == "stats" => run_stats(rest),
        [cmd, rest @ ..] if cmd == "ai-test" => run_ai_test(rest),
        [cmd, rest @ ..] if cmd == "health" => run_health(rest),
        [cmd, rest @ ..] if cmd == "verify" => run_verify(rest),
        [cmd, rest @ ..] if cmd == "compare" => run_compare(rest),
        [cmd, rest @ ..] if cmd == "analyze" => run_analyze(rest),
        [cmd, rest @ ..] if cmd == "investigation" => run_investigation(rest),
        [cmd, rest @ ..] if cmd == "workspace" => run_workspace(rest),
        [cmd, rest @ ..] if cmd == "slice" => run_slice(rest),
        [cmd, rest @ ..] if cmd == "perfetto" => run_perfetto(rest),
        [cmd, rest @ ..] if cmd == "snapshot" => run_snapshot(rest),
        [cmd, rest @ ..] if cmd == "bench-timeline" => {
            // Dev-only performance gate (TODO §13); sizes may be given.
            let sizes: Vec<usize> = rest.iter().filter_map(|a| a.parse().ok()).collect();
            let sizes = if sizes.is_empty() {
                vec![100_000, 1_000_000, 10_000_000]
            } else {
                sizes
            };
            if crate::bench::run(&sizes, 16.7) {
                0
            } else {
                1
            }
        }
        [cmd] if matches!(cmd.as_str(), "--version" | "-V" | "version") => {
            print_version();
            0
        }
        [cmd] if matches!(cmd.as_str(), "--help" | "-h" | "help") => {
            print!("{}", help_text());
            0
        }
        [cmd, ..] => {
            eprintln!("btfviewer: unknown command {cmd:?}\n");
            eprint!("{}", help_text());
            2
        }
        [] => unreachable!("no arguments opens the GUI"),
    }
}

/// `investigation <file.json> [--trace T] [--format text|json|html] [-o PATH]`
/// — reads a V1 or V2 investigation, repairs it the way V1's loader does,
/// and prints or exports it. With `--trace`, references are checked against
/// that trace and stale ones are flagged.
fn run_investigation(args: &[String]) -> i32 {
    use btf_analysis::investigation::ResolveContext;
    use btf_report::investigation::{
        dump_investigation, investigation_html, investigation_text, load_investigation_text,
    };
    let (mut file, mut trace_path, mut format, mut output) =
        (None::<&str>, None::<&str>, None::<&str>, None::<&str>);
    let mut it = args.iter();
    while let Some(arg) = it.next() {
        let mut value = |flag: &str| match it.next() {
            Some(v) => Ok(v.as_str()),
            None => {
                eprintln!("btfviewer investigation: {flag} expects a value");
                Err(2)
            }
        };
        match arg.as_str() {
            "--trace" => match value(arg) {
                Ok(v) => trace_path = Some(v),
                Err(c) => return c,
            },
            "--format" => match value(arg) {
                Ok(v) => format = Some(v),
                Err(c) => return c,
            },
            "-o" | "--output" => match value(arg) {
                Ok(v) => output = Some(v),
                Err(c) => return c,
            },
            other if file.is_none() && !other.starts_with('-') => file = Some(other),
            other => {
                eprintln!("btfviewer investigation: unrecognized argument {other:?}");
                return 2;
            }
        }
    }
    let Some(file) = file else {
        eprintln!("btfviewer investigation: usage: investigation <file.json> [--trace T] [--format text|json|html] [-o PATH]");
        return 2;
    };
    let text = match std::fs::read_to_string(absolute(file)) {
        Ok(t) => t,
        Err(e) => {
            eprintln!("error: cannot read investigation: {e}");
            return 1;
        }
    };
    let inv = load_investigation_text(&text);
    let broken = match trace_path {
        None => None,
        Some(p) => {
            let abs = absolute(p);
            let trace = match Trace::from_path_scoped(std::path::Path::new(&abs), Scope::Full) {
                Ok(t) => t,
                Err(e) => {
                    eprintln!("error: failed to parse trace: {e}");
                    return 1;
                }
            };
            // V1 checks finding references against the rules this trace
            // produces now, so a rule that no longer fires is flagged.
            let findings = btf_analysis::findings::analysis_findings(
                &trace,
                &btf_analysis::timing::DeadlineBudgetAnalysis::default(),
            );
            let rules: Vec<&str> = findings.iter().map(|f| f.rule_id).collect();
            let name = std::path::Path::new(&abs)
                .file_name()
                .map_or(abs.clone(), |n| n.to_string_lossy().into_owned());
            Some(inv.broken_references(&ResolveContext::from_trace(&trace, &name, &rules)))
        }
    };
    let format = format
        .or_else(|| {
            output.map(|o| {
                let l = o.to_lowercase();
                if l.ends_with(".html") || l.ends_with(".htm") {
                    "html"
                } else if l.ends_with(".json") {
                    "json"
                } else {
                    "text"
                }
            })
        })
        .unwrap_or("text");
    let generator = format!("BTFViewer {}", env!("CARGO_PKG_VERSION"));
    let body = match format {
        "json" => format!("{}\n", dump_investigation(&inv)),
        "html" => investigation_html(&inv, &generator, &utc_now_iso(), broken.as_ref()),
        "text" => investigation_text(&inv, broken.as_ref()),
        other => {
            eprintln!("btfviewer investigation: unknown --format {other:?} (text, json, html)");
            return 2;
        }
    };
    match output {
        None => print!("{body}"),
        Some(out) => {
            if let Err(e) = std::fs::write(out, body) {
                eprintln!("error: {e}");
                return 1;
            }
            println!("{out}");
        }
    }
    0
}

/// `analyze <candidate> --baseline <trace|baseline.json>
/// [--save-baseline out.json] [--fail-on-regression]` — V1's deterministic
/// CI gate. The optional `--ai` narrative is deliberately kept out of this
/// offline command until `btf-ai` has a provider implementation.
fn run_analyze(args: &[String]) -> i32 {
    use btf_report::analyze::{
        evaluate_regression, format_regression_report, load_baseline, snapshot_from_summary,
    };

    let (args, candidate_scope) = match take_scope("analyze", args) {
        Ok(v) => v,
        Err(code) => return code,
    };
    let (mut path, mut baseline, mut save) = (None::<&str>, None::<&str>, None::<&str>);
    let (mut lo_b, mut hi_b) = (None::<i64>, None::<i64>);
    let mut fail_on_regression = false;
    let mut it = args.iter();
    while let Some(arg) = it.next() {
        match arg.as_str() {
            "--fail-on-regression" => fail_on_regression = true,
            "--ai" => {
                eprintln!("btfviewer analyze: --ai is not implemented yet; the offline CI gate is available");
                return 2;
            }
            "--baseline" | "--save-baseline" => {
                let Some(value) = it.next() else {
                    eprintln!("btfviewer analyze: {arg} expects a value");
                    return 2;
                };
                if arg == "--baseline" {
                    baseline = Some(value);
                } else {
                    save = Some(value);
                }
            }
            "--lo-b" | "--hi-b" => {
                let Some(value) = it.next() else {
                    eprintln!("btfviewer analyze: {arg} expects a value");
                    return 2;
                };
                let parsed = match value.parse::<i64>() {
                    Ok(v) => v,
                    Err(_) => {
                        eprintln!("btfviewer analyze: {arg}: invalid int value: {value:?}");
                        return 2;
                    }
                };
                if arg == "--lo-b" {
                    lo_b = Some(parsed);
                } else {
                    hi_b = Some(parsed);
                }
            }
            other if path.is_none() && !other.starts_with('-') => path = Some(other),
            other => {
                eprintln!("btfviewer analyze: unrecognized argument {other:?}");
                return 2;
            }
        }
    }
    let Some(path) = path else {
        eprintln!("btfviewer analyze: usage: analyze <trace.btf> --baseline PATH [--save-baseline PATH] [--fail-on-regression]");
        return 2;
    };
    let baseline_scope = match (lo_b, hi_b) {
        (None, None) => Scope::Full,
        (Some(lo), Some(hi)) if hi > lo => Scope::Range { lo, hi },
        (Some(_), Some(_)) => {
            eprintln!("error: baseline range --hi must be greater than --lo");
            return 1;
        }
        _ => {
            eprintln!("error: baseline range --lo and --hi must be given together");
            return 1;
        }
    };
    let load_trace = |input: &str, scope: Scope| -> Result<(Trace, String), String> {
        let abs = absolute(input);
        let (archive, _) = btf_core::format::zip::split_member_path(&abs);
        if !std::path::Path::new(archive).is_file() {
            return Err(format!("trace file not found: {abs}"));
        }
        let trace = Trace::from_path_scoped(std::path::Path::new(&abs), scope)
            .map_err(|e| format!("failed to parse trace: {e}"))?;
        let name = abs
            .rsplit("::")
            .next()
            .and_then(|p| std::path::Path::new(p).file_name())
            .map_or_else(|| abs.clone(), |n| n.to_string_lossy().into_owned());
        Ok((trace, name))
    };
    let (candidate, candidate_name) = match load_trace(path, candidate_scope) {
        Ok(v) => v,
        Err(e) => {
            eprintln!("error: {e}");
            return 1;
        }
    };
    let candidate_snapshot = snapshot_from_summary(
        &btf_report::json::report::trace_summary_json(&candidate),
        &candidate_name,
    );

    if let Some(save_path) = save {
        let body = format!("{}\n", candidate_snapshot.to_pretty_string());
        if let Err(e) = std::fs::write(save_path, body) {
            eprintln!("error: {e}");
            return 1;
        }
        println!("{save_path}");
        if baseline.is_none() && !fail_on_regression {
            return 0;
        }
    }
    let Some(baseline_path) = baseline else {
        eprintln!("error: --baseline PATH is required unless only --save-baseline");
        return 1;
    };
    let (baseline_snapshot, baseline_name) = if baseline_path.to_lowercase().ends_with(".json") {
        let text = match std::fs::read_to_string(absolute(baseline_path)) {
            Ok(v) => v,
            Err(e) => {
                eprintln!("error: {e}");
                return 1;
            }
        };
        match load_baseline(&text) {
            Ok(v) => {
                let name = v
                    .get("name")
                    .and_then(JsonValue::as_str)
                    .filter(|s| !s.is_empty())
                    .unwrap_or("baseline")
                    .to_string();
                (v, name)
            }
            Err(e) => {
                eprintln!("error: {e}");
                return 1;
            }
        }
    } else {
        let (trace, name) = match load_trace(baseline_path, baseline_scope) {
            Ok(v) => v,
            Err(e) => {
                eprintln!("error: {e}");
                return 1;
            }
        };
        (
            snapshot_from_summary(&btf_report::json::report::trace_summary_json(&trace), &name),
            name,
        )
    };
    let result = evaluate_regression(&candidate_snapshot, &baseline_snapshot);
    print!(
        "{}",
        format_regression_report(&result, &format!("{candidate_name} vs {baseline_name}"))
    );
    if fail_on_regression && result.failed {
        1
    } else {
        0
    }
}

/// `ai-test [--dataset PATH] [--config suite.xml] [--fail-under N]` — scores
/// canned evidence responses offline or runs configured OpenAI-compatible
/// endpoints through the native blocking transport.
fn run_ai_test(args: &[String]) -> i32 {
    if args
        .iter()
        .any(|arg| matches!(arg.as_str(), "-c" | "--config"))
    {
        return run_live_ai_test(args);
    }
    let (mut dataset, mut only, mut output) = (None::<&str>, "", None::<&str>);
    let mut fail_under = 70_i64;
    let mut replace_report = false;
    let mut it = args.iter();
    while let Some(arg) = it.next() {
        match arg.as_str() {
            "--replace-report" => replace_report = true,
            "--dataset" | "--fail-under" | "--only-cases" | "-o" | "--output" => {
                let Some(value) = it.next() else {
                    eprintln!("btfviewer ai-test: {arg} expects a value");
                    return 2;
                };
                match arg.as_str() {
                    "--dataset" => dataset = Some(value),
                    "--only-cases" => only = value,
                    "-o" | "--output" => output = Some(value),
                    _ => match value.parse::<i64>() {
                        Ok(v) if (0..=100).contains(&v) => fail_under = v,
                        _ => {
                            eprintln!("btfviewer ai-test: --fail-under expects 0..100");
                            return 2;
                        }
                    },
                }
            }
            "-c" | "--config" | "--models" | "--base-url" | "--context-mode" => {
                if it.next().is_none() {
                    eprintln!("btfviewer ai-test: {arg} expects a value");
                    return 2;
                }
                eprintln!("btfviewer ai-test: {arg} requires a live --config suite");
                return 2;
            }
            "--insecure" | "--compare-context" => {
                eprintln!("btfviewer ai-test: {arg} requires a live --config suite");
                return 2;
            }
            other => {
                eprintln!("btfviewer ai-test: unrecognized argument {other:?}");
                return 2;
            }
        }
    }
    let dataset = dataset.map(std::path::PathBuf::from).or_else(|| {
        ["tests/ai", "../tests/ai", "BTFViewer/tests/ai"]
            .iter()
            .map(std::path::PathBuf::from)
            .find(|p| p.exists())
    });
    let Some(dataset) = dataset else {
        eprintln!("error: dataset not found: tests/ai");
        return 1;
    };
    let iso = utc_now_iso();
    let run_id = format!(
        "{}-{}",
        iso.get(..10).unwrap_or("1970-01-01"),
        iso.get(11..19).unwrap_or("000000").replace(':', "")
    );
    let run = match btf_ai::benchmark::run_offline(&dataset, fail_under, only, &run_id) {
        Ok(run) => run,
        Err(e) => {
            eprintln!("error: {e}");
            return 1;
        }
    };
    print!("{}", run.report());
    if let Some(path) = output {
        let generated = format!(
            "{} {} UTC",
            iso.get(..10).unwrap_or("1970-01-01"),
            iso.get(11..16).unwrap_or("00:00")
        );
        let dataset_label = if dataset
            .to_string_lossy()
            .replace('\\', "/")
            .trim_end_matches('/')
            .ends_with("tests/ai")
        {
            "tests/ai".to_owned()
        } else {
            dataset.display().to_string()
        };
        let markdown = if !replace_report && std::path::Path::new(path).is_file() {
            match std::fs::read_to_string(path) {
                Ok(existing) if !existing.trim().is_empty() => {
                    eprintln!("[ai-test] merging this run into the existing {path} (pass --replace-report to overwrite it instead)");
                    btf_ai::benchmark::merge_offline_markdown(
                        &existing,
                        &run,
                        &generated,
                        &dataset_label,
                    )
                }
                _ => run.markdown(&generated, &dataset_label),
            }
        } else {
            run.markdown(&generated, &dataset_label)
        };
        if let Err(e) = std::fs::write(path, markdown) {
            eprintln!("error: cannot write {path}: {e}");
            return 1;
        }
        eprintln!("Wrote {path}");
    }
    if run.ok() {
        0
    } else {
        1
    }
}

fn run_live_ai_test(args: &[String]) -> i32 {
    use std::time::{Duration, Instant};

    use btf_ai::benchmark::{case_prompt, load_dataset, selected_cases};
    use btf_ai::chat::{complete, ChatMessage, ChatRequest};
    use btf_ai::live::{parse_context_modes, run_live, LiveTurn};
    use btf_ai::native::NativeTransport;
    use btf_ai::providers::{is_local_host, ProviderConfig, ProviderSettings};
    use btf_ai::retry::{with_retries, LIVE_RETRY_ATTEMPTS, LIVE_RETRY_DELAY};
    use btf_ai::suite::load_benchmark_suite;
    use btf_ai::tools::{
        allowed_tool_names, followup_messages, has_confidence_statement, tool_schemas,
    };

    let (mut config_path, mut dataset, mut models, mut only) = (None::<&str>, None::<&str>, "", "");
    let (mut base_url, mut context_mode, mut output) = ("", "", None::<&str>);
    let mut fail_under = None::<i64>;
    let (mut insecure, mut compare_context, mut replace_report) = (false, false, false);
    let mut it = args.iter();
    while let Some(arg) = it.next() {
        match arg.as_str() {
            "--insecure" => insecure = true,
            "--compare-context" => compare_context = true,
            "--replace-report" => replace_report = true,
            "-c" | "--config" | "--dataset" | "--models" | "--only-cases" | "--base-url"
            | "--context-mode" | "--fail-under" | "-o" | "--output" => {
                let Some(value) = it.next() else {
                    eprintln!("btfviewer ai-test: {arg} expects a value");
                    return 2;
                };
                match arg.as_str() {
                    "-c" | "--config" => config_path = Some(value),
                    "--dataset" => dataset = Some(value),
                    "--models" => models = value,
                    "--only-cases" => only = value,
                    "--base-url" => base_url = value,
                    "--context-mode" => context_mode = value,
                    "-o" | "--output" => output = Some(value),
                    _ => match value.parse::<i64>() {
                        Ok(value) if (0..=100).contains(&value) => fail_under = Some(value),
                        _ => {
                            eprintln!("btfviewer ai-test: --fail-under expects 0..100");
                            return 2;
                        }
                    },
                }
            }
            other => {
                eprintln!("btfviewer ai-test: unrecognized argument {other:?}");
                return 2;
            }
        }
    }
    let Some(config_path) = config_path else {
        unreachable!("the live dispatcher requires --config")
    };
    let suite = match load_benchmark_suite(std::path::Path::new(config_path)) {
        Ok(suite) => suite,
        Err(error) => {
            eprintln!("error: {error}");
            return 1;
        }
    };
    let selected_models = match suite.select_models(models, |name| std::env::var(name).ok()) {
        Ok(models) if !models.is_empty() => models,
        Ok(_) => {
            eprintln!("error: live benchmark needs at least one configured model");
            return 1;
        }
        Err(error) => {
            eprintln!("error: {error}");
            return 1;
        }
    };
    let dataset = dataset
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|| suite.dataset.clone());
    let cases = match load_dataset(&dataset).and_then(|cases| selected_cases(cases, only)) {
        Ok(cases) => cases,
        Err(error) => {
            eprintln!("error: {error}");
            return 1;
        }
    };
    let fail_under = fail_under.unwrap_or(suite.fail_under);
    let modes = parse_context_modes(context_mode, compare_context);
    let mut configurations = Vec::new();
    for model in selected_models {
        let endpoint_url = if base_url.trim().is_empty() {
            model.endpoint.base_url.clone()
        } else {
            base_url.to_owned()
        };
        let local = is_local_host(&endpoint_url);
        let settings = ProviderSettings {
            preset_id: if model.endpoint.preset_id.is_empty() {
                if local { "ollama" } else { "custom" }.to_owned()
            } else {
                model.endpoint.preset_id.clone()
            },
            base_url: endpoint_url,
            model: model.id.clone(),
            api_key: model.endpoint.api_key.clone(),
            api_key_env: model.endpoint.api_key_env.clone(),
            auth_mode: if local { "none" } else { "api_key" }.to_owned(),
            tls_verify: Some(if insecure {
                false
            } else {
                model.endpoint.tls_verify
            }),
        };
        let config = ProviderConfig::resolve(&settings, |name| std::env::var(name).ok());
        if let Err(error) = config.validate_for_request() {
            eprintln!("error: {}: {error}", model.id);
            return 1;
        }
        let timeout = Duration::from_secs_f64(if model.endpoint.timeout_s > 0.0 {
            model.endpoint.timeout_s
        } else {
            180.0
        });
        eprintln!(
            "[ai-test] {}  model={}  tls_verify={}",
            config.base_url, config.model, config.tls_verify
        );
        configurations.push((model.id, config, timeout));
    }
    let model_ids = configurations
        .iter()
        .map(|(id, _, _)| id.clone())
        .collect::<Vec<_>>();
    let iso = utc_now_iso();
    let run_id = format!(
        "{}-{}",
        iso.get(..10).unwrap_or("1970-01-01"),
        iso.get(11..19).unwrap_or("000000").replace(':', "")
    );
    let transport = NativeTransport;
    let live = run_live(
        &cases,
        &model_ids,
        &modes,
        fail_under,
        &run_id,
        |model, case, mode| {
            let (_, config, timeout) = configurations
                .iter()
                .find(|(id, _, _)| id == model)
                .expect("selected model has a configuration");
            let case_id = case
                .get("id")
                .and_then(JsonValue::as_str)
                .unwrap_or("?");
            eprintln!("[ai-test] {model}  {case_id}  {} …", mode.label());
            let (question, evidence) = case_prompt(case);
            let allowed_tools = allowed_tool_names(case);
            let request = ChatRequest {
                messages: vec![
                    ChatMessage::new(
                        "system",
                        "You are BTFViewer's trace investigation assistant. Use only the supplied evidence and do not invent facts.",
                    ),
                    ChatMessage::new("user", format!("{evidence}\n\nQuestion: {question}")),
                ],
                tools: tool_schemas(&allowed_tools),
                max_tokens: Some(match mode {
                    btf_ai::live::ContextMode::Compact => 1200,
                    btf_ai::live::ContextMode::Balanced => 2000,
                    btf_ai::live::ContextMode::Full => 3200,
                }),
            };
            let started = Instant::now();
            match with_retries(
                LIVE_RETRY_ATTEMPTS,
                LIVE_RETRY_DELAY,
                std::thread::sleep,
                || complete(config, &request, *timeout, &transport),
            ) {
                Ok((mut response, attempt)) => {
                    if attempt > 1 {
                        eprintln!(
                            "[ai-test] recovered after retry {attempt}/{LIVE_RETRY_ATTEMPTS}"
                        );
                    }
                    let mut tools = response
                        .tool_calls
                        .iter()
                        .map(|call| call.name.clone())
                        .collect::<Vec<_>>();
                    if !response.tool_calls.is_empty()
                        && !has_confidence_statement(&response.content)
                    {
                        let followup = ChatRequest {
                            messages: followup_messages(
                                &request.messages,
                                &response.content,
                                &response.tool_calls,
                                case,
                            ),
                            tools: Vec::new(),
                            max_tokens: request.max_tokens,
                        };
                        match with_retries(
                            LIVE_RETRY_ATTEMPTS,
                            LIVE_RETRY_DELAY,
                            std::thread::sleep,
                            || complete(config, &followup, *timeout, &transport),
                        ) {
                            Ok((final_response, final_attempt)) => {
                                if final_attempt > 1 {
                                    eprintln!(
                                        "[ai-test] tool follow-up recovered after retry {final_attempt}/{LIVE_RETRY_ATTEMPTS}"
                                    );
                                }
                                tools.extend(
                                    final_response
                                        .tool_calls
                                        .iter()
                                        .map(|call| call.name.clone()),
                                );
                                response.usage.prompt_tokens +=
                                    final_response.usage.prompt_tokens;
                                response.usage.completion_tokens +=
                                    final_response.usage.completion_tokens;
                                response.usage.total_tokens += final_response.usage.total_tokens;
                                if !final_response.content.trim().is_empty() {
                                    response.content = final_response.content;
                                }
                            }
                            Err(error) => {
                                eprintln!(
                                    "[ai-test] {model}  {case_id}  {}  tool follow-up error: {error}",
                                    mode.label()
                                );
                                return LiveTurn {
                                    content: response.content,
                                    tools,
                                    usage: response.usage,
                                    elapsed_s: started.elapsed().as_secs_f64(),
                                    error: error.to_string(),
                                };
                            }
                        }
                    }
                    LiveTurn {
                        content: response.content,
                        tools,
                        usage: response.usage,
                        elapsed_s: started.elapsed().as_secs_f64(),
                        error: String::new(),
                    }
                }
                Err(error) => {
                    eprintln!(
                        "[ai-test] {model}  {case_id}  {}  error: {error}",
                        mode.label()
                    );
                    LiveTurn {
                        elapsed_s: started.elapsed().as_secs_f64(),
                        error: error.to_string(),
                        ..LiveTurn::default()
                    }
                }
            }
        },
    )
    .expect("validated live benchmark inputs");
    print!("{}", live.report());
    let output =
        output.or_else(|| (!suite.output.trim().is_empty()).then_some(suite.output.as_str()));
    if let Some(path) = output {
        let generated = format!(
            "{} {} UTC",
            iso.get(..10).unwrap_or("1970-01-01"),
            iso.get(11..16).unwrap_or("00:00")
        );
        let dataset_label = dataset.display().to_string();
        let markdown = if !replace_report && std::path::Path::new(path).is_file() {
            match std::fs::read_to_string(path) {
                Ok(existing) if !existing.trim().is_empty() => {
                    eprintln!("[ai-test] merging this run into the existing {path} (pass --replace-report to overwrite it instead)");
                    btf_ai::live::merge_live_markdown(&existing, &live, &generated, &dataset_label)
                }
                _ => live.markdown(&generated, &dataset_label),
            }
        } else {
            live.markdown(&generated, &dataset_label)
        };
        if let Err(error) = std::fs::write(path, markdown) {
            eprintln!("error: cannot write {path}: {error}");
            return 1;
        }
        eprintln!("Wrote {path}");
    }
    if fail_under > 0 {
        if live.ok() {
            0
        } else {
            1
        }
    } else if live
        .blocks
        .iter()
        .flat_map(|block| &block.rows)
        .any(|row| !row.error.is_empty())
    {
        1
    } else {
        0
    }
}

/// `compare <baseline> <candidate> [-o PATH] [--format text|html|json]
/// [--name-a N] [--name-b N]` — Trace Compare. Without `-o` it prints the
/// text report. Δ = Baseline A − Candidate B, as documented.
fn run_compare(args: &[String]) -> i32 {
    let (mut traces, mut output, mut format) = (Vec::<&str>::new(), None::<&str>, None::<&str>);
    let (mut name_a, mut name_b) = (None::<&str>, None::<&str>);
    let (mut lo, mut hi) = ([None::<i64>; 2], [None::<i64>; 2]);
    let mut it = args.iter();
    while let Some(arg) = it.next() {
        let mut value = |flag: &str| match it.next() {
            Some(v) => Ok(v.as_str()),
            None => {
                eprintln!("btfviewer compare: {flag} expects a value");
                Err(2)
            }
        };
        match arg.as_str() {
            "-o" | "--output" => match value(arg) {
                Ok(v) => output = Some(v),
                Err(c) => return c,
            },
            "--format" => match value(arg) {
                Ok(v) => format = Some(v),
                Err(c) => return c,
            },
            "--name-a" => match value(arg) {
                Ok(v) => name_a = Some(v),
                Err(c) => return c,
            },
            "--name-b" => match value(arg) {
                Ok(v) => name_b = Some(v),
                Err(c) => return c,
            },
            "--lo" | "--hi" | "--lo-a" | "--hi-a" | "--lo-b" | "--hi-b" => {
                let v = match value(arg) {
                    Ok(v) => v.to_string(),
                    Err(c) => return c,
                };
                let n = match parse_int_arg("compare", arg, Some(&v)) {
                    Ok(n) => n,
                    Err(c) => return c,
                };
                // Plain --lo/--hi set both sides; the -a/-b forms override one.
                let sides: &[usize] = match arg.as_str() {
                    "--lo" | "--hi" => &[0, 1],
                    "--lo-a" | "--hi-a" => &[0],
                    _ => &[1],
                };
                let bounds = if arg.starts_with("--lo") {
                    &mut lo
                } else {
                    &mut hi
                };
                for &i in sides {
                    bounds[i] = Some(n);
                }
            }
            other if !other.starts_with('-') => traces.push(other),
            other => {
                eprintln!("btfviewer compare: unrecognized argument {other:?}");
                return 2;
            }
        }
    }
    let [baseline, candidate] = traces.as_slice() else {
        eprintln!(
            "btfviewer compare: usage: compare <baseline.btf> <candidate.btf> [-o PATH] [--format text|html|json]"
        );
        return 2;
    };
    let low = output.map(str::to_lowercase).unwrap_or_default();
    let format = format.map(str::to_string).unwrap_or_else(|| {
        if low.ends_with(".json") {
            "json"
        } else if output.is_some() {
            // `.html`/`.htm` or no extension: V1's default is html.
            "html"
        } else {
            "text"
        }
        .to_string()
    });
    if !matches!(format.as_str(), "text" | "html" | "json") {
        eprintln!(
            "btfviewer compare: --format {format} is not implemented (text, html, json; csv is not ported yet)"
        );
        return 2;
    }
    let mut scopes = [Scope::Full; 2];
    for i in 0..2 {
        scopes[i] = match (lo[i], hi[i]) {
            (None, None) => Scope::Full,
            (Some(l), Some(h)) if h > l => Scope::Range { lo: l, hi: h },
            (Some(_), Some(_)) => {
                eprintln!("error: --hi must be greater than --lo");
                return 1;
            }
            _ => {
                eprintln!("error: --lo and --hi must be given together");
                return 1;
            }
        };
    }
    let load = |p: &str, scope: Scope| -> Result<(Trace, String), String> {
        let abs = absolute(p);
        if !std::path::Path::new(abs.split("::").next().unwrap_or(&abs)).is_file() {
            return Err(format!("trace file not found: {abs}"));
        }
        let trace = Trace::from_path_scoped(std::path::Path::new(&abs), scope)
            .map_err(|e| format!("failed to parse trace {p}: {e}"))?;
        let name = std::path::Path::new(&abs)
            .file_name()
            .map_or(abs.clone(), |n| n.to_string_lossy().into_owned());
        Ok((trace, name))
    };
    let ((a, file_a), (b, file_b)) = match (load(baseline, scopes[0]), load(candidate, scopes[1])) {
        (Ok(a), Ok(b)) => (a, b),
        (Err(e), _) | (_, Err(e)) => {
            eprintln!("error: {e}");
            return 1;
        }
    };
    let comparison = btf_analysis::compare::compare_traces(
        &a,
        &b,
        name_a.unwrap_or(&file_a),
        name_b.unwrap_or(&file_b),
    );
    let generator = format!("BTFViewer {}", env!("CARGO_PKG_VERSION"));
    let now = utc_now_iso();
    let body = match format.as_str() {
        "json" => format!(
            "{}\n",
            btf_report::compare::compare_json(&comparison, &generator, &now).to_pretty_string()
        ),
        "html" => btf_report::compare::compare_html(&comparison, &generator, &now),
        _ => btf_report::compare::compare_text(&comparison),
    };
    match output {
        None => print!("{body}"),
        Some(out) => {
            // V1's path rule: append the extension when it is missing.
            let ext = if format == "json" { ".json" } else { ".html" };
            let path = if low.ends_with(ext) || (format == "html" && low.ends_with(".htm")) {
                out.to_string()
            } else {
                format!("{out}{ext}")
            };
            if format == "text" {
                eprintln!("btfviewer compare: --format text writes to stdout; ignoring -o");
                print!("{body}");
                return 0;
            }
            if let Err(e) = std::fs::write(&path, body) {
                eprintln!("error: {e}");
                return 1;
            }
            println!("{path}");
        }
    }
    0
}

/// `verify <trace> --rules rules.json [--strict] [--json] [--list-metrics]`
/// — the CI gate (V1 `_cli_verify_run`). Exit 0 pass, 1 a limit failed, 2
/// bad input or insufficient data, 3 internal error.
fn run_verify(args: &[String]) -> i32 {
    let (args, scope) = match take_scope("verify", args) {
        Ok(v) => v,
        Err(code) => return code,
    };
    let args = args.as_slice();
    use btf_report::verify::{
        parse_rules, run_verification, supported_metrics, Subject, EXIT_INPUT,
    };
    let (mut path, mut rules_path) = (None::<&str>, None::<&str>);
    let (mut strict, mut json, mut list) = (false, false, false);
    let mut it = args.iter();
    while let Some(arg) = it.next() {
        match arg.as_str() {
            "--strict" => strict = true,
            "--json" => json = true,
            "--list-metrics" => list = true,
            "--rules" => match it.next() {
                Some(v) => rules_path = Some(v),
                None => {
                    eprintln!("btfviewer verify: --rules expects a value");
                    return EXIT_INPUT;
                }
            },
            other if path.is_none() && !other.starts_with('-') => path = Some(other),
            other => {
                eprintln!("btfviewer verify: unrecognized argument {other:?}");
                return EXIT_INPUT;
            }
        }
    }
    if list {
        for m in supported_metrics() {
            println!("{m}");
        }
        return 0;
    }
    let (Some(path), Some(rules_path)) = (path, rules_path) else {
        eprintln!(
            "btfviewer verify: usage: verify <trace.btf> --rules rules.json [--strict] [--json]"
        );
        return EXIT_INPUT;
    };
    let rules = match std::fs::read_to_string(absolute(rules_path))
        .map_err(|e| format!("cannot read rule file: {e}"))
        .and_then(|t| parse_rules(&t))
    {
        Ok(r) => r,
        Err(e) => {
            eprintln!("error: {e}");
            return EXIT_INPUT;
        }
    };
    let abs = absolute(path);
    if !std::path::Path::new(&abs).is_file() {
        eprintln!("error: trace file not found: {abs}");
        return EXIT_INPUT;
    }
    let trace = match Trace::from_path_scoped(std::path::Path::new(&abs), scope) {
        Ok(trace) => trace,
        Err(e) => {
            eprintln!("error: failed to parse trace: {e}");
            return EXIT_INPUT;
        }
    };
    let snapshot = btf_report::json::report::trace_summary_json(&trace);
    let health = btf_analysis::health::trace_health(&trace).status;
    let result = run_verification(
        &Subject {
            snapshot: &snapshot,
            health: Some(health),
        },
        &rules,
        strict,
    );
    if json {
        println!("{}", result.to_json().to_pretty_string());
    } else {
        let title = std::path::Path::new(&abs)
            .file_name()
            .map_or(abs.clone(), |n| n.to_string_lossy().into_owned());
        print!("{}", result.to_text(&title));
    }
    result.exit_code
}

/// `health <trace> [--json]`: structural trace health (V1's
/// `trace_health.build_trace_health_result`, whole-trace scope).
fn run_health(args: &[String]) -> i32 {
    let (args, scope) = match take_scope("health", args) {
        Ok(v) => v,
        Err(code) => return code,
    };
    let args = args.as_slice();
    let mut path: Option<&str> = None;
    let mut json = false;
    for arg in args {
        match arg.as_str() {
            "--json" => json = true,
            other if path.is_none() && !other.starts_with('-') => path = Some(other),
            other => {
                eprintln!("btfviewer health: unrecognized argument {other:?}");
                return 2;
            }
        }
    }
    let Some(path) = path else {
        eprintln!("btfviewer health: usage: health <trace.btf> [--json]");
        return 2;
    };
    let trace = match Trace::from_path_scoped(std::path::Path::new(&absolute(path)), scope) {
        Ok(trace) => trace,
        Err(err) => {
            eprintln!("error: failed to parse trace: {err}");
            return 1;
        }
    };
    let health = btf_analysis::health::trace_health(&trace);
    if json {
        println!(
            "{}",
            btf_report::json::report::trace_health_json(&health).to_pretty_string()
        );
    } else {
        println!("{}", health.summary());
        for c in &health.checks {
            println!("  [{}] {}: {}", c.severity.token(), c.id, c.summary);
        }
        if !health.metric_limitations.is_empty() {
            println!(
                "  Limited metrics: {}",
                health.metric_limitations.join(", ")
            );
        }
    }
    0
}

/// The commands this build implements (V1's remaining ones are listed in
/// `PROGRESS.md`).
fn help_text() -> String {
    format!(
        "BTFViewer {}\n\n\
Usage:\n  btfviewer [TRACE]              open the GUI (optionally on a trace)\n  btfviewer <command> [args]     run a headless command\n\n\
Commands:\n  info <trace> [--json]                    quick trace summary\n  findings <trace> [--json]                rule-based findings\n  migrations <trace> -o out.csv            core-migrations table\n  report <trace> -o PATH [--format html|csv|json|both|all]\n                                           statistics report\n  stats <trace> --json                     all Statistics sections\n  analyze <trace> --baseline PATH [--fail-on-regression]\n                                           CI regression gate\n  ai-test [--dataset PATH] [-c suite.xml] [--fail-under N]\n                                           offline or live AI evidence benchmark\n  slice <trace> --lo T --hi T -o PATH      export a time range as .btf\n  perfetto <trace> -o PATH [--lo T --hi T] Chrome/Perfetto trace JSON\n  snapshot <trace> -o img.png --view timeline\n                                           render the timeline to PNG\n  health <trace> [--json]                  structural trace health\n  workspace <file.btfw> [--extract DIR] [--report OUT.html] [--json]\n                                           inspect / extract a portable workspace\n  investigation <file.json> [--trace T] [--format text|json|html] [-o PATH]\n                                           read/repair/export an investigation\n  compare <baseline> <candidate> [-o PATH] [--format text|html|json]\n                                           Δ = Baseline A − Candidate B\n  verify <trace> --rules rules.json [--strict] [--json]\n                                           CI gate (exit 0 pass, 1 fail, 2 input)\n  version                                  version and data-format schemas\n\n\
A TRACE may be .btf, .btf.gz, .btf.bz2, or archive.zip[::member.btf].\n",
        env!("CARGO_PKG_VERSION")
    )
}

fn print_version() {
    println!("btfviewer {}", env!("CARGO_PKG_VERSION"));
    for (what, id) in crate::resources::schema_versions() {
        println!("  {what}: {id}");
    }
}

/// Removes `--lo T` / `--hi T` from `args` and returns the [`Scope`] they
/// describe (TODO §10: the same window semantics for every command). Both or
/// neither, and `hi > lo` (V1's messages; exit 1). A flag without a valid
/// integer is a usage error (exit 2).
fn take_scope(cmd: &str, args: &[String]) -> Result<(Vec<String>, Scope), i32> {
    let (mut lo, mut hi) = (None::<i64>, None::<i64>);
    let mut rest = Vec::with_capacity(args.len());
    let mut it = args.iter();
    while let Some(a) = it.next() {
        match a.as_str() {
            "--lo" => lo = Some(parse_int_arg(cmd, "--lo", it.next())?),
            "--hi" => hi = Some(parse_int_arg(cmd, "--hi", it.next())?),
            _ => rest.push(a.clone()),
        }
    }
    let scope = match (lo, hi) {
        (None, None) => Scope::Full,
        (Some(l), Some(h)) if h > l => Scope::Range { lo: l, hi: h },
        (Some(_), Some(_)) => {
            eprintln!("error: --hi must be greater than --lo");
            return Err(1);
        }
        _ => {
            eprintln!("error: --lo and --hi must be given together");
            return Err(1);
        }
    };
    Ok((rest, scope))
}

/// Whole-trace facts `info` reports — port of `_trace_info_payload`'s
/// shape, restricted (like the rest of this crate) to what [`Trace`] and
/// `btf-analysis` actually cover. `--lo`/`--hi` scoping is not built yet
/// (the "Canonical Scope and Filters" design question `findings` also
/// defers — see `PROGRESS.md`), so this always describes the full trace;
/// (`--lo/--hi` scoping is applied when the trace is built; see
/// `Trace::from_text_scoped`.)
struct InfoPayload {
    scope: Scope,
    path: String,
    meta: Vec<(String, String)>,
    time_scale: String,
    time_min: i64,
    time_max: i64,
    span_ns: i64,
    cores: Vec<String>,
    tasks: usize,
    segments: usize,
    sti_events: usize,
    context_switches: usize,
    gap_avg_ns: i64,
    gap_max_ns: i64,
    migrations: usize,
    migrated_tasks: usize,
    has_priority: bool,
    has_sync_objects: bool,
    has_intervals: bool,
    has_tags: bool,
    tick: TickHealthReport,
}

fn build_info_payload(path: &str, trace: &Trace) -> InfoPayload {
    let (gap_avg_ns, gap_max_ns) =
        btf_core::parser::scheduling::gap_avg_max_ns(&trace.core_gaps_ns);
    InfoPayload {
        scope: trace.scope,
        path: path.to_string(),
        meta: trace
            .meta
            .fields
            .iter()
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect(),
        time_scale: trace.meta.time_scale().to_string(),
        time_min: trace.time_min,
        time_max: trace.time_max,
        span_ns: trace.time_max - trace.time_min,
        cores: trace.core_names.clone(),
        tasks: trace.tasks.len(),
        segments: trace.segments.len(),
        sti_events: trace.sti_event_count,
        context_switches: trace.context_switches,
        gap_avg_ns,
        gap_max_ns,
        migrations: trace.migrations.len(),
        migrated_tasks: trace.migrated_task_keys().len(),
        has_priority: trace.has_priority_instrumentation,
        has_sync_objects: trace.has_sync_object_instrumentation,
        has_intervals: !trace.sti.interval_ids.is_empty(),
        has_tags: !trace.sti.tag_channels.is_empty(),
        tick: tick_health_report(trace),
    }
}

/// `btfviewer info <trace.btf> [--json]` — a quick trace summary. Port of
/// V1's `info` subcommand (`_cli_info_run`), both its plain-text and
/// `--json` output paths, restricted to the fields [`Trace`] and
/// `btf-analysis` actually cover:
///
/// - **Included**: file path, span, core list, tasks/segments/STI-event/
///   context-switch/core-gap/migration counts, priority/sync/intervals/
///   tags instrumentation flags, and TICK health (mode, tick count, CV) —
///   this is genuinely everything V1's own text line prints, plus the
///   `tags` flag that only V1's JSON payload (not its text line) carries,
///   both confirmed against a live `builds/btf_viewer.py info` /
///   `info --json` run on the golden fixture.
/// - **`--json`**: matches `_trace_info_payload`'s field names and
///   `json.dumps(..., indent=2, sort_keys=True)` formatting exactly,
///   byte-for-byte (golden-tested against `trace_model.json`); `file` is
///   the absolute path, like V1's `os.path.abspath` (without its `..`
///   normalisation), and `scope` is always `null`.
/// - **Not included**: `--lo`/`--hi` range scoping — refused with a clear
///   error rather than silently producing whole-trace output under a
///   flag that looks like it should scope it.
///
/// Transparently reads `.btf.gz`/`.gz` input too (via
/// `btf_core::format::source::load_source`'s magic-byte sniff, matching
/// V1's own `_sniff_compression`) — `.bz2`/`.zip`/`.btfw` containers
/// aren't implemented yet and will fail to decode as UTF-8 text instead
/// of naming the real problem.
fn run_info(args: &[String]) -> i32 {
    let (args, scope) = match take_scope("info", args) {
        Ok(v) => v,
        Err(code) => return code,
    };
    let args = args.as_slice();
    let mut path: Option<&str> = None;
    let mut json = false;
    for arg in args {
        match arg.as_str() {
            "--json" => json = true,
            other if path.is_none() => path = Some(other),
            other => {
                eprintln!("btfviewer info: unrecognized argument {other:?}");
                return 2;
            }
        }
    }
    let Some(path) = path else {
        eprintln!("btfviewer info: missing <trace.btf> argument");
        return 2;
    };
    let trace = match Trace::from_path_scoped(std::path::Path::new(path), scope) {
        Ok(trace) => trace,
        Err(err) => {
            eprintln!("btfviewer info: failed to read {path:?}: {err}");
            return 1;
        }
    };

    let abs = absolute(path);
    let payload = build_info_payload(&abs, &trace);
    if json {
        println!("{}", info_payload_to_json(&payload).to_pretty_string());
    } else {
        print_info_text(&payload);
    }
    0
}

/// `btfviewer migrations <trace.btf> [-o PATH]` — the "Core Migrations"
/// table as CSV. Port of V1's `_cli_migrations_run`: writes to stdout by
/// default (`-o -` / `-o ""` too); otherwise writes the file with a UTF-8
/// BOM (V1 opens it as `utf-8-sig`, so Excel reads the `µ`/`·` cells
/// correctly) and prints the output path. `--lo`/`--hi` are refused, same
/// as `info` — see [`run_info`].
fn run_migrations(args: &[String]) -> i32 {
    let (args, scope) = match take_scope("migrations", args) {
        Ok(v) => v,
        Err(code) => return code,
    };
    let args = args.as_slice();
    let mut path: Option<&str> = None;
    let mut output = "-".to_string();
    let mut it = args.iter();
    while let Some(arg) = it.next() {
        match arg.as_str() {
            "-o" | "--output" => match it.next() {
                Some(value) => output = value.clone(),
                None => {
                    eprintln!("btfviewer migrations: {arg} expects a PATH argument");
                    return 2;
                }
            },
            other if other.starts_with("--output=") => {
                output = other["--output=".len()..].to_string();
            }
            other if path.is_none() => path = Some(other),
            other => {
                eprintln!("btfviewer migrations: unrecognized argument {other:?}");
                return 2;
            }
        }
    }
    let Some(path) = path else {
        eprintln!("btfviewer migrations: missing <trace.btf> argument");
        return 2;
    };
    let trace = match Trace::from_path_scoped(std::path::Path::new(path), scope) {
        Ok(trace) => trace,
        Err(err) => {
            eprintln!("btfviewer migrations: failed to read {path:?}: {err}");
            return 1;
        }
    };

    let csv = migrations_csv(&trace);
    if output == "-" || output.is_empty() {
        print!("{csv}");
        return 0;
    }
    if let Err(err) = std::fs::write(&output, format!("\u{feff}{csv}")) {
        eprintln!("error: {err}");
        return 1;
    }
    println!("{output}");
    0
}

/// `btfviewer findings <trace.btf> [--json]` — the Findings rule set run
/// headlessly. A V2 addition (the TODO's §22 "Potential V2 commands"), not
/// a V1 port: V1 only exposes these inside `report --format json`'s
/// `findings` list, whose per-finding shape `--json` reproduces exactly
/// (see [`finding_to_json`] for the extra V2 keys). Runs with no
/// deadline/CPU budgets configured — V1's own defaults — since there's no
/// settings layer to read them from yet. `--lo`/`--hi` are refused, same
/// as `info`.
fn run_findings(args: &[String]) -> i32 {
    let (args, scope) = match take_scope("findings", args) {
        Ok(v) => v,
        Err(code) => return code,
    };
    let args = args.as_slice();
    let mut path: Option<&str> = None;
    let mut json = false;
    for arg in args {
        match arg.as_str() {
            "--json" => json = true,
            other if path.is_none() => path = Some(other),
            other => {
                eprintln!("btfviewer findings: unrecognized argument {other:?}");
                return 2;
            }
        }
    }
    let Some(path) = path else {
        eprintln!("btfviewer findings: missing <trace.btf> argument");
        return 2;
    };
    let trace = match Trace::from_path_scoped(std::path::Path::new(path), scope) {
        Ok(trace) => trace,
        Err(err) => {
            eprintln!("btfviewer findings: failed to read {path:?}: {err}");
            return 1;
        }
    };

    let findings = analysis_findings(&trace, &DeadlineBudgetAnalysis::default());
    if json {
        let payload = JsonValue::Object(vec![
            (
                "schema".to_string(),
                JsonValue::Str(FINDINGS_JSON_SCHEMA.to_string()),
            ),
            ("trace_file".to_string(), JsonValue::Str(path.to_string())),
            (
                "scope".to_string(),
                btf_report::json::report::scope_json(trace.scope),
            ),
            (
                "findings".to_string(),
                JsonValue::Array(findings.iter().map(finding_to_json).collect()),
            ),
        ]);
        println!("{}", payload.to_pretty_string());
    } else {
        print!("{}", findings_text(&findings));
    }
    0
}

/// Port of V1's `_format_analysis_findings_text` (the Analysis Findings
/// dialog's plain-text export), unscoped and without triage state.
fn findings_text(findings: &[btf_analysis::findings::Finding]) -> String {
    let mut lines = vec![
        "Analysis Findings".to_string(),
        String::new(),
        "Heuristic summary of load balance, WCET, blocking, thrashing, deadlines, tick \
         health, and sync."
            .to_string(),
        String::new(),
    ];
    if findings.is_empty() {
        lines.push(btf_analysis::findings::NO_FINDINGS_UNDER_RULES.to_string());
    }
    for (i, finding) in findings.iter().enumerate() {
        lines.push(format!(
            "{}. [{}] id={} {}",
            i + 1,
            severity_str(finding.severity).to_uppercase(),
            finding.rule_id,
            finding.title
        ));
        lines.push(format!("   {}", finding.observation));
        for ev in &finding.evidence_refs {
            lines.push(format!("   evidence: {} jump:{}", ev.label, ev.time_ns));
        }
        lines.push(String::new());
    }
    format!("{}\n", lines.join("\n").trim_end())
}

/// Schema tag for `findings --json` — V2-owned, versioned independently of
/// V1's `btf-viewer-stats/2` report schema it borrows the entry shape from.
const FINDINGS_JSON_SCHEMA: &str = "btfviewer-findings/1";

/// `stats <trace> --json [--lo T --hi T]` — all common Statistics sections,
/// including display cells, raw numeric values, evidence quality and stable
/// task/core targets. This V2 schema is fuller than the compact V1-compatible
/// `report --format json` snapshot.
fn run_stats(args: &[String]) -> i32 {
    let (args, scope) = match take_scope("stats", args) {
        Ok(v) => v,
        Err(code) => return code,
    };
    let (mut path, mut json) = (None::<&str>, false);
    for arg in &args {
        match arg.as_str() {
            "--json" => json = true,
            other if path.is_none() && !other.starts_with('-') => path = Some(other),
            other => {
                eprintln!("btfviewer stats: unrecognized argument {other:?}");
                return 2;
            }
        }
    }
    let Some(path) = path else {
        eprintln!("btfviewer stats: usage: stats <trace.btf> --json [--lo T --hi T]");
        return 2;
    };
    if !json {
        eprintln!("btfviewer stats: --json is required");
        return 2;
    }
    let abs = absolute(path);
    let trace = match Trace::from_path_scoped(std::path::Path::new(&abs), scope) {
        Ok(trace) => trace,
        Err(err) => {
            eprintln!("error: failed to parse trace: {err}");
            return 1;
        }
    };
    let name = abs
        .rsplit("::")
        .next()
        .and_then(|p| std::path::Path::new(p).file_name())
        .map_or(abs.as_str(), |n| n.to_str().unwrap_or(abs.as_str()));
    println!(
        "{}",
        btf_report::json::report::stats_sections_json(&trace, name).to_pretty_string()
    );
    0
}

/// `btfviewer report <trace.btf> -o PATH [--format html|csv|json|both|all]`
/// — port of `_cli_report_run`. Output
/// naming follows `_cli_export_output_paths`: the format is taken from
/// `--format`, else from the `-o` extension (default `html`), and the
/// matching extension is appended when missing.
fn run_report(args: &[String]) -> i32 {
    let (args, scope) = match take_scope("report", args) {
        Ok(v) => v,
        Err(code) => return code,
    };
    let args = args.as_slice();
    let mut path: Option<&str> = None;
    let mut output: Option<String> = None;
    let mut format: Option<String> = None;
    let mut save_workspace: Option<String> = None;
    let mut investigation_path: Option<String> = None;
    let mut embed_trace = true;
    let mut it = args.iter();
    while let Some(arg) = it.next() {
        match arg.as_str() {
            "--no-embed-trace" => embed_trace = false,
            "--save-workspace" | "--investigation" => {
                let Some(value) = it.next() else {
                    eprintln!("btfviewer report: {arg} expects a value");
                    return 2;
                };
                if arg == "--save-workspace" {
                    save_workspace = Some(value.clone());
                } else {
                    investigation_path = Some(value.clone());
                }
            }
            "-o" | "--output" | "--format" => {
                let Some(value) = it.next() else {
                    eprintln!("btfviewer report: {arg} expects a value");
                    return 2;
                };
                if arg == "--format" {
                    format = Some(value.clone());
                } else {
                    output = Some(value.clone());
                }
            }
            other if path.is_none() => path = Some(other),
            other => {
                eprintln!("btfviewer report: unrecognized argument {other:?}");
                return 2;
            }
        }
    }
    let (Some(path), Some(output)) = (path, output) else {
        eprintln!("btfviewer report: usage: report <trace.btf> -o PATH [--format html|csv|json|both|all] [--save-workspace W.btfw [--no-embed-trace]] [--investigation FILE]");
        return 2;
    };
    let low = output.to_lowercase();
    let format = format.unwrap_or_else(|| {
        if low.ends_with(".csv") {
            "csv"
        } else if low.ends_with(".json") {
            "json"
        } else {
            "html"
        }
        .to_string()
    });
    if !matches!(format.as_str(), "html" | "csv" | "json" | "both" | "all") {
        eprintln!("btfviewer report: unknown --format {format:?} (html, csv, json, both, all)");
        return 2;
    }
    // V1 `_cli_export_output_paths`: multi-format exports strip a recognized
    // extension and use the remaining path as their common stem.
    let stem = if matches!(format.as_str(), "both" | "all") {
        [".html", ".htm", ".csv", ".json"]
            .iter()
            .find_map(|ext| low.strip_suffix(ext).map(|s| output[..s.len()].to_string()))
            .unwrap_or_else(|| output.clone())
    } else {
        output.clone()
    };
    let one_path = |ext: &str| {
        if low.ends_with(ext) || (ext == ".html" && low.ends_with(".htm")) {
            output.clone()
        } else {
            format!("{output}{ext}")
        }
    };
    if !std::path::Path::new(path).is_file() {
        eprintln!("error: trace file not found: {path}");
        return 1;
    }
    let trace = match Trace::from_path_scoped(std::path::Path::new(path), scope) {
        Ok(trace) => trace,
        Err(err) => {
            eprintln!("error: failed to parse trace: {err}");
            return 1;
        }
    };
    let trace_file = std::path::Path::new(path)
        .file_name()
        .map_or_else(|| path.to_string(), |n| n.to_string_lossy().into_owned());
    let payload = stats_report_json(
        &trace,
        &trace_file,
        &format!("BTFViewer {}", env!("CARGO_PKG_VERSION")),
        &utc_now_iso(),
    );
    let html = btf_report::html::stats_report_html(&payload);
    let outputs: Vec<(String, Vec<u8>)> = match format.as_str() {
        "html" => vec![(one_path(".html"), html.clone().into_bytes())],
        "csv" => vec![(one_path(".csv"), statistics_csv(&trace, &trace_file))],
        "json" => vec![(
            one_path(".json"),
            format!("{}\n", payload.to_pretty_string()).into_bytes(),
        )],
        "both" => vec![
            (format!("{stem}.html"), html.clone().into_bytes()),
            (format!("{stem}.csv"), statistics_csv(&trace, &trace_file)),
        ],
        "all" => vec![
            (format!("{stem}.html"), html.clone().into_bytes()),
            (format!("{stem}.csv"), statistics_csv(&trace, &trace_file)),
            (
                format!("{stem}.json"),
                format!("{}\n", payload.to_pretty_string()).into_bytes(),
            ),
        ],
        _ => unreachable!(),
    };
    for (out_path, body) in &outputs {
        if let Err(err) = std::fs::write(out_path, body) {
            eprintln!("error: {err}");
            return 1;
        }
        println!("{out_path}");
    }
    if let Some(ws_path) = save_workspace {
        let abs = absolute(path);
        let raw = match std::fs::read(&abs) {
            Ok(b) => b,
            Err(e) => {
                eprintln!("error: cannot read trace for workspace: {e}");
                return 1;
            }
        };
        let investigation = match investigation_path {
            None => None,
            Some(p) => match std::fs::read_to_string(&p) {
                Ok(t) => Some(btf_report::investigation::load_investigation_text(&t)),
                Err(e) => {
                    eprintln!("error: cannot read investigation: {e}");
                    return 1;
                }
            },
        };
        match write_cli_workspace(
            &ws_path,
            &abs,
            &trace,
            &raw,
            embed_trace,
            investigation,
            html,
        ) {
            Ok(()) => println!("{ws_path}"),
            Err(e) => {
                eprintln!("error: cannot write workspace: {e}");
                return 1;
            }
        }
    }
    0
}

/// Saves the workspace `report --save-workspace` writes (V1 `_cli_report_run`):
/// the trace (embedded as-is, or referenced by path), trace health, the
/// investigation findings, the investigation, and the HTML report. V1 only
/// attaches the report when HTML was requested; V2 always does, since it is
/// free here.
fn write_cli_workspace(
    ws_path: &str,
    trace_path: &str,
    trace: &Trace,
    raw: &[u8],
    embed: bool,
    investigation: Option<btf_analysis::investigation::Investigation>,
    report_html: String,
) -> Result<(), String> {
    use btf_report::workspace::{save_workspace, SaveParts};
    let findings = analysis_findings(trace, &DeadlineBudgetAnalysis::default());
    let health = btf_analysis::health::trace_health(trace);
    let name = std::path::Path::new(trace_path)
        .file_name()
        .map_or(trace_path.to_string(), |n| n.to_string_lossy().into_owned());
    // Keep the member's extension honest: a gzip'd trace stays `.gz` inside.
    let member = if btf_core::format::gzip::is_gzip(raw) {
        "trace/source.btf.gz"
    } else if raw.starts_with(b"BZh") {
        "trace/source.btf.bz2"
    } else if btf_core::format::zip::is_zip(raw) {
        "trace/source.btf.zip"
    } else {
        "trace/source.btf"
    };
    let parts = SaveParts {
        trace_bytes: embed.then(|| raw.to_vec()),
        trace_member: Some(member.to_string()),
        trace_ref: if embed {
            String::new()
        } else {
            trace_path.to_string()
        },
        trace_name: name,
        trace_size: raw.len() as u64,
        trace_sha256: btf_core::format::sha256::sha256_hex(raw),
        health: Some(btf_report::json::report::trace_health_json(&health)),
        findings: Some(
            btf_analysis::findings::investigation::build_investigation_findings(&findings)
                .iter()
                .map(btf_report::json::investigation_finding_to_json)
                .collect(),
        ),
        investigation,
        report_html: Some(report_html),
        btfviewer_version: env!("CARGO_PKG_VERSION").to_string(),
        ..SaveParts::default()
    };
    save_workspace(std::path::Path::new(ws_path), &parts).map(|_| ())
}

/// `workspace <file.btfw> [--extract DIR] [--report OUT.html] [--json]` —
/// inspect or extract a portable workspace (V1 `_cli_workspace_run`; same
/// output and exit codes: 1 not found / write failure, 2 invalid archive).
fn run_workspace(args: &[String]) -> i32 {
    use btf_report::workspace::{extract_workspace, open_workspace, read_manifest, trace_status};
    let (mut file, mut extract, mut report) = (None::<&str>, None::<&str>, None::<&str>);
    let mut json = false;
    let mut it = args.iter();
    while let Some(arg) = it.next() {
        match arg.as_str() {
            "--json" => json = true,
            "--extract" | "--report" => {
                let Some(v) = it.next() else {
                    eprintln!("btfviewer workspace: {arg} expects a value");
                    return 2;
                };
                if arg == "--extract" {
                    extract = Some(v);
                } else {
                    report = Some(v);
                }
            }
            other if file.is_none() && !other.starts_with('-') => file = Some(other),
            other => {
                eprintln!("btfviewer workspace: unrecognized argument {other:?}");
                return 2;
            }
        }
    }
    let Some(file) = file else {
        eprintln!("btfviewer workspace: usage: workspace <file.btfw> [--extract DIR] [--report OUT.html] [--json]");
        return 2;
    };
    let path = std::path::PathBuf::from(absolute(file));
    if !path.is_file() {
        eprintln!("error: workspace not found: {}", path.display());
        return 1;
    }
    if json && extract.is_none() && report.is_none() {
        return match read_manifest(&path) {
            Ok(m) => {
                println!("{}", m.to_pretty_string());
                0
            }
            Err(e) => {
                eprintln!("error: {e}");
                2
            }
        };
    }
    let ws = match open_workspace(&path) {
        Ok(w) => w,
        Err(e) => {
            eprintln!("error: {e}");
            return 2;
        }
    };
    let mut written: Vec<String> = Vec::new();
    if let Some(dir) = extract {
        match extract_workspace(&path, std::path::Path::new(dir)) {
            Ok(list) => written.extend(list.iter().map(|p| p.display().to_string())),
            Err(e) => {
                eprintln!("error: {e}");
                return 1;
            }
        }
    }
    if let Some(out) = report {
        let Some(html) = &ws.report_html else {
            eprintln!("error: workspace has no embedded report");
            return 2;
        };
        if let Err(e) = std::fs::write(out, html) {
            eprintln!("error: cannot write {out}: {e}");
            return 1;
        }
        written.push(out.to_string());
    }
    if !written.is_empty() {
        for p in written {
            println!("{p}");
        }
        return 0;
    }
    let man = &ws.manifest;
    let field = |k: &str| {
        man.get(k)
            .and_then(JsonValue::as_str)
            .unwrap_or("")
            .to_string()
    };
    let dash = |v: String| {
        if v.is_empty() {
            "\u{2014}".to_string()
        } else {
            v
        }
    };
    let trace = man.get("trace");
    let tf = |k: &str| trace.and_then(|t| t.get(k));
    let embedded = matches!(tf("embedded"), Some(JsonValue::Bool(true)));
    let stored_sha = tf("sha256")
        .and_then(JsonValue::as_str)
        .unwrap_or("")
        .to_string();
    let status = trace_status(man, if embedded { &stored_sha } else { "" }, None);
    println!("Workspace: {}", path.display());
    println!(
        "  schema        {}{}{}",
        ws.schema,
        if ws.read_only {
            "  (read-only: newer format)"
        } else {
            ""
        },
        if ws.migrated { "  (migrated)" } else { "" }
    );
    println!("  BTFViewer     {}", dash(field("btfviewer_version")));
    println!("  created       {}", field("created"));
    println!("  modified      {}", field("modified"));
    println!("  locale        {}", dash(field("locale")));
    let size = tf("size").and_then(JsonValue::as_f64).unwrap_or(0.0) as i64;
    let name = tf("name")
        .and_then(JsonValue::as_str)
        .unwrap_or("")
        .to_string();
    let reference = tf("ref")
        .and_then(JsonValue::as_str)
        .filter(|r| !r.is_empty())
        .unwrap_or("?");
    println!(
        "  trace         {}  ({} bytes, {})",
        dash(name),
        group_thousands(size),
        if embedded {
            "embedded".to_string()
        } else {
            format!("referenced: {reference}")
        }
    );
    println!("  trace hash    {}  [{}]", dash(stored_sha), status.reason);
    let contents: Vec<String> = man
        .get("contents")
        .map_or(&[][..], JsonValue::as_array)
        .iter()
        .filter_map(|c| c.as_str().map(String::from))
        .collect();
    println!(
        "  contents      {}",
        if contents.is_empty() {
            "\u{2014}".to_string()
        } else {
            contents.join(", ")
        }
    );
    let atts: Vec<String> = man
        .get("attachments")
        .map_or(&[][..], JsonValue::as_array)
        .iter()
        .map(|a| {
            a.get("name")
                .and_then(JsonValue::as_str)
                .unwrap_or("?")
                .to_string()
        })
        .collect();
    if !atts.is_empty() {
        println!("  attachments   {}", atts.join(", "));
    }
    if let Some(inv) = &ws.investigation {
        println!(
            "  investigation {} bookmark(s), {}",
            inv.bookmarks.len(),
            if inv.conclusion.is_empty() {
                "no conclusion"
            } else {
                "conclusion set"
            }
        );
    }
    for w in &ws.warnings {
        eprintln!("  ! {w}");
    }
    0
}

/// `1234567` → `1,234,567` (Python's `{n:,}`).
pub(crate) fn group_thousands(n: i64) -> String {
    let digits = n.unsigned_abs().to_string();
    let mut out = String::new();
    if n < 0 {
        out.push('-');
    }
    for (i, c) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i).is_multiple_of(3) {
            out.push(',');
        }
        out.push(c);
    }
    out
}

/// V1's `os.path.abspath`: join onto the working directory, then fold
/// `.`/`..` lexically (`normpath`, no symlink resolution).
fn absolute(path: &str) -> String {
    use std::path::Component;
    let Ok(joined) = std::env::current_dir().map(|cwd| cwd.join(path)) else {
        return path.to_string();
    };
    let mut out = std::path::PathBuf::new();
    for comp in joined.components() {
        match comp {
            Component::CurDir => {}
            Component::ParentDir => {
                out.pop();
            }
            other => out.push(other.as_os_str()),
        }
    }
    out.to_string_lossy().into_owned()
}

/// Parses an argparse-style `type=int` value.
fn parse_int_arg(cmd: &str, flag: &str, value: Option<&String>) -> Result<i64, i32> {
    let Some(value) = value else {
        eprintln!("btfviewer {cmd}: {flag} expects a value");
        return Err(2);
    };
    value.trim().parse().map_err(|_| {
        eprintln!("btfviewer {cmd}: {flag}: invalid int value: {value:?}");
        2
    })
}

/// `btfviewer slice <trace.btf> --lo T --hi T -o PATH` — port of
/// `_cli_slice_run`: keeps meta/`C` lines and events with `lo <= t <= hi`
/// (see [`btf_core::format::slice::filter_btf_text_to_range`]), writes
/// UTF-8 (gzip when `PATH` ends in `.gz`, as stored blocks — see
/// [`btf_core::format::gzip::compress_stored`]), and prints the absolute
/// output path.
fn run_slice(args: &[String]) -> i32 {
    let mut path: Option<&str> = None;
    let mut output: Option<String> = None;
    let (mut lo, mut hi) = (None, None);
    let mut it = args.iter();
    while let Some(arg) = it.next() {
        match arg.as_str() {
            "-o" | "--output" => match it.next() {
                Some(v) => output = Some(v.clone()),
                None => {
                    eprintln!("btfviewer slice: {arg} expects a PATH argument");
                    return 2;
                }
            },
            "--lo" => match parse_int_arg("slice", "--lo", it.next()) {
                Ok(v) => lo = Some(v),
                Err(code) => return code,
            },
            "--hi" => match parse_int_arg("slice", "--hi", it.next()) {
                Ok(v) => hi = Some(v),
                Err(code) => return code,
            },
            other if path.is_none() => path = Some(other),
            other => {
                eprintln!("btfviewer slice: unrecognized argument {other:?}");
                return 2;
            }
        }
    }
    let (Some(path), Some(output), Some(lo), Some(hi)) = (path, output, lo, hi) else {
        eprintln!("btfviewer slice: usage: slice <trace.btf> --lo T --hi T -o PATH");
        return 2;
    };
    let abs_in = absolute(path);
    // V1 checks only the archive part of `archive.zip::member.btf`.
    let (archive, _member) = btf_core::format::zip::split_member_path(&abs_in);
    if !std::path::Path::new(archive).is_file() {
        eprintln!("error: trace file not found: {archive}");
        return 1;
    }
    if hi <= lo {
        eprintln!("error: --hi must be greater than --lo");
        return 1;
    }
    let text = match load_source(std::path::Path::new(&abs_in)) {
        Ok(text) => text,
        Err(err) => {
            eprintln!("error: {err}");
            return 1;
        }
    };
    let (sliced, _kept) = filter_btf_text_to_range(&text, lo, hi);
    let out = absolute(&output);
    let bytes = if out.to_lowercase().ends_with(".gz") {
        compress_stored(sliced.as_bytes())
    } else {
        sliced.into_bytes()
    };
    let write = || -> std::io::Result<()> {
        if let Some(parent) = std::path::Path::new(&out).parent() {
            std::fs::create_dir_all(parent)?;
        }
        std::fs::write(&out, &bytes)
    };
    if let Err(err) = write() {
        eprintln!("error: {err}");
        return 1;
    }
    println!("{out}");
    0
}

/// `btfviewer perfetto <trace.btf> -o PATH [--lo T --hi T]` — port of
/// `_cli_perfetto_run`: Chrome Trace JSON for ui.perfetto.dev. `--lo`/`--hi`
/// are the exporter's own clip window (both or neither, `hi > lo`), not
/// analysis scope, so they are supported here.
fn run_perfetto(args: &[String]) -> i32 {
    let mut path: Option<&str> = None;
    let mut output: Option<String> = None;
    let (mut lo, mut hi) = (None, None);
    let mut it = args.iter();
    while let Some(arg) = it.next() {
        match arg.as_str() {
            "-o" | "--output" => match it.next() {
                Some(v) => output = Some(v.clone()),
                None => {
                    eprintln!("btfviewer perfetto: {arg} expects a PATH argument");
                    return 2;
                }
            },
            "--lo" => match parse_int_arg("perfetto", "--lo", it.next()) {
                Ok(v) => lo = Some(v),
                Err(code) => return code,
            },
            "--hi" => match parse_int_arg("perfetto", "--hi", it.next()) {
                Ok(v) => hi = Some(v),
                Err(code) => return code,
            },
            other if path.is_none() => path = Some(other),
            other => {
                eprintln!("btfviewer perfetto: unrecognized argument {other:?}");
                return 2;
            }
        }
    }
    let (Some(path), Some(output)) = (path, output) else {
        eprintln!("btfviewer perfetto: usage: perfetto <trace.btf> -o PATH [--lo T --hi T]");
        return 2;
    };
    let window = match (lo, hi) {
        (None, None) => None,
        (Some(lo), Some(hi)) if hi > lo => Some(PerfettoWindow { lo, hi }),
        (Some(_), Some(_)) => {
            eprintln!("error: --hi must be greater than --lo");
            return 1;
        }
        _ => {
            eprintln!("error: --lo and --hi must be given together");
            return 1;
        }
    };
    let abs_in = absolute(path);
    let trace = match Trace::from_path_scoped(std::path::Path::new(&abs_in), Scope::Full) {
        Ok(trace) => trace,
        Err(err) => {
            eprintln!("error: failed to load {abs_in}: {err}");
            return 1;
        }
    };
    let payload = perfetto_trace(&trace, window);
    let out = absolute(&output);
    if let Err(err) = std::fs::write(&out, payload.to_compact_string()) {
        eprintln!("error: {err}");
        return 1;
    }
    println!("{out}");
    0
}

/// `btfviewer snapshot <trace> -o out.png --view timeline [--view-mode
/// task|core] [--lo T --hi T] [--width PX] [--height PX] [--theme
/// dark|light]` — V1's `snapshot` interface, timeline view only, drawn by
/// the V2 renderer ([`crate::timeline`]) so the pixels are not V1's Qt
/// output. Other `--view` kinds and SVG are refused with an error.
fn run_snapshot(args: &[String]) -> i32 {
    use crate::timeline::{Overlays, Renderer, Theme, ViewMode, Viewport};
    let mut path: Option<&str> = None;
    let mut output: Option<String> = None;
    let mut view: Option<String> = None;
    let mut mode = ViewMode::Task;
    let (mut lo, mut hi) = (None, None);
    let (mut width, mut height) = (1600i64, 900i64);
    let mut theme = Theme::DARK;
    let mut it = args.iter();
    while let Some(arg) = it.next() {
        let mut value = || it.next().cloned();
        match arg.as_str() {
            "-o" | "--output" => output = value(),
            "--view" => view = value(),
            "--view-mode" => match value().as_deref() {
                Some("task") => mode = ViewMode::Task,
                Some("core") => mode = ViewMode::Core,
                other => {
                    eprintln!(
                        "btfviewer snapshot: --view-mode must be task or core, got {other:?}"
                    );
                    return 2;
                }
            },
            "--theme" => match value().as_deref() {
                Some("dark") => theme = Theme::DARK,
                Some("light") => theme = Theme::LIGHT,
                other => {
                    eprintln!("btfviewer snapshot: --theme must be dark or light, got {other:?}");
                    return 2;
                }
            },
            "--format" => {
                if value().as_deref() != Some("png") {
                    eprintln!("btfviewer snapshot: only --format png is implemented");
                    return 2;
                }
            }
            flag @ ("--lo" | "--hi" | "--width" | "--height") => {
                match parse_int_arg("snapshot", flag, it.next()) {
                    Ok(v) => match flag {
                        "--lo" => lo = Some(v),
                        "--hi" => hi = Some(v),
                        "--width" => width = v,
                        _ => height = v,
                    },
                    Err(code) => return code,
                }
            }
            other if path.is_none() => path = Some(other),
            other => {
                eprintln!("btfviewer snapshot: unrecognized argument {other:?}");
                return 2;
            }
        }
    }
    let (Some(path), Some(output)) = (path, output) else {
        eprintln!("btfviewer snapshot: usage: snapshot <trace> -o out.png --view timeline");
        return 2;
    };
    if view.as_deref() != Some("timeline") {
        eprintln!("btfviewer snapshot: only --view timeline is implemented yet");
        return 2;
    }
    if !(16..=16384).contains(&width) || !(16..=16384).contains(&height) {
        eprintln!("btfviewer snapshot: --width/--height must be 16..16384");
        return 2;
    }
    let trace = match Trace::from_path_scoped(std::path::Path::new(&absolute(path)), Scope::Full) {
        Ok(trace) => trace,
        Err(err) => {
            eprintln!("error: {err}");
            return 1;
        }
    };
    let index = btf_core::index::TimelineIndex::from_trace(&trace);
    let mut vp = Viewport::fit(&index);
    match (lo, hi) {
        (None, None) => {}
        (Some(lo), Some(hi)) if hi > lo => {
            vp.t0 = lo as f64;
            vp.t1 = hi as f64;
        }
        _ => {
            eprintln!("error: --lo and --hi must be given together, with --hi > --lo");
            return 1;
        }
    }
    let expanded = crate::timeline::default_core_expanded(&index);
    let rows = mode.rows_expanded(&index, true, &[], &expanded);
    let (w, h) = (width as u32, height as u32);
    let per_core = mode == ViewMode::Core;
    let load_rows = if per_core { index.core_rows.len() } else { 1 };
    let shown = load_rows.min(h as usize / 2);
    let load_row_height = (h / 2 / shown.max(1) as u32).min(32);
    let timeline_height = h - load_row_height * shown as u32;
    vp.row_px = (timeline_height / rows.total_units().max(1)).clamp(4, 24);

    let mut buf = vec![0u8; w as usize * h as usize * 4];
    let (timeline, load) = buf.split_at_mut(w as usize * timeline_height as usize * 4);
    let overlays = Overlays {
        grid: Overlays::grid_from(index.time_min as f64, &vp, w, 90.0),
        ..Overlays::default()
    };
    Renderer::new().render(
        &index,
        &rows,
        &vp,
        &overlays,
        &theme,
        w,
        timeline_height,
        timeline,
    );
    if shown > 0 {
        use crate::cpu_load::{core_color, draw_row, CpuLoad, TOTAL_COLOR};
        let mut cpu = CpuLoad::default();
        cpu.prepare(&index, None);
        for (i, band) in load
            .chunks_exact_mut((w * load_row_height * 4) as usize)
            .enumerate()
        {
            let core = per_core.then_some(i);
            let color = core.map_or(TOTAL_COLOR, |i| core_color(&index.core_rows[i].label));
            draw_row(
                &index,
                cpu.bins(core),
                color,
                &vp,
                &overlays,
                &theme,
                w,
                load_row_height,
                band,
            );
        }
    }
    let out = absolute(&output);
    if let Err(err) = std::fs::write(&out, btf_report::png::encode_rgba(w, h, &buf)) {
        eprintln!("error: {err}");
        return 1;
    }
    println!("{out}");
    0
}

fn print_info_text(payload: &InfoPayload) {
    let scale = payload.time_scale.as_str();
    println!("File: {}", payload.path);
    println!(
        "Span: {}  ({} … {} {scale})",
        format_time(payload.span_ns, scale),
        payload.time_min,
        payload.time_max
    );
    println!(
        "Cores ({}): {}",
        payload.cores.len(),
        if payload.cores.is_empty() {
            "\u{2014}".to_string() // "—"
        } else {
            payload.cores.join(", ")
        }
    );
    println!(
        "Tasks: {}  Segments: {}  STI events: {}",
        payload.tasks, payload.segments, payload.sti_events
    );
    println!(
        "Context switches: {}  Core gap avg/max: {} / {}",
        payload.context_switches,
        format_time(payload.gap_avg_ns, scale),
        format_time(payload.gap_max_ns, scale)
    );
    println!(
        "Migrations: {}  Migrated tasks: {}",
        payload.migrations, payload.migrated_tasks
    );
    // V1's own text line (`_cli_info_run`'s non-`--json` branch) prints
    // only these three of `instrumentation`'s four payload keys — `tags`
    // is in the JSON payload but never in this particular print line.
    // Matched here deliberately, not "fixed": booleans print `True`/
    // `False` too, Python-style, since this line is meant to be
    // byte-comparable with V1's real CLI output (confirmed against
    // `builds/btf_viewer.py info` on the golden fixture).
    println!(
        "Instrumentation: priority={}  sync={}  intervals={}",
        py_bool(payload.has_priority),
        py_bool(payload.has_sync_objects),
        py_bool(payload.has_intervals)
    );
    if payload.tick.tick_count > 0 {
        println!(
            "TICK health: {}  ({})  ticks={}  CV={:.2}%",
            tick_health_upper(payload.tick.health),
            if payload.tick.is_tickless {
                "TICKLESS"
            } else {
                "TICK"
            },
            payload.tick.tick_count,
            payload.tick.tick_cv * 100.0
        );
    }
}

fn info_payload_to_json(payload: &InfoPayload) -> JsonValue {
    let tick = &payload.tick;
    let large_gaps = tick
        .large_gaps
        .iter()
        .map(|g| {
            JsonValue::Array(vec![
                JsonValue::Int(g.start_ns),
                JsonValue::Int(g.stop_ns),
                JsonValue::Int(g.gap_tu),
                JsonValue::Int(g.missed),
            ])
        })
        .collect();

    JsonValue::Object(vec![
        ("file".to_string(), JsonValue::Str(payload.path.clone())),
        (
            "meta".to_string(),
            JsonValue::Object(
                payload
                    .meta
                    .iter()
                    .map(|(k, v)| (k.clone(), JsonValue::Str(v.clone())))
                    .collect(),
            ),
        ),
        (
            "time_scale".to_string(),
            JsonValue::Str(payload.time_scale.to_string()),
        ),
        ("time_min".to_string(), JsonValue::Int(payload.time_min)),
        ("time_max".to_string(), JsonValue::Int(payload.time_max)),
        ("span_ns".to_string(), JsonValue::Int(payload.span_ns)),
        (
            "span".to_string(),
            JsonValue::Str(format_time(payload.span_ns, &payload.time_scale)),
        ),
        (
            "cores".to_string(),
            JsonValue::Array(payload.cores.iter().cloned().map(JsonValue::Str).collect()),
        ),
        (
            "multi_core".to_string(),
            JsonValue::Bool(payload.cores.len() >= 2),
        ),
        (
            "scope".to_string(),
            match payload.scope {
                // V1: `null` for a whole trace, `{lo, hi}` for a window.
                Scope::Full => JsonValue::Null,
                Scope::Range { lo, hi } => JsonValue::Object(vec![
                    ("lo".to_string(), JsonValue::Int(lo)),
                    ("hi".to_string(), JsonValue::Int(hi)),
                ]),
            },
        ),
        (
            "summary".to_string(),
            JsonValue::Object(vec![
                ("tasks".to_string(), JsonValue::Int(payload.tasks as i64)),
                (
                    "segments".to_string(),
                    JsonValue::Int(payload.segments as i64),
                ),
                (
                    "sti_events".to_string(),
                    JsonValue::Int(payload.sti_events as i64),
                ),
                (
                    "context_switches".to_string(),
                    JsonValue::Int(payload.context_switches as i64),
                ),
                (
                    "core_gap_avg".to_string(),
                    JsonValue::Str(format_time(payload.gap_avg_ns, &payload.time_scale)),
                ),
                (
                    "core_gap_max".to_string(),
                    JsonValue::Str(format_time(payload.gap_max_ns, &payload.time_scale)),
                ),
                (
                    "migrations".to_string(),
                    JsonValue::Int(payload.migrations as i64),
                ),
                (
                    "migrated_tasks".to_string(),
                    JsonValue::Int(payload.migrated_tasks as i64),
                ),
            ]),
        ),
        (
            "instrumentation".to_string(),
            JsonValue::Object(vec![
                (
                    "priority".to_string(),
                    JsonValue::Bool(payload.has_priority),
                ),
                (
                    "sync_objects".to_string(),
                    JsonValue::Bool(payload.has_sync_objects),
                ),
                (
                    "intervals".to_string(),
                    JsonValue::Bool(payload.has_intervals),
                ),
                ("tags".to_string(), JsonValue::Bool(payload.has_tags)),
            ]),
        ),
        (
            "tick_health".to_string(),
            JsonValue::Object(vec![
                (
                    "tick_count".to_string(),
                    JsonValue::Int(tick.tick_count as i64),
                ),
                ("avg_period".to_string(), JsonValue::Int(tick.avg_period_tu)),
                ("max_gap".to_string(), JsonValue::Int(tick.max_gap_tu)),
                ("large_gaps".to_string(), JsonValue::Array(large_gaps)),
                (
                    "tick_deltas".to_string(),
                    JsonValue::Array(
                        tick.tick_deltas
                            .iter()
                            .map(|&d| JsonValue::Int(d))
                            .collect(),
                    ),
                ),
                (
                    "missed_estimate".to_string(),
                    JsonValue::Int(tick.missed_estimate),
                ),
                (
                    "health".to_string(),
                    JsonValue::Str(tick_health_lower(tick.health).to_string()),
                ),
                ("is_tickless".to_string(), JsonValue::Bool(tick.is_tickless)),
                ("tick_cv".to_string(), JsonValue::Float(tick.tick_cv)),
            ]),
        ),
    ])
}

fn tick_health_upper(health: TickHealth) -> &'static str {
    match health {
        TickHealth::Unknown => "UNKNOWN",
        TickHealth::Good => "GOOD",
        TickHealth::Warning => "WARNING",
        TickHealth::Critical => "CRITICAL",
    }
}

fn py_bool(b: bool) -> &'static str {
    if b {
        "True"
    } else {
        "False"
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use btf_analysis::findings::investigation::build_investigation_findings;
    use btf_report::json::investigation_finding_to_json;

    fn fixture_trace() -> Trace {
        let path =
            std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../tests/traces/smp_basic.btf");
        let text = std::fs::read_to_string(&path)
            .unwrap_or_else(|e| panic!("failed to read golden fixture {path:?}: {e}"));
        Trace::from_text(&text)
    }

    #[test]
    fn info_payload_matches_v1s_golden_summary_fields() {
        // Every field here is already golden-verified elsewhere in this
        // workspace (trace::tests::real_fixture_matches_every_previously_
        // established_golden_number_at_once and
        // timing::tests::real_fixture_tick_health_report_matches_v1s_golden_numbers);
        // this test just confirms `build_info_payload` reads them through
        // correctly, not re-deriving the numbers by hand.
        let trace = fixture_trace();
        let payload = build_info_payload("smp_basic.btf", &trace);

        assert_eq!(payload.tasks, trace.tasks.len());
        assert_eq!(payload.segments, trace.segments.len());
        assert_eq!(payload.sti_events, trace.sti_event_count);
        assert_eq!(payload.migrations, trace.migrations.len());
        assert_eq!(payload.migrated_tasks, trace.migrated_task_keys().len());
        assert_eq!(payload.tick.tick_count, 321);
        assert_eq!(payload.tick.avg_period_tu, 996);
        assert_eq!(payload.tick.max_gap_tu, 1051);
        assert_eq!(payload.tick.health, TickHealth::Good);
    }

    #[test]
    fn info_json_matches_v1s_golden_trace_model() {
        // `trace_model.json` is V1's `info --json` with `file` normalised
        // to the fixture's repo-relative path (tests/README.md).
        let payload = build_info_payload("tests/traces/smp_basic.btf", &fixture_trace());
        let expected = include_str!("../../tests/expected/smp_basic/trace_model.json");
        assert_eq!(
            format!("{}\n", info_payload_to_json(&payload).to_pretty_string()),
            expected
        );
    }

    #[test]
    fn info_json_on_the_gzipped_fixture_matches_its_own_golden() {
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../tests/traces/compressed_trace.btf.gz");
        let trace = Trace::from_text(&load_source(&path).expect("gzip fixture decodes"));
        let payload = build_info_payload("tests/traces/compressed_trace.btf.gz", &trace);
        let expected = include_str!("../../tests/expected/compressed_trace/trace_model.json");
        assert_eq!(
            format!("{}\n", info_payload_to_json(&payload).to_pretty_string()),
            expected
        );
    }

    #[test]
    fn slice_matches_v1s_golden_export() {
        let path =
            std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../tests/traces/smp_basic.btf");
        let text = std::fs::read_to_string(path).expect("fixture");
        let (sliced, _) = filter_btf_text_to_range(&text, 1_100_000, 1_150_000);
        let expected = include_str!("../../tests/expected/smp_basic/slice_1100000_1150000.btf");
        assert_eq!(sliced, expected);
    }

    #[test]
    fn perfetto_matches_v1s_golden_windowed_export() {
        let payload = perfetto_trace(
            &fixture_trace(),
            Some(PerfettoWindow {
                lo: 1_100_000,
                hi: 1_150_000,
            }),
        );
        let expected = include_str!("../../tests/expected/smp_basic/perfetto_1100000_1150000.json");
        assert_eq!(payload.to_compact_string(), expected);
    }

    /// `tests/expected/cursor_scope/`: V1's `--lo/--hi` output for a window
    /// of the 4-core ping-pong trace that cuts slices at both edges.
    #[test]
    fn a_cursor_scope_matches_v1_except_its_documented_divergences() {
        use btf_core::trace::Scope;
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../tests");
        let trace_file = "traces/migration_ping_pong.btf";
        let trace = Trace::from_text_scoped(
            &load_source(&root.join(trace_file)).expect("fixture"),
            Scope::Range {
                lo: 1_020_000,
                hi: 1_030_000,
            },
        );
        let read = |f: &str| {
            std::fs::read_to_string(root.join("expected/cursor_scope").join(f))
                .unwrap_or_else(|e| panic!("cursor_scope/{f}: {e}"))
        };
        assert_eq!(migrations_csv(&trace), read("migrations.csv"));

        // V2 counts the tasks active in the window and reports the window's
        // own bounds; state from before the window (object kinds, held
        // locks) is unknown, so sync objects differ. Everything else must
        // match.
        fn blank(value: &mut JsonValue, path: &[&str]) {
            let JsonValue::Object(members) = value else {
                return;
            };
            for (key, member) in members.iter_mut() {
                if key == path[0] {
                    if path.len() == 1 {
                        *member = JsonValue::Null;
                    } else {
                        blank(member, &path[1..]);
                    }
                }
            }
        }
        let normalized = |text: &str, paths: &[&[&str]]| {
            let mut value = JsonValue::parse(text).expect("json");
            for path in paths {
                blank(&mut value, path);
            }
            value.to_pretty_string()
        };
        let info_paths: &[&[&str]] = &[&["summary", "tasks"], &["time_min"], &["time_max"]];
        let info = build_info_payload(&format!("tests/{trace_file}"), &trace);
        assert_eq!(
            normalized(&info_payload_to_json(&info).to_pretty_string(), info_paths),
            normalized(&read("trace_model.json"), info_paths),
            "info --json --lo --hi"
        );
        let report_paths: &[&[&str]] = &[&["summary", "tasks"], &["sync_objects"]];
        let report = stats_report_json(
            &trace,
            "migration_ping_pong.btf",
            "BTFViewer 1.0.1",
            "<normalized-for-golden-fixture>",
        );
        assert_eq!(
            normalized(&report.to_pretty_string(), report_paths),
            normalized(&read("report_snapshot.json"), report_paths),
            "report --format json --lo --hi"
        );
    }

    /// Every golden fixture (`tests/expected/<name>/`, produced by
    /// `tests/gen_goldens.sh` from live V1 runs) against every command
    /// whose output is golden-checked.
    #[test]
    fn every_fixture_matches_its_v1_goldens() {
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../tests");
        for (name, trace_file) in [
            ("smp_basic", "traces/smp_basic.btf"),
            ("basic_single_core", "traces/basic_single_core.btf"),
            ("tick_health", "traces/tick_health.btf.gz"),
            ("mutex_contention", "traces/mutex_contention.btf"),
            ("queue_activity", "traces/queue_activity.btf"),
            ("intervals", "traces/intervals.btf"),
            ("priority_inheritance", "traces/priority_inheritance.btf"),
            ("lifecycle", "traces/lifecycle.btf"),
            ("tags", "traces/tags.btf"),
            ("smp_migration", "traces/smp_migration.btf"),
            ("migration_ping_pong", "traces/migration_ping_pong.btf"),
            ("preemption", "traces/preemption.btf"),
            ("malformed_lines", "traces/malformed_lines.btf"),
            ("large_lod", "traces/large_lod.btf.gz"),
        ] {
            let expected = root.join("expected").join(name);
            let read = |f: &str| {
                std::fs::read_to_string(expected.join(f))
                    .unwrap_or_else(|e| panic!("{name}/{f}: {e}"))
            };
            let trace = Trace::from_text(&load_source(&root.join(trace_file)).expect("fixture"));

            let info = build_info_payload(&format!("tests/{trace_file}"), &trace);
            assert_eq!(
                format!("{}\n", info_payload_to_json(&info).to_pretty_string()),
                read("trace_model.json"),
                "{name}: info --json"
            );
            assert_eq!(
                migrations_csv(&trace),
                read("migrations.csv"),
                "{name}: migrations"
            );

            let file_name = trace_file.rsplit('/').next().unwrap();
            let report = stats_report_json(
                &trace,
                file_name,
                "BTFViewer 1.0.1",
                "<normalized-for-golden-fixture>",
            );
            assert_eq!(
                format!("{}\n", report.to_pretty_string()),
                read("report_snapshot.json"),
                "{name}: report --format json"
            );

            let health = btf_analysis::health::trace_health(&trace);
            // V2 deliberately rewords the malformed-line check (it adds line
            // numbers and reasons and also counts short rows); V1's
            // bad-timestamp count is pinned by `meta._skipped_lines` above.
            let without_skips_summary = |json: &str| -> String {
                let Some(at) = json.find("\"id\": \"timestamp_skips\"") else {
                    return json.to_string();
                };
                let start = at + json[at..].find("\"summary\": ").expect("summary");
                let end = start + json[start..].find('\n').expect("line end");
                format!("{}\"summary\": \"…\"{}", &json[..start], &json[end..])
            };
            assert_eq!(
                without_skips_summary(&format!(
                    "{}\n",
                    btf_report::json::report::trace_health_json(&health).to_pretty_string()
                )),
                without_skips_summary(&read("health.json")),
                "{name}: health --json"
            );

            let gz = std::fs::read(expected.join("perfetto.json.gz"));
            if let Ok(gz) = gz {
                let want = btf_core::format::gzip::decompress(&gz).expect("golden gz");
                assert_eq!(
                    perfetto_trace(&trace, None).to_compact_string().as_bytes(),
                    &want[..],
                    "{name}: perfetto"
                );
            }
        }
    }

    #[test]
    fn run_info_rejects_lo_hi_instead_of_silently_ignoring_scope() {
        assert_eq!(run_info(&["trace.btf".to_string(), "--lo".to_string()]), 2);
        assert_eq!(run_info(&["trace.btf".to_string(), "--hi".to_string()]), 2);
    }

    #[test]
    fn migrations_csv_matches_v1s_golden_export_byte_for_byte() {
        let expected = include_str!("../../tests/expected/smp_basic/migrations.csv");
        assert_eq!(migrations_csv(&fixture_trace()), expected);
    }

    #[test]
    fn run_migrations_rejects_lo_hi_and_a_dangling_output_flag() {
        assert_eq!(run_migrations(&["x.btf".into(), "--lo".into()]), 2);
        assert_eq!(run_migrations(&["x.btf".into(), "-o".into()]), 2);
        assert_eq!(run_migrations(&[]), 2);
    }

    #[test]
    fn findings_json_matches_v1s_report_findings_list_on_v1s_own_keys() {
        // V1's `report --format json` `findings[]` has exactly these five
        // keys; project each V2 entry down to them and compare the whole
        // list, text included, against the live V1 export.
        let v1_keys = ["id", "rule_id", "severity", "text", "title"];
        let findings = analysis_findings(&fixture_trace(), &DeadlineBudgetAnalysis::default());
        let projected = JsonValue::Array(
            findings
                .iter()
                .map(|f| match finding_to_json(f) {
                    JsonValue::Object(fields) => JsonValue::Object(
                        fields
                            .into_iter()
                            .filter(|(k, _)| v1_keys.contains(&k.as_str()))
                            .collect(),
                    ),
                    other => panic!("finding_to_json returned {other:?}"),
                })
                .collect(),
        );
        let expected = include_str!("../../tests/expected/smp_basic/findings.json");
        assert_eq!(format!("{}\n", projected.to_pretty_string()), expected);
    }

    #[test]
    fn investigation_findings_match_v1s_report_export() {
        let findings = analysis_findings(&fixture_trace(), &DeadlineBudgetAnalysis::default());
        let json = JsonValue::Array(
            build_investigation_findings(&findings)
                .iter()
                .map(investigation_finding_to_json)
                .collect(),
        );
        let expected = include_str!("../../tests/expected/smp_basic/investigation_findings.json");
        assert_eq!(format!("{}\n", json.to_pretty_string()), expected);
    }

    #[test]
    fn stats_report_json_matches_v1s_golden_report_snapshot() {
        // `generated`/`generator` are the two fields normalised in the
        // golden file (see tests/README.md); pass the same values in.
        let payload = stats_report_json(
            &fixture_trace(),
            "smp_basic.btf",
            "BTFViewer 1.0.1",
            "<normalized-for-golden-fixture>",
        );
        let expected = include_str!("../../tests/expected/smp_basic/report_snapshot.json");
        assert_eq!(format!("{}\n", payload.to_pretty_string()), expected);
    }

    #[test]
    fn report_html_is_written_from_the_golden_payload_and_is_standalone() {
        let dir = std::env::temp_dir().join(format!("btfviewer-html-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let trace = format!(
            "{}/../tests/traces/smp_basic.btf",
            env!("CARGO_MANIFEST_DIR")
        );
        // No extension: V1 appends `.html`.
        let out = dir.join("report");
        let args: Vec<String> = [trace.as_str(), "-o", out.to_str().unwrap()]
            .map(String::from)
            .to_vec();
        assert_eq!(run_report(&args), 0);
        let html = std::fs::read_to_string(dir.join("report.html")).unwrap();
        assert!(html.contains("smp_basic.btf") && html.contains("btf-viewer-stats/2"));
        // Numbers come from the golden-checked payload.
        assert!(html.contains("2,899") && html.contains("Med[93]"));
        for banned in ["<script", "http://", "https://", "@import", "url("] {
            assert!(!html.contains(banned), "{banned}");
        }
        for fmt in ["csv", "both", "all"] {
            let a: Vec<String> = [trace.as_str(), "-o", out.to_str().unwrap(), "--format", fmt]
                .map(String::from)
                .to_vec();
            assert_eq!(run_report(&a), 0, "{fmt}");
        }
        let csv = std::fs::read(dir.join("report.csv")).unwrap();
        assert!(csv.starts_with(&[0xef, 0xbb, 0xbf]));
        assert!(String::from_utf8_lossy(&csv).contains("Execution Time Per Slice"));
        assert!(dir.join("report.json").is_file());
        std::fs::remove_dir_all(dir).ok();
    }

    #[test]
    fn analyze_saves_and_reuses_a_v1_shaped_baseline() {
        let dir = std::env::temp_dir().join(format!("btfviewer-analyze-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let trace =
            std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../tests/traces/smp_basic.btf");
        let baseline = dir.join("baseline.json");
        let save_args = vec![
            trace.display().to_string(),
            "--save-baseline".into(),
            baseline.display().to_string(),
        ];
        assert_eq!(run_analyze(&save_args), 0);
        let saved = std::fs::read_to_string(&baseline).unwrap();
        let parsed = btf_report::analyze::load_baseline(&saved).unwrap();
        assert_eq!(parsed.get("version").and_then(JsonValue::as_f64), Some(1.0));
        assert_eq!(
            parsed
                .get("metrics")
                .and_then(|m| m.get("migrations"))
                .and_then(JsonValue::as_f64),
            Some(610.0)
        );
        let gate_args = vec![
            trace.display().to_string(),
            "--baseline".into(),
            baseline.display().to_string(),
            "--fail-on-regression".into(),
        ];
        assert_eq!(run_analyze(&gate_args), 0);
        assert_eq!(run_analyze(&[trace.display().to_string()]), 1);
        std::fs::remove_dir_all(dir).ok();
    }

    #[test]
    fn offline_ai_test_scores_frozen_cases_and_honors_the_gate() {
        let dataset = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/ai");
        let base = vec![
            "--dataset".into(),
            dataset.display().to_string(),
            "--only-cases".into(),
            "migration_thrash,priority_inversion".into(),
        ];
        assert_eq!(run_ai_test(&base), 0);
        let mut strict = base;
        strict.extend(["--fail-under".into(), "99".into()]);
        assert_eq!(run_ai_test(&strict), 1);
        assert_eq!(
            run_ai_test(&["--config".into(), "suite.xml".into()]),
            1,
            "live mode loads and validates the requested suite"
        );
    }

    #[test]
    fn live_ai_test_runs_a_suite_through_the_native_transport() {
        use std::io::{Read, Write};
        use std::net::TcpListener;
        use std::thread;

        let listener = match TcpListener::bind("127.0.0.1:0") {
            Ok(listener) => listener,
            Err(error) if error.kind() == std::io::ErrorKind::PermissionDenied => return,
            Err(error) => panic!("failed to bind loopback test server: {error}"),
        };
        let address = listener.local_addr().unwrap();
        let server = thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut request = Vec::new();
            let mut chunk = [0_u8; 4096];
            loop {
                let count = stream.read(&mut chunk).unwrap();
                request.extend_from_slice(&chunk[..count]);
                if count == 0
                    || request.windows(4).any(|window| window == b"\r\n\r\n")
                        && String::from_utf8_lossy(&request).contains("Question:")
                {
                    break;
                }
            }
            let body = r#"{"choices":[{"message":{"content":"CS[22] shows migration thrash at jump:1083000; likely missing affinity. Confidence: Medium."}}],"usage":{"prompt_tokens":20,"completion_tokens":10,"total_tokens":30}}"#;
            write!(
                stream,
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            )
            .unwrap();
        });
        let dir = std::env::temp_dir().join(format!(
            "btfviewer-live-ai-{}-{:?}",
            std::process::id(),
            thread::current().id()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let suite = dir.join("suite.xml");
        let dataset = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/ai");
        std::fs::write(
            &suite,
            format!(
                "<ai-benchmark><dataset>{}</dataset><fail-under>70</fail-under><models><model id=\"fixture-model\" base-url=\"http://{address}/v1\"/></models></ai-benchmark>",
                dataset.display()
            ),
        )
        .unwrap();
        let args = vec![
            "--config".to_owned(),
            suite.display().to_string(),
            "--only-cases".to_owned(),
            "migration_thrash".to_owned(),
        ];
        assert_eq!(run_ai_test(&args), 0);
        server.join().unwrap();
        std::fs::remove_dir_all(dir).ok();
    }

    #[test]
    fn verify_matches_v1s_text_and_json_reports_and_exit_codes() {
        use btf_report::verify::{parse_rules, run_verification, Subject};
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../tests");
        let rules =
            parse_rules(&std::fs::read_to_string(root.join("rules/ci_rules.json")).unwrap())
                .unwrap();
        let trace = fixture_trace();
        let snapshot = btf_report::json::report::trace_summary_json(&trace);
        let health = btf_analysis::health::trace_health(&trace).status;
        let subject = Subject {
            snapshot: &snapshot,
            health: Some(health),
        };
        let text = run_verification(&subject, &rules, false);
        assert_eq!(
            text.to_text("smp_basic.btf"),
            std::fs::read_to_string(root.join("expected/smp_basic/verify.txt")).unwrap()
        );
        assert_eq!(
            text.exit_code, 1,
            "the error-severity Rate rule fails; migrations only warn"
        );
        let strict = run_verification(&subject, &rules, true);
        assert_eq!(
            format!("{}\n", strict.to_json().to_pretty_string()),
            std::fs::read_to_string(root.join("expected/smp_basic/verify_strict.json")).unwrap()
        );
    }

    #[test]
    fn compare_writes_json_and_html_and_rejects_bad_input() {
        let dir = std::env::temp_dir().join(format!("btfviewer-compare-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let root = format!("{}/../tests/traces", env!("CARGO_MANIFEST_DIR"));
        let (a, b) = (
            format!("{root}/smp_basic.btf"),
            format!("{root}/tick_health.btf.gz"),
        );
        let run = |extra: &[&str]| {
            let mut args: Vec<String> = vec![a.clone(), b.clone()];
            args.extend(extra.iter().map(|s| s.to_string()));
            run_compare(&args)
        };
        let json_path = dir.join("cmp.json");
        assert_eq!(run(&["-o", json_path.to_str().unwrap()]), 0);
        let v = JsonValue::parse(&std::fs::read_to_string(&json_path).unwrap()).unwrap();
        assert_eq!(
            v.get("schema").and_then(JsonValue::as_str),
            Some("btf-viewer-compare/1")
        );
        assert_eq!(v.get("verdict").and_then(JsonValue::as_str), Some("Mixed"));
        assert!(v.get("changes").unwrap().as_array().len() > 10);
        // A missing extension gets `.html`.
        let html_out = dir.join("cmp");
        assert_eq!(
            run(&["-o", html_out.to_str().unwrap(), "--format", "html"]),
            0
        );
        let html = std::fs::read_to_string(dir.join("cmp.html")).unwrap();
        assert!(html.contains("smp_basic.btf") && html.contains("Δ = A − B"));
        // Comparing a trace with itself is a clean no-op.
        let same = vec![
            a.clone(),
            a.clone(),
            "-o".into(),
            json_path.to_str().unwrap().into(),
        ];
        assert_eq!(run_compare(&same), 0);
        let v = JsonValue::parse(&std::fs::read_to_string(&json_path).unwrap()).unwrap();
        assert_eq!(
            v.get("verdict").and_then(JsonValue::as_str),
            Some("No significant change")
        );
        assert_eq!(run(&["--format", "csv"]), 2, "csv is refused, not faked");
        assert_eq!(run(&["--lo", "5"]), 1, "a lone --lo is V1's usage error");
        assert_eq!(run(&["--lo", "9", "--hi", "5"]), 1, "hi must exceed lo");
        // Per-side windows compare two slices of one trace, and say so in JSON.
        let mut scoped = vec![a.clone(), a.clone()];
        for f in [
            "--lo-a", "1000000", "--hi-a", "1100000", "--lo-b", "1100000", "--hi-b", "1200000",
            "-o",
        ] {
            scoped.push(f.into());
        }
        scoped.push(json_path.to_str().unwrap().into());
        assert_eq!(run_compare(&scoped), 0);
        assert_eq!(run_compare(std::slice::from_ref(&a)), 2, "needs two traces");
        assert_eq!(run_compare(&[a.clone(), "/no/such.btf".into()]), 1);
        std::fs::remove_dir_all(dir).ok();
    }

    #[test]
    fn run_info_rejects_a_second_positional_argument() {
        assert_eq!(run_info(&["a.btf".to_string(), "b.btf".to_string()]), 2);
    }
}
