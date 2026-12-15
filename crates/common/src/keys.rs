//! Ed25519 密钥文件的加密存储与解密。
//!
//! 使用 Argon2id 从口令派生 AES-256-GCM 密钥，并将公钥作为附加认证数据。

use aes_gcm::{
    Aes256Gcm, Key, Nonce,
    aead::{Aead, KeyInit, Payload},
};
use argon2::{Algorithm, Argon2, Params, Version};
use base64::prelude::*;
use ed25519_dalek::SigningKey;
use serde::{Deserialize, Serialize};

pub const KEY_FILE_NAME: &str = "remotehelper-key.json";

#[derive(Serialize, Deserialize)]
enum KeyFormat {
    #[serde(rename = "argon2id-v1")]
    Argon2idV1,
}

fn build_cipher_from_passphrase(passphrase: &str, salt: &[u8]) -> Result<Aes256Gcm, String> {
    if passphrase.trim().is_empty() {
        return Err("Passphrase cannot be empty".into());
    }
    // argon2id-v1 固定使用 v19、19 MiB、2 轮、1 路和 32 字节输出。
    let params = Params::new(19 * 1024, 2, 1, Some(32)).expect("valid argon2id-v1 parameters");
    let mut key = Key::<Aes256Gcm>::default();
    Argon2::new(Algorithm::Argon2id, Version::V0x13, params)
        .hash_password_into(passphrase.as_bytes(), salt, &mut key[..])
        .map_err(|e| format!("Key derivation failed: {e}"))?;
    Ok(Aes256Gcm::new(&key))
}

#[derive(Serialize, Deserialize)]
pub struct KeyFile {
    format: KeyFormat,
    pub pub_key: String,
    pub enc_priv_key: String,
    pub salt: String,
    pub nonce: String,
}

/// 使用密码将 Ed25519 私钥加密并打包为 KeyFile。
pub fn encrypt_private_key(signing_key: &SigningKey, passphrase: &str) -> Result<KeyFile, String> {
    let salt: [u8; 16] = rand::random();
    let cipher = build_cipher_from_passphrase(passphrase, &salt)?;

    let nonce_bytes: [u8; 12] = rand::random();
    let nonce = Nonce::from(nonce_bytes);
    let pub_key = BASE64_STANDARD.encode(signing_key.verifying_key().to_bytes());
    let ciphertext = cipher
        .encrypt(
            &nonce,
            Payload {
                msg: signing_key.as_bytes(),
                aad: pub_key.as_bytes(),
            },
        )
        .map_err(|e| format!("Encryption failed: {e}"))?;

    Ok(KeyFile {
        format: KeyFormat::Argon2idV1,
        pub_key,
        enc_priv_key: BASE64_STANDARD.encode(ciphertext),
        salt: BASE64_STANDARD.encode(salt),
        nonce: BASE64_STANDARD.encode(nonce_bytes),
    })
}

/// 从加密的密钥文件和密码解密私钥
pub fn decrypt_private_key(key_file: &KeyFile, passphrase: &str) -> Result<SigningKey, String> {
    let salt = BASE64_STANDARD
        .decode(&key_file.salt)
        .map_err(|e| format!("Invalid salt format: {}", e))?;

    let nonce_bytes: [u8; 12] = BASE64_STANDARD
        .decode(&key_file.nonce)
        .map_err(|e| format!("Invalid nonce format: {}", e))?
        .try_into()
        .map_err(|_| "Invalid nonce length".to_string())?;

    let enc_priv_key = BASE64_STANDARD
        .decode(&key_file.enc_priv_key)
        .map_err(|e| format!("Invalid encrypted private key format: {}", e))?;

    let cipher = build_cipher_from_passphrase(passphrase, &salt)?;
    let nonce = Nonce::from(nonce_bytes);

    let plaintext = cipher
        .decrypt(
            &nonce,
            Payload {
                msg: &enc_priv_key,
                aad: key_file.pub_key.as_bytes(),
            },
        )
        .map_err(|_| "Incorrect passphrase or damaged key file".to_string())?;

    SigningKey::try_from(plaintext.as_slice()).map_err(|_| "Invalid private key length".into())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn key_file_round_trip_and_authentication() {
        let key = SigningKey::from_bytes(&[42; 32]);
        let password = " 测试 passphrase ";
        let file = encrypt_private_key(&key, password).unwrap();
        let mut json = serde_json::to_value(&file).unwrap();
        assert_eq!(json["format"], "argon2id-v1");
        let mut saved: KeyFile = serde_json::from_value(json.clone()).unwrap();
        let decrypted = decrypt_private_key(&saved, password).unwrap();
        assert_eq!(decrypted.as_bytes(), key.as_bytes());
        assert_eq!(
            saved.pub_key,
            BASE64_STANDARD.encode(key.verifying_key().to_bytes())
        );

        assert!(decrypt_private_key(&saved, "wrong password").is_err());
        saved.pub_key = BASE64_STANDARD.encode([0u8; 32]);
        assert!(decrypt_private_key(&saved, password).is_err());

        json.as_object_mut().unwrap().remove("format");
        assert!(serde_json::from_value::<KeyFile>(json).is_err());
    }

    #[test]
    fn rejects_blank_passphrase() {
        let key = SigningKey::from_bytes(&[42; 32]);
        assert!(encrypt_private_key(&key, "  ").is_err());
    }
}
