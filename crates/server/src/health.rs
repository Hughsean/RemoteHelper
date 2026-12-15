//! 启动前等待网络。隧道端点能返回 HTTP 503 时，即可启动本地服务。

use crate::config::ServerConfig;
use reqwest::{Client, StatusCode};
use std::time::Duration;
use tokio::time::sleep;

pub(crate) async fn wait_for_network(config: &ServerConfig) -> anyhow::Result<()> {
    let delay = config.startup_delay_secs;
    let Some(url) = config.health_check_url.as_deref() else {
        if delay > 0 {
            tracing::info!("等待网络初始化 {delay} 秒");
            sleep(Duration::from_secs(delay)).await;
        }
        return Ok(());
    };

    let timeout = delay.max(3);
    let client = Client::builder()
        .timeout(Duration::from_secs(timeout))
        .build()?;

    let mut retry = 3;
    while !ready(&client, url).await {
        tracing::warn!("网络尚未就绪，{retry} 秒后重试");
        sleep(Duration::from_secs(retry)).await;
        retry = (retry * 2).min(timeout * 6);
    }
    tracing::info!("网络已就绪");
    Ok(())
}

async fn ready(client: &Client, url: &str) -> bool {
    client
        .get(url)
        .send()
        .await
        .is_ok_and(|response| response.status() == StatusCode::SERVICE_UNAVAILABLE)
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    #[tokio::test]
    async fn only_503_signals_tunnel_readiness() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/", listener.local_addr().unwrap());
        let server = tokio::spawn(async move {
            for status in ["200 OK", "503 Service Unavailable"] {
                let (mut socket, _) = listener.accept().await.unwrap();
                let mut request = [0; 1024];
                assert!(socket.read(&mut request).await.unwrap() > 0);
                let response =
                    format!("HTTP/1.1 {status}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n");
                socket.write_all(response.as_bytes()).await.unwrap();
            }
        });
        let client = Client::builder()
            .no_proxy()
            .timeout(Duration::from_secs(3))
            .build()
            .unwrap();
        assert!(!ready(&client, &url).await);
        assert!(ready(&client, &url).await);
        server.await.unwrap();
    }
}
