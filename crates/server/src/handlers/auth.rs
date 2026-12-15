use crate::state::AppState;
use common::server_auth::{decode_base64, login_message};
use ed25519_dalek::{Signature, VerifyingKey};

/// 验证授权客户端对本次握手摘要和一次性挑战的签名。
pub fn verify_login(
    state: &AppState,
    public_key: &str,
    signature: &str,
    challenge: &[u8; 32],
    transcript_hash: &[u8; 32],
) -> bool {
    if !state
        .config
        .server
        .authorized_keys
        .iter()
        .any(|key| key == public_key)
    {
        return false;
    }
    let (Ok(key), Ok(signature)) = (decode_base64(public_key), decode_base64(signature)) else {
        return false;
    };
    let Ok(key) = VerifyingKey::from_bytes(&key) else {
        return false;
    };
    key.verify_strict(
        &login_message(challenge, transcript_hash),
        &Signature::from_bytes(&signature),
    )
    .is_ok()
}
