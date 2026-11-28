//! oxisort binary: parse arguments, run the pipeline (or `--undo`), map the
//! result to an exit code (0 ok, 1 some files failed, 2 usage error, 3
//! fatal, 130 SIGINT).

use std::panic::{AssertUnwindSafe, catch_unwind};
use std::process::ExitCode;

use oxisort::cli::Command;
use oxisort::exec::Stop;
use oxisort::logging::{HEADER, Logger, Progress};
use oxisort::undo::UndoError;

fn main() -> ExitCode {
    let args = match oxisort::cli::parse_from(std::env::args_os()) {
        Ok(a) => a,
        // clap prints help/version/usage errors itself and picks 0 or 2.
        Err(e) => e.exit(),
    };
    let mut command = match args.into_command() {
        Ok(c) => c,
        Err(e) => {
            eprintln!("oxisort: {e}");
            return ExitCode::from(2);
        }
    };
    // The raw command line goes into the journal header (lossless).
    let argv: Vec<std::ffi::OsString> = std::env::args_os().collect();
    match &mut command {
        Command::Sort(cfg) => cfg.argv = argv.clone(),
        Command::Undo(cfg) => cfg.argv = argv.clone(),
    }
    let (verbosity, progress_on, log_file) = command.console();
    let progress = if progress_on {
        Progress::enabled()
    } else {
        Progress::disabled()
    };
    let logger = match Logger::new(verbosity, progress.multi(), log_file) {
        Ok(l) => l,
        Err(e) => {
            let path = log_file.unwrap_or(std::path::Path::new("")).display();
            eprintln!("oxisort: cannot open log file {path}: {e}");
            return ExitCode::from(2);
        }
    };
    if let Err(e) = logger.install() {
        eprintln!("oxisort: cannot install logger: {e}");
        return ExitCode::from(3);
    }
    let shown: Vec<String> = argv
        .iter()
        .map(|a| a.to_string_lossy().into_owned())
        .collect();
    log::info!(target: HEADER, "oxisort {} run: {}", env!("CARGO_PKG_VERSION"), shown.join(" "));
    if let Err(e) = oxisort::signal::install() {
        log::warn!("Ctrl-C handling unavailable: {e}");
    }

    let stop = Stop::new();
    let result = catch_unwind(AssertUnwindSafe(|| match &command {
        Command::Sort(cfg) => match oxisort::run(cfg, &stop, &progress) {
            Ok(summary) => summary.exit_code(),
            Err(fatal) => {
                log::error!("{fatal}");
                3
            }
        },
        Command::Undo(cfg) => match oxisort::undo::run(cfg, &stop) {
            Ok(summary) => summary.exit_code(),
            Err(e @ UndoError::Usage(_)) => {
                log::error!("{e}");
                2
            }
            Err(e @ UndoError::Fatal(_)) => {
                log::error!("{e}");
                3
            }
        },
    }));
    let code = result.unwrap_or_else(|_| {
        log::error!("internal error (panic); see the message above");
        3
    });
    log::logger().flush();
    ExitCode::from(code)
}
