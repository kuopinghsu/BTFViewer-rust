//! BTFViewer V2 entry point: GUI and CLI in one executable (TODO §22).
//!
//! `btfviewer` or `btfviewer <trace>…` (one tab each) opens the Slint GUI ([`app`]); any
//! other arguments run a headless CLI subcommand ([`commands::run_cli`]),
//! which never initializes Slint — so `cargo test` and CI stay headless.

mod ai;
mod app;
mod bench;
mod commands;
mod cpu_load;
mod palette;
mod plot;
mod resources;
mod session;
mod settings;
mod state;
mod tabs;
mod timeline;
mod view_models;

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    // `btfviewer` and `btfviewer trace.btf…` open the GUI; anything else is a
    // CLI subcommand (which never touches Slint).
    let gui_source = match args.as_slice() {
        [] => Some(app::Source::None),
        // A `.btfw` workspace restores the trace, view and investigation.
        [one]
            if !one.starts_with('-')
                && one.to_lowercase().ends_with(".btfw")
                && std::path::Path::new(one).is_file() =>
        {
            Some(app::Source::Workspace(one.into()))
        }
        paths
            if paths
                .iter()
                .all(|p| !p.starts_with('-') && is_trace_path(p)) =>
        {
            Some(app::Source::Paths(paths.iter().map(Into::into).collect()))
        }
        _ => None,
    };
    match gui_source {
        Some(source) => {
            if let Err(err) = app::run(source) {
                eprintln!("btfviewer: cannot start the GUI: {err}");
                std::process::exit(1);
            }
        }
        None => {
            quiet_on_closed_stdout();
            std::process::exit(commands::run_cli(&args))
        }
    }
}

/// An existing file (or `archive.zip::member`) rather than a subcommand name.
fn is_trace_path(arg: &str) -> bool {
    let (file, _member) = btf_core::format::zip::split_member_path(arg);
    std::path::Path::new(file).is_file()
}

/// `btfviewer info x | head`: when the reader closes the pipe, `println!`
/// panics; end quietly instead, like other command-line tools.
fn quiet_on_closed_stdout() {
    let default = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        if is_closed_stdout(info.payload()) {
            std::process::exit(0);
        }
        default(info);
    }));
}

fn is_closed_stdout(payload: &(dyn std::any::Any + Send)) -> bool {
    let text = payload
        .downcast_ref::<String>()
        .map(String::as_str)
        .or_else(|| payload.downcast_ref::<&str>().copied())
        .unwrap_or("");
    text.starts_with("failed printing to stdout") && text.contains("Broken pipe")
}

#[cfg(test)]
mod tests {
    #[test]
    fn only_a_closed_stdout_panic_is_silenced() {
        let closed: Box<dyn std::any::Any + Send> =
            Box::new("failed printing to stdout: Broken pipe (os error 32)".to_string());
        assert!(super::is_closed_stdout(closed.as_ref()));
        let other: Box<dyn std::any::Any + Send> = Box::new("index out of bounds");
        assert!(!super::is_closed_stdout(other.as_ref()));
    }
}
