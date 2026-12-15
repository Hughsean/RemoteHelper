//! RemoteHelper TCP 客户端库。
//!
//! 完成握手和身份验证后，通过 [`Client`] 在同一次登录的页面之间共享连接。

mod connection;
pub mod history;
mod mock;
mod requests;
mod server_pins;
mod state;

use common::crypto::CryptoSession;
use common::server_auth::ServerIdentity;
use tokio::net::TcpStream;

// ─── EncryptedConnection ────────────────────────────────────

/// 已建立加密会话的 TCP 连接。
///
/// 持有底层的 `TcpStream` 和 `CryptoSession`，
/// 通过 [`send`](EncryptedConnection::send) /
/// [`recv`](EncryptedConnection::recv) 方法进行加密通信。
pub struct EncryptedConnection {
    stream: TcpStream,
    crypto: CryptoSession,
    server_identity: ServerIdentity,
}

impl EncryptedConnection {
    async fn recv_history(
        self,
        mut buffer: Vec<u8>,
    ) -> Result<(Self, Vec<u8>, common::Response), String> {
        use tokio::io::AsyncReadExt;
        let mut conn = self;
        let len = conn.stream.read_u32().await.map_err(|e| e.to_string())? as usize;
        if !(16..=buffer.len().min(common::history_api::HISTORY_FRAME_LIMIT)).contains(&len) {
            return Err("无效的历史响应帧长度".into());
        }
        conn.stream
            .read_exact(&mut buffer[..len])
            .await
            .map_err(|e| e.to_string())?;
        // 连接与缓冲区一并移交，取消后不会被下一请求误用。
        tokio::task::spawn_blocking(move || {
            let plain = conn
                .crypto
                .decrypt(&buffer[..len])
                .map_err(|e| e.to_string())?;
            let response = serde_json::from_slice(&plain).map_err(|e| e.to_string())?;
            Ok((conn, buffer, response))
        })
        .await
        .map_err(|e| e.to_string())?
    }

    /// 本次握手已验证的服务端签名身份。
    pub fn server_identity(&self) -> &ServerIdentity {
        &self.server_identity
    }

    /// 加密并发送一个请求帧。
    ///
    /// 内部调用 [`common::transport::send_frame`]。
    pub async fn send(&mut self, req: &common::Request) -> Result<(), String> {
        common::transport::send_frame(&mut self.stream, &mut self.crypto, req)
            .await
            .map_err(|e| format!("Send failed: {}", e))
    }

    /// 接收并解密一个响应帧。
    ///
    /// `buf` 是复用缓冲区 —— 帧数据不能超过 `buf.len()` 字节。
    /// 内部调用 [`common::transport::recv_frame`]。
    pub async fn recv(&mut self, buf: &mut [u8]) -> Result<common::Response, String> {
        let frame_limit = buf.len().min(common::history_api::HISTORY_FRAME_LIMIT);
        match common::transport::recv_frame::<common::Response>(
            &mut self.stream,
            &mut self.crypto,
            &mut buf[..frame_limit],
        )
        .await
        .map_err(|e| format!("Receive failed: {}", e))?
        {
            common::transport::FrameResult::Message(resp) => Ok(resp),
            common::transport::FrameResult::Invalid(msg) => Err(msg),
            common::transport::FrameResult::Closed => Err("Connection closed".to_string()),
        }
    }
}

// ─── 公开 API 重导出 ────────────────────────────────────────

pub use common::keys::KeyFile;

pub use connection::{connect_verified, probe_server};
pub use ed25519_dalek::SigningKey;
pub use server_pins::{
    confirm_server_identity, list_server_pins, load_server_pin, rebind_server_identity,
};
pub use state::Client;
