use crate::identity::ServerIdentity;
use anyhow::{Result, bail, ensure};
use base64::prelude::*;
use common::{
    Handshake,
    crypto::CryptoSession,
    server_auth::{HANDSHAKE_MAX, PROTOCOL_VERSION, decode_base64},
};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use x25519_dalek::PublicKey;

pub async fn perform_handshake(
    socket: &mut TcpStream,
    identity: &ServerIdentity,
) -> Result<(CryptoSession, [u8; 32])> {
    let peer_addr = socket.peer_addr().ok();
    tracing::info!(?peer_addr, "正在处理连接");
    let mut buf = [0u8; HANDSHAKE_MAX];
    let len = socket.read_u32().await? as usize;
    ensure!(
        (1..=HANDSHAKE_MAX).contains(&len),
        "Invalid handshake message size"
    );
    socket.read_exact(&mut buf[..len]).await?;
    let Handshake::ClientHello {
        public_key,
        version,
    } = serde_json::from_slice(&buf[..len])?
    else {
        bail!("Expected ClientHello");
    };
    ensure!(version == PROTOCOL_VERSION, "Unsupported protocol version");
    let client_public: [u8; 32] = decode_base64(&public_key)?;

    let (secret, server_public) = common::crypto::generate_ephemeral();
    let shared_secret = secret.diffie_hellman(&PublicKey::from(client_public));
    ensure!(
        shared_secret.to_bytes() != [0; 32],
        "Non-contributory client public key"
    );

    let (proof, transcript_hash) = identity.proof(&client_public, server_public.as_bytes());
    let response = serde_json::to_vec(&Handshake::ServerHello {
        public_key: BASE64_STANDARD.encode(server_public.as_bytes()),
        proof,
    })?;
    ensure!(
        response.len() <= HANDSHAKE_MAX,
        "Handshake message too large"
    );
    socket.write_u32(response.len() as u32).await?;
    socket.write_all(&response).await?;

    let crypto = CryptoSession::new(shared_secret.to_bytes(), true);
    Ok((crypto, transcript_hash))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use tokio::net::TcpListener;

    #[tokio::test]
    async fn rejects_legacy_and_unsupported_versions() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let identity = ServerIdentity::for_test();
        let (_, public) = common::crypto::generate_ephemeral();
        let key = BASE64_STANDARD.encode(public.as_bytes());
        for hello in [
            json!({ "ClientHello": { "public_key": key } }),
            json!({ "ClientHello": { "public_key": key, "history_versions": [1] } }),
            json!({ "ClientHello": { "public_key": key, "version": PROTOCOL_VERSION - 1 } }),
            json!({ "ClientHello": { "public_key": key, "version": PROTOCOL_VERSION + 1 } }),
        ] {
            let mut client = TcpStream::connect(listener.local_addr().unwrap())
                .await
                .unwrap();
            let (mut server, _) = listener.accept().await.unwrap();
            let bytes = serde_json::to_vec(&hello).unwrap();
            client.write_u32(bytes.len() as u32).await.unwrap();
            client.write_all(&bytes).await.unwrap();
            assert!(perform_handshake(&mut server, &identity).await.is_err());
        }
    }
}
