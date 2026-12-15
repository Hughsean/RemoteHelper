//! 每次登录创建独立的客户端。克隆只共享同一次登录的连接和凭据。
use std::sync::Arc;

use common::server_auth::ServerIdentity;
use ed25519_dalek::SigningKey;
use tokio::sync::Mutex;

use crate::{
    EncryptedConnection,
    history::{CachePolicy, HistorySync},
};

#[derive(Clone)]
pub struct Client {
    pub(super) remote: Option<Arc<Remote>>,
}

pub(super) struct Remote {
    pub address: String,
    pub identity: ServerIdentity,
    pub signing_key: SigningKey,
    pub public_key: String,
    pub channel: Mutex<Channel>,
}

pub(super) struct Channel {
    pub connection: Option<EncryptedConnection>,
    pub buffer: Vec<u8>,
}

impl Client {
    pub fn new(
        address: String,
        connection: EncryptedConnection,
        signing_key: SigningKey,
        public_key: String,
    ) -> Self {
        Self {
            remote: Some(Arc::new(Remote {
                address,
                identity: connection.server_identity().clone(),
                signing_key,
                public_key,
                channel: Mutex::new(Channel {
                    connection: Some(connection),
                    buffer: vec![0; 65_536],
                }),
            })),
        }
    }

    /// 模拟会话不持有网络连接或密钥。
    pub fn mock() -> Self {
        Self { remote: None }
    }

    pub fn address(&self) -> Option<&str> {
        self.remote.as_ref().map(|remote| remote.address.as_str())
    }

    pub fn server_identity(&self) -> Option<&ServerIdentity> {
        self.remote.as_ref().map(|remote| &remote.identity)
    }

    pub fn public_key(&self) -> Option<&str> {
        self.remote
            .as_ref()
            .map(|remote| remote.public_key.as_str())
    }

    pub fn history_sync(&self, policy: CachePolicy) -> Option<Arc<HistorySync>> {
        let remote = self.remote.as_ref()?;
        HistorySync::from_verified(
            remote.address.clone(),
            &remote.identity,
            remote.signing_key.clone(),
            remote.public_key.clone(),
            policy,
        )
        .ok()
        .map(Arc::new)
    }
}
