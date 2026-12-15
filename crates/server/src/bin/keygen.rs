use anyhow::Context;
use common::keys::{KEY_FILE_NAME, encrypt_private_key};
use ed25519_dalek::SigningKey;
use std::fs::File;
use std::io::Write;

fn main() -> anyhow::Result<()> {
    let key_path = std::env::home_dir()
        .context("Failed to locate home directory")?
        .join(KEY_FILE_NAME);

    let passphrase = rpassword::prompt_password("请输入密钥文件密码：")?;
    let signing_key = SigningKey::from_bytes(&rand::random());
    let key_file = encrypt_private_key(&signing_key, &passphrase).map_err(anyhow::Error::msg)?;
    let json = serde_json::to_vec_pretty(&key_file)?;
    File::create_new(&key_path)
        .with_context(|| format!("Cannot create a new key file at '{}'", key_path.display()))?
        .write_all(&json)?;

    println!("密钥已保存到 {}", key_path.display());
    println!("请将以下公钥加入服务端 config.toml 的 [server] authorized_keys 列表");
    println!("{}", key_file.pub_key);

    Ok(())
}
