mod cleanup;
mod config;
mod handlers;
mod health;
mod history;
mod identity;
mod monitor;
mod process;
mod protocol;
mod server;
mod state;

use crate::config::{AppConfig, AutoStart};
use crate::state::AppState;
use anyhow::Context;
use std::net::SocketAddr;
use std::time::Duration;

#[tokio::main(flavor = "multi_thread", worker_threads = 4)]
async fn main() -> anyhow::Result<()> {
    if std::env::args_os()
        .nth(1)
        .is_some_and(|arg| arg == "--version" || arg == "-V")
    {
        println!(concat!(
            env!("CARGO_PKG_NAME"),
            " ",
            env!("CARGO_PKG_VERSION")
        ));
        return Ok(());
    }
    // 初始化 tracing
    #[cfg(debug_assertions)]
    let _guard = common::logging::tracing_init(Some("logs"), Some("server"), tracing::Level::DEBUG);
    #[cfg(not(debug_assertions))]
    let _guard = common::logging::tracing_init(Some("logs"), Some("server"), tracing::Level::INFO);

    tracing::info!("正在启动 RemoteHelper 服务器实例");

    let mut args = std::env::args_os().skip(1);
    let config_path = std::path::Path::new(config::CONFIG_PATH);
    if let Some(arg) = args.next() {
        #[cfg(windows)]
        let usage = "用法：--init-server-identity";
        #[cfg(unix)]
        let usage = "用法：--init-server-identity [服务账户标识]";
        anyhow::ensure!(arg == "--init-server-identity", "不支持的命令；{usage}");
        let reader = args
            .next()
            .map(|reader| {
                reader
                    .into_string()
                    .map_err(|_| anyhow::anyhow!("无效的服务账户标识"))
            })
            .transpose()?;
        anyhow::ensure!(args.next().is_none(), "{usage}");
        let identity = identity::initialize(config_path, reader.as_deref())?;
        println!("服务端公钥指纹：{}", identity.fingerprint());
        return Ok(());
    }
    let (config, config_bytes) = AppConfig::load()?;
    let identity = identity::load(config_path).context(
        "无法加载服务端身份。首次部署请运行 RemoteHelperServer --init-server-identity。已有部署请检查身份文件及其权限。",
    )?;
    tracing::info!(fingerprint = %identity.fingerprint(), "已加载服务端身份");

    let recorder = match history::Recorder::start(
        config.history.dir.clone(),
        history::RecorderOptions {
            enabled: config.history.enabled,
            seal_interval: Duration::from_secs(config.history.seal_interval_secs),
            retention_days: config.history.retention_days,
            retention_bytes: config.history.retention_bytes,
            compression_level: config.history.compression_level,
        },
    ) {
        Ok(recorder) => Some(recorder),
        Err(err) => {
            tracing::error!(%err, "无法启动历史记录器；实时监控仍可用");
            None
        }
    };
    let state = AppState::new(
        config.clone(),
        identity,
        recorder.as_ref().map(history::Recorder::handle),
        &config_bytes,
    );
    let monitor = state.monitor.spawn(state.history.clone());
    let result = match &monitor {
        Ok(_) => {
            // 可选硬件驱动初始化时，主机基础指标仍可开始采样。
            let _driver = std::thread::Builder::new()
                .name("hardware-driver".into())
                .spawn(|| {
                    if let Err(err) = hwlib::driver::init_driver() {
                        tracing::warn!(%err, "CPU 硬件传感器不可用");
                    }
                });
            tokio::select! {
                result = serve(&config, &state) => result,
                _ = shutdown_signal() => Ok(()),
            }
        }
        Err(err) => Err(anyhow::anyhow!("无法启动采样器：{err}")),
    };

    let monitor_result = match monitor {
        Ok(monitor) => monitor.stop(Duration::from_secs(5)).await,
        Err(_) => Ok(()),
    };
    let recorder_result = if let Some(recorder) = recorder {
        tokio::task::spawn_blocking(move || recorder.shutdown(Duration::from_secs(10)))
            .await
            .map_err(anyhow::Error::from)
            .and_then(|result| result.map_err(anyhow::Error::from))
    } else {
        Ok(())
    };
    if let Err(err) = &monitor_result {
        tracing::error!(%err, "采样器关闭失败");
    }
    if let Err(err) = &recorder_result {
        tracing::error!(%err, "历史记录器关闭失败");
    }

    tracing::info!("正在关闭，终止子进程...");
    cleanup::log_remaining_connections(&state);
    cleanup::terminate_services(&state).await;
    cleanup::terminate_tunnel(&state).await;
    result.and(monitor_result).and(recorder_result)
}

async fn serve(config: &AppConfig, state: &AppState) -> anyhow::Result<()> {
    health::wait_for_network(&config.server).await?;
    auto_start_services(state).await;
    if let Err(err) = process::start_tunnel(state).await {
        tracing::error!(%err, "启动 frpc 隧道失败");
    }
    let addr = SocketAddr::from(([0, 0, 0, 0], config.server.local_port));
    let listener = tokio::net::TcpListener::bind(addr).await?;
    tracing::info!("正在监听 {}", addr);
    run_accept_loop(listener, state.clone(), config.server.max_connections).await;
    Ok(())
}

async fn auto_start_services(state: &AppState) {
    for (id, svc) in state.config.service.iter().enumerate() {
        if svc.auto_start != AutoStart::None
            && let Err(e) = process::start_service(state, id).await
        {
            tracing::error!("自动启动服务失败 {} ({}): {}", id, svc.description, e);
        }
    }
}

async fn run_accept_loop(
    listener: tokio::net::TcpListener,
    state: AppState,
    max_connections: usize,
) {
    loop {
        match listener.accept().await {
            Ok((socket, addr)) => {
                let current = state
                    .active_connections
                    .load(std::sync::atomic::Ordering::Relaxed);
                if current >= max_connections {
                    tracing::warn!(
                        "连接数已达上限 ({}), 拒绝来自 {} 的连接",
                        max_connections,
                        addr
                    );
                    drop(socket);
                    continue;
                }

                tracing::info!(
                    "来自 {} 的新连接 ({}/{})",
                    addr,
                    current + 1,
                    max_connections
                );

                state
                    .active_connections
                    .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                let state = state.clone();
                tokio::spawn(async move {
                    server::handle_connection(socket, state).await;
                });
            }
            Err(e) => {
                tracing::error!("接受连接失败: {}", e);
            }
        }
    }
}

async fn shutdown_signal() {
    let ctrl_c = async {
        tokio::signal::ctrl_c()
            .await
            .expect("failed to install Ctrl+C handler");
    };

    #[cfg(unix)]
    let terminate = async {
        tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
            .expect("failed to install signal handler")
            .recv()
            .await;
    };

    #[cfg(not(unix))]
    let terminate = std::future::pending::<()>();

    tokio::select! {
        _ = ctrl_c => {},
        _ = terminate => {},
    }

    tracing::info!("收到信号，开始优雅关闭");
}
