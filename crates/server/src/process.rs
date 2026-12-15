use crate::state::AppState;
use anyhow::{Context, Result};
use std::fs;
use tokio::process::{Child, Command};

fn spawn_with_log(exe: &str, args: &[String], name: &str) -> Result<Child> {
    fs::create_dir_all("logs")?;

    let log_path = format!("logs/{name}.log");
    if let Ok(metadata) = fs::metadata(&log_path)
        && metadata.len() > 10 * 1024 * 1024
    {
        let timestamp = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_millis();
        let backup_path = format!("logs/{name}.{timestamp}.log");
        tracing::info!(
            "轮转日志文件 {} -> {} (大小: {} MB)",
            log_path,
            backup_path,
            metadata.len() / (1024 * 1024)
        );
        let _ = fs::rename(&log_path, backup_path);
    }

    let file = fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(log_path)
        .context("无法创建日志文件")?;
    Ok(Command::new(exe)
        .args(args)
        .stdout(file.try_clone()?)
        .stderr(file)
        .spawn()?)
}

pub async fn start_service(state: &AppState, id: usize) -> Result<()> {
    let static_count = state.config.service.len();
    let config = if id < static_count {
        state.config.service[id].clone()
    } else {
        let dynamic = state.dynamic_services.read().await;
        dynamic
            .get(id - static_count)
            .cloned()
            .context("服务 ID 未找到")?
    };

    // 检查到登记期间持有同一把锁，避免并发启动同一个服务。
    let mut processes = state.service_processes.write().await;
    if let Some(child) = processes.get_mut(&id) {
        if child.try_wait()?.is_none() {
            tracing::info!("服务 ID {} ({}) 已在运行，跳过启动", id, config.description);
            return Ok(());
        }
        processes.remove(&id);
    }

    tracing::info!(
        "正在启动服务 ID {}: {} (自动启动: {:?})",
        id,
        config.description,
        config.auto_start
    );
    tracing::debug!(
        "服务配置 - 可执行文件: {}, 参数: {:?}",
        config.exe_path,
        config.args
    );

    let log_name = format!("service_id({})_{}", id, config.description);
    let mut child = spawn_with_log(&config.exe_path, &config.args, &log_name)
        .with_context(|| format!("无法生成系统服务: {}", config.description))?;

    let pid = child.id();

    if config.auto_start == crate::config::AutoStart::OneShot {
        tracing::info!(
            "OneShot 系统模式启动器已生成: {}（PID {:?}），开始监控其退出",
            config.description,
            pid
        );
        let desc = config.description;
        tokio::spawn(async move {
            match child.wait().await {
                Ok(status) => tracing::info!(
                    "OneShot 服务 {} PID {:?} 已退出，状态: {:?}",
                    desc,
                    pid,
                    status
                ),
                Err(e) => tracing::error!("等待 OneShot 服务 {} PID {:?} 时出错: {}", desc, pid, e),
            }
        });

        return Ok(());
    }

    tracing::info!("系统服务已生成，PID: {:?}", pid);

    processes.insert(id, child);

    tracing::info!("服务 ID {} ({}) 启动成功", id, config.description);

    Ok(())
}

pub async fn stop_service(state: &AppState, id: usize) -> Result<()> {
    let Some(mut child) = state.service_processes.write().await.remove(&id) else {
        return Ok(());
    };
    if !matches!(child.try_wait(), Ok(Some(_))) {
        child.kill().await.context("无法终止进程")?;
    }
    tracing::info!("服务 ID {id} 已停止");
    Ok(())
}

pub async fn restart_service(state: &AppState, id: usize) -> Result<()> {
    tracing::info!("正在重启服务 ID: {}", id);

    stop_service(state, id).await?;
    tracing::debug!("服务已停止，等待 500ms 后重启...");

    // 等待进程完全终止以避免端口冲突
    tokio::time::sleep(tokio::time::Duration::from_millis(500)).await;

    start_service(state, id).await?;
    tracing::info!("服务 ID {} 重启成功", id);
    Ok(())
}

pub async fn start_tunnel(state: &AppState) -> Result<()> {
    let config = &state.config.server;
    if !config.frpc_enabled {
        return Ok(());
    }

    tracing::info!("正在启动 frpc 隧道...");
    tracing::debug!(
        "frpc 隧道可执行文件: {}, 参数: {:?}",
        config.frpc_exe_path,
        config.frpc_args
    );

    let child = spawn_with_log(&config.frpc_exe_path, &config.frpc_args, "tunnel")
        .context("无法启动 frpc 隧道")?;
    tracing::info!("frpc 隧道已启动，PID: {:?}", child.id());
    *state.tunnel_process.lock().await = Some(child);
    Ok(())
}
