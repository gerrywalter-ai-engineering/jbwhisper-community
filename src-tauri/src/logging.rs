//! Structured logging.
//!
//! Logs go to stdout during development and to a daily-rotated file under
//! `<data_dir>/logs`. The file writer is non-blocking: an audio capture callback
//! must never stall on a disk write.

use tracing_appender::non_blocking::WorkerGuard;
use tracing_subscriber::layer::SubscriberExt;
use tracing_subscriber::util::SubscriberInitExt;
use tracing_subscriber::{fmt, EnvFilter, Layer};

use crate::config::LoggingConfig;
use crate::error::{AppError, Result};
use crate::paths::AppPaths;

/// Environment override for the filter, matching `RUST_LOG` semantics.
const FILTER_ENV: &str = "SB_LOG";

/// Dropping this stops the background log writer, so the caller must hold it
/// for the lifetime of the process.
#[derive(Debug)]
#[must_use = "dropping the guard stops the file writer"]
pub struct LoggingHandle {
    _file_guard: Option<WorkerGuard>,
}

pub fn init(paths: &AppPaths, config: &LoggingConfig) -> Result<LoggingHandle> {
    let filter = || {
        EnvFilter::try_from_env(FILTER_ENV)
            .or_else(|_| EnvFilter::try_new(&config.filter))
            .unwrap_or_else(|_| EnvFilter::new("info"))
    };

    let stdout_layer = fmt::layer()
        .with_target(true)
        .with_thread_ids(false)
        .with_ansi(true)
        .with_filter(filter());

    let mut file_guard = None;
    let file_layer = if config.to_file {
        std::fs::create_dir_all(&paths.logs_dir)
            .map_err(|source| AppError::io(&paths.logs_dir, source))?;

        let appender = tracing_appender::rolling::Builder::new()
            .rotation(tracing_appender::rolling::Rotation::DAILY)
            .filename_prefix("sb-interviewer")
            .filename_suffix("log")
            .max_log_files(config.max_files)
            .build(&paths.logs_dir)
            .map_err(|error| AppError::Internal(format!("could not open log file: {error}")))?;

        let (writer, guard) = tracing_appender::non_blocking(appender);
        file_guard = Some(guard);

        let layer = fmt::layer().with_writer(writer).with_ansi(false);
        Some(if config.json {
            layer.json().with_filter(filter()).boxed()
        } else {
            layer.with_filter(filter()).boxed()
        })
    } else {
        None
    };

    tracing_subscriber::registry()
        .with(stdout_layer)
        .with(file_layer)
        .init();

    tracing::info!(
        data_dir = %paths.data_dir.display(),
        to_file = config.to_file,
        "logging initialised"
    );

    Ok(LoggingHandle {
        _file_guard: file_guard,
    })
}
