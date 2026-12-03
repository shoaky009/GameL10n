//! Protect portable settings with an account key held by Keychain or Secret Service.
use std::{
    error::Error,
    fs::{self, OpenOptions},
    io::{self, Read},
    os::unix::fs::OpenOptionsExt,
    process::ExitCode,
};

use base64::{Engine, engine::general_purpose::STANDARD};
use keyring::{Entry, Error::NoEntry};
use ring::{
    aead::{AES_256_GCM, Aad, LessSafeKey, NONCE_LEN, Nonce, UnboundKey},
    rand::{SecureRandom, SystemRandom},
};
use serde::Deserialize;

const PREFIX: &str = "os-keyring-v1:";
type Result<T> = std::result::Result<T, Box<dyn Error>>;

fn account_key(create: bool) -> Result<LessSafeKey> {
    let entry = Entry::new("GameL10n", "settings-encryption-v1")?;
    let key = match entry.get_secret() {
        Err(NoEntry) if create => {
            // Concurrent first saves, even in different data directories, must share one key.
            let dir = std::env::home_dir().ok_or("missing home directory")?.join(
                if cfg!(target_os = "macos") {
                    "Library/Application Support/GameL10n"
                } else {
                    ".local/share/GameL10n"
                },
            );
            fs::create_dir_all(&dir)?;
            let lock = OpenOptions::new()
                .create(true)
                .truncate(false)
                .write(true)
                .mode(0o600)
                .open(dir.join(".credential-init.lock"))?;
            lock.lock()?;
            match entry.get_secret() {
                Err(NoEntry) => {
                    let mut new_key = vec![0u8; AES_256_GCM.key_len()];
                    SystemRandom::new().fill(&mut new_key)?;
                    entry.set_secret(&new_key)?;
                    new_key
                }
                other => other?,
            }
        }
        other => other?,
    };
    Ok(LessSafeKey::new(UnboundKey::new(&AES_256_GCM, &key)?))
}

#[derive(Deserialize)]
#[serde(rename_all = "lowercase")]
enum Operation {
    Protect,
    Unprotect,
}

#[derive(Deserialize)]
struct Request {
    operation: Operation,
    value: String,
}

fn transform(request: Request) -> Result<String> {
    match request.operation {
        Operation::Protect => {
            let key = account_key(true)?;
            let mut nonce = [0u8; NONCE_LEN];
            SystemRandom::new().fill(&mut nonce)?;
            let mut sealed = request.value.into_bytes();
            key.seal_in_place_append_tag(
                Nonce::assume_unique_for_key(nonce),
                Aad::from(PREFIX),
                &mut sealed,
            )?;
            let mut payload = nonce.to_vec();
            payload.extend_from_slice(&sealed);
            Ok(format!("{PREFIX}{}", STANDARD.encode(payload)))
        }
        Operation::Unprotect => {
            let encoded = request
                .value
                .strip_prefix(PREFIX)
                .ok_or("unknown credential format")?;
            let mut payload = STANDARD.decode(encoded)?;
            let (nonce, sealed) = payload
                .split_at_mut_checked(NONCE_LEN)
                .ok_or("invalid payload")?;
            let plain = account_key(false)?.open_in_place(
                Nonce::try_assume_unique_for_key(nonce)?,
                Aad::from(PREFIX),
                sealed,
            )?;
            Ok(std::str::from_utf8(plain)?.to_owned())
        }
    }
}

fn main() -> ExitCode {
    let result = serde_json::from_reader(io::stdin().lock().take(1 << 20))
        .map_err(Into::into)
        .and_then(transform);
    match result {
        Ok(value) => {
            println!("{}", serde_json::json!({"value":value}));
            ExitCode::SUCCESS
        }
        Err(_) => {
            eprintln!(
                "无法访问账户钥匙串或解密凭据。请解锁系统钥匙串，或重新输入密钥并仅在本次会话使用。"
            );
            ExitCode::FAILURE
        }
    }
}
