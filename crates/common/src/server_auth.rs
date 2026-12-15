//! 服务端身份证明与客户端登录使用不同的签名域。
use std::fmt::Write as _;

use base64::prelude::*;
use ed25519_dalek::{Signature, Signer, SigningKey, VerifyingKey};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

pub const HANDSHAKE_MAX: usize = 1024;
pub const PROTOCOL_VERSION: u16 = 2;
const HELLO_DOMAIN: &[u8] = b"RemoteHelper server handshake v2\0";
const LOGIN_DOMAIN: &[u8] = b"RemoteHelper client login v2\0";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ServerIdentity {
    pub fingerprint: String,
    pub instance_id: [u8; 16],
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ServerProof {
    pub version: u16,
    pub instance_id: [u8; 16],
    pub public_key: String,
    pub signature: String,
}

pub fn decode_base64<const N: usize>(text: &str) -> anyhow::Result<[u8; N]> {
    BASE64_STANDARD
        .decode(text)?
        .try_into()
        .map_err(|_| anyhow::anyhow!("invalid decoded key, signature or challenge length"))
}

pub fn fingerprint(public_key: &[u8; 32]) -> String {
    sha256_hex(public_key)
}

pub fn sha256_bytes(bytes: &[u8]) -> [u8; 32] {
    Sha256::digest(bytes).into()
}

pub fn sha256_hex(bytes: &[u8]) -> String {
    let mut hex = String::with_capacity(64);
    for byte in sha256_bytes(bytes) {
        write!(hex, "{byte:02x}").expect("writing String cannot fail");
    }
    hex
}

/// 身份签名覆盖协议版本、双方临时公钥、服务端实例和长期公钥。
fn transcript(
    client: &[u8; 32],
    server: &[u8; 32],
    instance: &[u8; 16],
    signing_public: &[u8; 32],
) -> Vec<u8> {
    [
        HELLO_DOMAIN,
        &PROTOCOL_VERSION.to_be_bytes(),
        client,
        server,
        instance,
        signing_public,
    ]
    .concat()
}

impl ServerProof {
    pub fn sign(
        key: &SigningKey,
        instance_id: [u8; 16],
        client: &[u8; 32],
        server: &[u8; 32],
    ) -> (Self, [u8; 32]) {
        let public = key.verifying_key().to_bytes();
        let bytes = transcript(client, server, &instance_id, &public);
        let signature = key.sign(&bytes);
        (
            Self {
                version: PROTOCOL_VERSION,
                instance_id,
                public_key: BASE64_STANDARD.encode(public),
                signature: BASE64_STANDARD.encode(signature.to_bytes()),
            },
            sha256_bytes(&bytes),
        )
    }

    pub fn verify(
        &self,
        client: &[u8; 32],
        server: &[u8; 32],
    ) -> anyhow::Result<(ServerIdentity, [u8; 32])> {
        anyhow::ensure!(
            self.version == PROTOCOL_VERSION,
            "unsupported protocol version"
        );
        let public = decode_base64(&self.public_key)?;
        let signature = Signature::from_bytes(&decode_base64(&self.signature)?);
        let key = VerifyingKey::from_bytes(&public)?;
        let bytes = transcript(client, server, &self.instance_id, &public);
        key.verify_strict(&bytes, &signature)?;
        Ok((
            ServerIdentity {
                fingerprint: fingerprint(&public),
                instance_id: self.instance_id,
            },
            sha256_bytes(&bytes),
        ))
    }
}

/// 客户端签名同时绑定本次挑战与已验证的握手。
pub fn login_message(challenge: &[u8; 32], transcript_hash: &[u8; 32]) -> Vec<u8> {
    [
        LOGIN_DOMAIN,
        challenge.as_slice(),
        transcript_hash.as_slice(),
    ]
    .concat()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Handshake;

    #[test]
    fn proof_binds_keys_instance_and_protocol_version() {
        let key = SigningKey::from_bytes(&[8; 32]);
        let client = [1; 32];
        let server = [2; 32];
        let (mut proof, hash) = ServerProof::sign(&key, [3; 16], &client, &server);
        let (identity, calculated) = proof.verify(&client, &server).unwrap();
        assert_eq!(
            identity.fingerprint,
            fingerprint(key.verifying_key().as_bytes())
        );
        assert_eq!(hash, calculated);
        assert!(proof.verify(&[0; 32], &server).is_err());
        assert!(proof.verify(&client, &[0; 32]).is_err());
        proof.version = 1;
        assert!(proof.verify(&client, &server).is_err());
        proof.version = PROTOCOL_VERSION;
        proof.instance_id[0] ^= 1;
        assert!(proof.verify(&client, &server).is_err());
    }

    #[test]
    fn login_signature_is_bound_to_challenge_and_transcript() {
        let key = SigningKey::from_bytes(&[8; 32]);
        let msg = login_message(&[3; 32], &[4; 32]);
        let sig = key.sign(&msg);
        let verify = key.verifying_key();
        assert!(verify.verify_strict(&msg, &sig).is_ok());
        assert!(verify.verify_strict(&[3; 32], &sig).is_err());
        assert!(
            verify
                .verify_strict(&login_message(&[3; 32], &[5; 32]), &sig)
                .is_err()
        );
        assert!(
            verify
                .verify_strict(&login_message(&[4; 32], &[4; 32]), &sig)
                .is_err()
        );
    }

    #[test]
    fn handshake_requires_version_and_signed_proof() {
        for hello in [
            r#"{"ClientHello":{"public_key":"key"}}"#,
            r#"{"ServerHello":{"public_key":"key"}}"#,
            r#"{"ServerHello":{"public_key":"key","proof":null}}"#,
        ] {
            assert!(serde_json::from_str::<Handshake>(hello).is_err());
        }
    }
}
