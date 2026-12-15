//! 建立加密连接，先验证服务端身份，再进行客户端签名认证。
use crate::EncryptedConnection;
use crate::server_pins::{canonical_address, load_server_pin};
use crate::state::Remote;
use base64::prelude::*;
use common::server_auth::{
    HANDSHAKE_MAX, PROTOCOL_VERSION, ServerIdentity, decode_base64, login_message,
};
use common::{Handshake, Request, Response, crypto::CryptoSession};
use ed25519_dalek::{Signer, SigningKey};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use x25519_dalek::PublicKey;

const HANDSHAKE_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(15);
type Result<T> = std::result::Result<T, String>;

/// 验证服务端签名，供用户核对指纹。探测时只发送临时公钥和协议版本。
pub async fn probe_server(address: &str) -> Result<ServerIdentity> {
    let (connection, _) =
        tokio::time::timeout(HANDSHAKE_TIMEOUT, negotiate(&canonical_address(address)?))
            .await
            .map_err(|_| "Server probe timed out")??;
    Ok(connection.server_identity)
}

fn check_pin(address: &str, fingerprint: &str) -> Result<()> {
    match load_server_pin(address)? {
        Some(pin) if pin == fingerprint => Ok(()),
        Some(_) => Err("Server pin changed; verify and rebind explicitly".into()),
        None => Err("Server fingerprint must be explicitly confirmed and saved".into()),
    }
}

impl Remote {
    pub(super) async fn reconnect(&self) -> Result<EncryptedConnection> {
        let address = canonical_address(&self.address)?;
        let pin = &self.identity.fingerprint;
        check_pin(&address, pin)?;
        authenticate(
            &address,
            pin,
            Some(self.identity.instance_id),
            Some(pin),
            &self.signing_key,
            &self.public_key,
        )
        .await
    }
}

/// 登录和独立同步均要求指定指纹与本机绑定、服务端签名身份一致。
pub async fn connect_verified(
    address: &str,
    fingerprint: &str,
    signing_key: &SigningKey,
    public_key: &str,
) -> Result<EncryptedConnection> {
    let address = canonical_address(address)?;
    check_pin(&address, fingerprint)?;
    authenticate_exact(
        &address,
        fingerprint,
        Some(fingerprint),
        signing_key,
        public_key,
    )
    .await
}

pub(crate) async fn authenticate_exact(
    address: &str,
    expected: &str,
    previous_pin: Option<&str>,
    signing_key: &SigningKey,
    public_key: &str,
) -> Result<EncryptedConnection> {
    authenticate(
        address,
        expected,
        None,
        previous_pin,
        signing_key,
        public_key,
    )
    .await
}

async fn authenticate(
    address: &str,
    expected: &str,
    instance: Option<[u8; 16]>,
    previous_pin: Option<&str>,
    signing_key: &SigningKey,
    public_key: &str,
) -> Result<EncryptedConnection> {
    tokio::time::timeout(HANDSHAKE_TIMEOUT, async {
        if decode_base64::<32>(public_key).map_err(|e| e.to_string())?
            != signing_key.verifying_key().to_bytes()
        {
            return Err("Client public key does not match the signing key".into());
        }
        let (mut connection, hash) = negotiate(address).await?;
        if connection.server_identity().fingerprint != expected {
            return Err("Server fingerprint changed; verify and rebind explicitly".into());
        }
        if instance.is_some_and(|id| id != connection.server_identity().instance_id) {
            return Err("Server instance changed; please login again".into());
        }
        connection.send(&Request::GetChallenge).await?;
        let mut buf = [0u8; 4096];
        let challenge = match connection.recv(&mut buf).await? {
            Response::Challenge(challenge) => {
                decode_base64::<32>(&challenge).map_err(|e| e.to_string())?
            }
            Response::Error(e) => return Err(format!("Server rejected challenge request: {e}")),
            _ => return Err("Unexpected challenge response".into()),
        };
        if load_server_pin(address)?.as_deref() != previous_pin {
            return Err("Server binding changed before authentication".into());
        }
        let request = Request::Login {
            public_key: public_key.into(),
            signature: BASE64_STANDARD.encode(
                signing_key
                    .sign(&login_message(&challenge, &hash))
                    .to_bytes(),
            ),
        };
        connection.send(&request).await?;
        match connection.recv(&mut buf).await? {
            Response::Ok => {
                if load_server_pin(address)?.as_deref() != previous_pin {
                    return Err("Server binding changed during authentication".into());
                }
                Ok(connection)
            }
            Response::Error(e) => Err(format!("Login failed: {e}")),
            _ => Err("Unexpected response during login".into()),
        }
    })
    .await
    .map_err(|_| "Server login timed out")?
}

async fn negotiate(address: &str) -> Result<(EncryptedConnection, [u8; 32])> {
    let mut stream = TcpStream::connect(address)
        .await
        .map_err(|e| format!("Failed to connect to server: {e}"))?;
    stream.set_nodelay(true).map_err(|e| e.to_string())?;
    let (secret, client_public) = common::crypto::generate_ephemeral();
    let bytes = serde_json::to_vec(&Handshake::ClientHello {
        public_key: BASE64_STANDARD.encode(client_public.as_bytes()),
        version: PROTOCOL_VERSION,
    })
    .map_err(|e| e.to_string())?;
    if bytes.len() > HANDSHAKE_MAX {
        return Err("Handshake message too large".into());
    }
    stream
        .write_u32(bytes.len() as u32)
        .await
        .map_err(|e| e.to_string())?;
    stream.write_all(&bytes).await.map_err(|e| e.to_string())?;
    let len = stream.read_u32().await.map_err(|e| e.to_string())? as usize;
    if !(1..=HANDSHAKE_MAX).contains(&len) {
        return Err("Invalid handshake message size".into());
    }
    let mut buf = [0u8; HANDSHAKE_MAX];
    stream
        .read_exact(&mut buf[..len])
        .await
        .map_err(|e| e.to_string())?;
    let hello = serde_json::from_slice::<Handshake>(&buf[..len]).map_err(|e| e.to_string())?;
    let Handshake::ServerHello { public_key, proof } = hello else {
        return Err("Expected ServerHello".into());
    };
    let server_public = decode_base64::<32>(&public_key).map_err(|e| e.to_string())?;
    let (server_identity, hash) = proof
        .verify(client_public.as_bytes(), &server_public)
        .map_err(|e| format!("Invalid signed server handshake: {e}"))?;
    let shared = secret.diffie_hellman(&PublicKey::from(server_public));
    if shared.to_bytes() == [0; 32] {
        return Err("Non-contributory server public key".into());
    }
    Ok((
        EncryptedConnection {
            stream,
            crypto: CryptoSession::new(shared.to_bytes(), false),
            server_identity,
        },
        hash,
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use common::server_auth::{ServerProof, fingerprint};
    use ed25519_dalek::{Signature, VerifyingKey};
    use tokio::net::TcpListener;

    enum Reply {
        Signed,
        Unsigned,
        WrongTranscript,
    }

    fn test_server_key() -> SigningKey {
        SigningKey::from_bytes(&[5; 32])
    }

    async fn mock_server(listener: TcpListener, reply: Reply, expect_client_auth: bool) {
        let (mut stream, _) = listener.accept().await.unwrap();
        let len = stream.read_u32().await.unwrap() as usize;
        assert!(len <= HANDSHAKE_MAX);
        let mut bytes = vec![0u8; len];
        stream.read_exact(&mut bytes).await.unwrap();
        let Handshake::ClientHello {
            public_key,
            version,
        } = serde_json::from_slice(&bytes).unwrap()
        else {
            panic!("缺少客户端问候")
        };
        assert_eq!(version, PROTOCOL_VERSION);
        let client_key = decode_base64::<32>(&public_key).unwrap();
        let (secret, ephemeral) = common::crypto::generate_ephemeral();
        let signed_client = match reply {
            Reply::WrongTranscript => [1; 32],
            _ => client_key,
        };
        let (proof, digest) = ServerProof::sign(
            &test_server_key(),
            [7; 16],
            &signed_client,
            ephemeral.as_bytes(),
        );
        let public_key = BASE64_STANDARD.encode(ephemeral.as_bytes());
        let reply = match reply {
            Reply::Unsigned => serde_json::to_vec(&serde_json::json!({
                "ServerHello": { "public_key": public_key }
            })),
            _ => serde_json::to_vec(&Handshake::ServerHello { public_key, proof }),
        }
        .unwrap();
        stream.write_u32(reply.len() as u32).await.unwrap();
        stream.write_all(&reply).await.unwrap();
        if !expect_client_auth {
            let mut byte = [0];
            assert_eq!(
                stream.read(&mut byte).await.unwrap(),
                0,
                "不受信的服务端不能收到客户端凭证"
            );
            return;
        }
        let mut crypto = CryptoSession::new(
            secret
                .diffie_hellman(&PublicKey::from(client_key))
                .to_bytes(),
            true,
        );
        let mut buf = [0; 4096];
        use common::transport::{FrameResult, recv_frame, send_frame};
        assert!(matches!(
            recv_frame::<Request>(&mut stream, &mut crypto, &mut buf)
                .await
                .unwrap(),
            FrameResult::Message(Request::GetChallenge)
        ));
        let challenge = [9; 32];
        send_frame(
            &mut stream,
            &mut crypto,
            &Response::Challenge(BASE64_STANDARD.encode(challenge)),
        )
        .await
        .unwrap();
        let request = recv_frame::<Request>(&mut stream, &mut crypto, &mut buf)
            .await
            .unwrap();
        let FrameResult::Message(Request::Login {
            public_key,
            signature,
        }) = request
        else {
            panic!("缺少登录请求")
        };
        let key = VerifyingKey::from_bytes(&decode_base64(&public_key).unwrap()).unwrap();
        key.verify_strict(
            &login_message(&challenge, &digest),
            &Signature::from_bytes(&decode_base64(&signature).unwrap()),
        )
        .unwrap();
        send_frame(&mut stream, &mut crypto, &Response::Ok)
            .await
            .unwrap();
    }

    #[tokio::test]
    async fn probing_does_not_log_in_or_trust_an_unconfirmed_server() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap().to_string();
        let task = tokio::spawn(mock_server(listener, Reply::Signed, false));
        let identity = probe_server(&address).await.unwrap();
        assert_eq!(identity.instance_id, [7; 16]);
        assert_eq!(
            identity.fingerprint,
            fingerprint(test_server_key().verifying_key().as_bytes())
        );
        task.await.unwrap();

        let client = SigningKey::from_bytes(&[4; 32]);
        let public = BASE64_STANDARD.encode(client.verifying_key().as_bytes());
        let result = connect_verified(&address, &identity.fingerprint, &client, &public).await;
        assert!(result.is_err_and(|e| e.contains("explicitly confirmed")));
    }

    #[tokio::test]
    async fn verifies_identity_before_sending_client_credentials() {
        let client = SigningKey::from_bytes(&[4; 32]);
        let public = BASE64_STANDARD.encode(client.verifying_key().as_bytes());
        let actual = fingerprint(test_server_key().verifying_key().as_bytes());
        let wrong = "0".repeat(64);
        for (reply, pin, instance, succeeds) in [
            (Reply::Signed, &wrong, None, false),
            (Reply::Unsigned, &actual, None, false),
            (Reply::WrongTranscript, &actual, None, false),
            (Reply::Signed, &actual, Some([8; 16]), false),
            (Reply::Signed, &actual, Some([7; 16]), true),
            (Reply::Signed, &actual, None, true),
        ] {
            let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let address = listener.local_addr().unwrap().to_string();
            let task = tokio::spawn(mock_server(listener, reply, succeeds));
            let result = authenticate(&address, pin, instance, None, &client, &public).await;
            assert_eq!(result.is_ok(), succeeds, "{:?}", result.err());
            task.await.unwrap();
        }
    }
}
