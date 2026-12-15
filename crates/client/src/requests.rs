//! 同一登录会话的实时请求串行发送，历史同步使用独立连接。
use std::time::Duration;

use common::{PathItem, Request, Response};
use tokio::time::timeout;

use crate::Client;

impl Client {
    pub async fn send_request(&self, req: Request) -> Result<Response, String> {
        if matches!(req, Request::History(_)) {
            return Err("History requests require a dedicated verified connection".into());
        }
        let Some(remote) = &self.remote else {
            return Ok(match req {
                Request::GetStatus { interval_ms } => Response::Status(
                    crate::mock::generate_mock_system_info(interval_ms.unwrap_or(1_000) as u32),
                ),
                Request::ListServices => Response::Services(vec![]),
                Request::QueryPath { .. } => Response::PathSuggestions(vec![]),
                _ => Response::Ok,
            });
        };

        let mut channel = remote.channel.lock().await;
        let mut retry = false;
        loop {
            // 完成整个往返才归还连接。取消或超时会丢弃它，避免误读上次响应。
            let mut conn = match channel.connection.take() {
                Some(conn) => conn,
                None => remote.reconnect().await?,
            };
            let result = timeout(Duration::from_secs(5), async {
                conn.send(&req).await?;
                conn.recv(&mut channel.buffer).await
            })
            .await
            .map_err(|_| {
                if retry {
                    "Retry request timed out"
                } else {
                    "Request timed out"
                }
            })?;
            match result {
                Ok(response) => {
                    channel.connection = Some(conn);
                    return Ok(response);
                }
                // 写操作可能已完成，响应丢失时只允许重试一次只读请求。
                Err(error)
                    if !retry
                        && matches!(
                            req,
                            Request::GetStatus { .. }
                                | Request::ListServices
                                | Request::QueryPath { .. }
                        ) =>
                {
                    tracing::warn!(%error, "读取请求失败，正在重新连接");
                    retry = true;
                }
                Err(error) => return Err(error),
            }
        }
    }

    pub async fn query_path(&self, path: String) -> Result<Vec<PathItem>, String> {
        match self.send_request(Request::QueryPath { path }).await? {
            Response::PathSuggestions(items) => Ok(items),
            Response::Error(e) => Err(e),
            _ => Err("Unexpected response".to_string()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{EncryptedConnection, SigningKey};
    use common::{
        crypto::CryptoSession,
        server_auth::ServerIdentity,
        transport::{FrameResult, recv_frame},
    };
    use std::sync::Arc;
    use tokio::net::{TcpListener, TcpStream};

    #[tokio::test]
    async fn cancelling_a_request_discards_the_connection_and_demo_is_independent() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let (stream, server) = tokio::join!(TcpStream::connect(address), listener.accept());
        let (mut server, _) = server.unwrap();
        let client = Client::new(
            address.to_string(),
            EncryptedConnection {
                stream: stream.unwrap(),
                crypto: CryptoSession::new([3; 32], false),
                server_identity: ServerIdentity {
                    fingerprint: "a".repeat(64),
                    instance_id: [7; 16],
                },
            },
            SigningKey::from_bytes(&[4; 32]),
            "test-key".into(),
        );
        let remote = client.remote.as_ref().unwrap();
        let weak = Arc::downgrade(remote);
        let request = client.clone();
        let task = tokio::spawn(async move { request.send_request(Request::ListServices).await });
        // 已经发出请求，但服务端尚未应答。
        let mut crypto = CryptoSession::new([3; 32], true);
        let message = recv_frame::<Request>(&mut server, &mut crypto, &mut [0; 128])
            .await
            .unwrap();
        assert!(matches!(
            message,
            FrameResult::Message(Request::ListServices)
        ));
        assert!(remote.channel.try_lock().is_err());
        let demo = Client::mock();
        assert!(demo.public_key().is_none());
        assert!(demo.server_identity().is_none());
        assert!(demo.history_sync(Default::default()).is_none());
        assert!(demo.query_path("test".into()).await.unwrap().is_empty());

        task.abort();
        assert!(task.await.unwrap_err().is_cancelled());
        assert!(remote.channel.lock().await.connection.is_none());
        drop(client);
        assert!(weak.upgrade().is_none());
    }
}
