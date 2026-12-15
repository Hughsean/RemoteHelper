//! 日志系统初始化。
//!
//! 提供统一的 `tracing` 初始化函数，支持同时输出到 stdout 和文件。

use tracing_appender::non_blocking::WorkerGuard;
use tracing_subscriber::{layer::SubscriberExt, util::SubscriberInitExt};

/// 初始化 tracing 日志系统。
///
/// # 参数
/// - `dir`: 可选的文件日志目录
/// - `file`: 可选的文件日志文件名
/// - `lvl`: 最低日志级别
///
/// # 返回值
/// 返回 `Some(WorkerGuard)` 如果启用了文件日志，否则返回 `None`。
/// 返回的 guard 必须保留以便后续同步缓冲区到文件。
#[must_use]
pub fn tracing_init(
    dir: Option<&str>,
    file: Option<&str>,
    lvl: tracing::Level,
) -> Option<WorkerGuard> {
    let timer = tracing_subscriber::fmt::time::OffsetTime::new(
        time::UtcOffset::current_local_offset().unwrap_or(time::UtcOffset::UTC),
        time::macros::format_description!("[hour]:[minute]:[second]:[subsecond digits:3]"),
    );

    let stdout_layer = tracing_subscriber::fmt::layer()
        .with_file(true)
        .with_line_number(true)
        .with_writer(std::io::stdout)
        .with_thread_ids(true)
        .with_timer(timer.clone())
        .with_target(false);

    let (file_layer, guard) = dir
        .zip(file)
        .map(|(dir, file)| {
            let appender = tracing_appender::rolling::Builder::new()
                .rotation(tracing_appender::rolling::Rotation::DAILY)
                .filename_prefix(file)
                .filename_suffix("log")
                .build(dir)
                .expect("failed to init log appender");
            let (writer, guard) = tracing_appender::non_blocking(appender);
            let layer = tracing_subscriber::fmt::layer()
                .with_file(true)
                .with_line_number(true)
                .with_ansi(false)
                .with_thread_ids(true)
                .with_target(false)
                .with_writer(writer)
                .with_timer(timer);
            (layer, guard)
        })
        .unzip();

    tracing_subscriber::registry()
        .with(stdout_layer)
        .with(file_layer)
        .with(tracing_subscriber::filter::LevelFilter::from_level(lvl))
        .init();
    guard
}
