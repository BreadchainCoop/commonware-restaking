//! Loading BN254 private keys from key files.
//!
//! Two formats are accepted:
//!
//! - **Plaintext** (development only): `{"privateKey": "<decimal scalar>"}`.
//! - **Encrypted**: the EigenLayer BLS keystore written by `eigenlayer keys create
//!   --key-type bls` / eigensdk-go `KeyPair::SaveToFile`:
//!   `{"pubKey": "...", "crypto": {...}}`, where `crypto` is a Web3 Secret Storage v3
//!   object (scrypt or pbkdf2-hmac-sha256 KDF, aes-128-ctr, keccak256 MAC) whose
//!   plaintext is the 32-byte big-endian scalar.

use super::PrivateKey;
use aes::cipher::{KeyIvInit, StreamCipher};
use alloy_primitives::keccak256;
use anyhow::{Context, Result, anyhow, bail, ensure};
use ark_bn254::Fr;
use ark_ff::PrimeField;
use serde::Deserialize;
use std::{path::Path, str::FromStr};

type Aes128Ctr = ctr::Ctr128BE<aes::Aes128>;

/// The `crypto` section of a Web3 Secret Storage v3 keystore.
#[derive(Debug, Deserialize)]
struct CryptoJson {
    cipher: String,
    ciphertext: String,
    cipherparams: CipherParams,
    kdf: String,
    kdfparams: serde_json::Value,
    mac: String,
}

#[derive(Debug, Deserialize)]
struct CipherParams {
    iv: String,
}

#[derive(Debug, Deserialize)]
struct ScryptParams {
    dklen: usize,
    n: u64,
    p: u32,
    r: u32,
    salt: String,
}

#[derive(Debug, Deserialize)]
struct Pbkdf2Params {
    c: u32,
    dklen: usize,
    prf: String,
    salt: String,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct KeyFile {
    private_key: Option<String>,
    pub_key: Option<String>,
    crypto: Option<CryptoJson>,
}

/// Whether the key file at `path` is an encrypted keystore (and so needs a password).
pub fn is_encrypted_key_file(path: impl AsRef<Path>) -> Result<bool> {
    Ok(read_key_file(path.as_ref())?.crypto.is_some())
}

/// Loads a BN254 private key from a plaintext or encrypted key file (see the module docs).
///
/// `password` is required for an encrypted keystore and ignored for a plaintext one.
pub fn load_private_key(path: impl AsRef<Path>, password: Option<&str>) -> Result<PrivateKey> {
    let path = path.as_ref();
    let file = read_key_file(path)?;
    parse_key_file(file, password).with_context(|| format!("key file {}", path.display()))
}

/// Parses a BN254 private key from the JSON contents of a key file.
pub fn private_key_from_json(json: &str, password: Option<&str>) -> Result<PrivateKey> {
    let file: KeyFile = serde_json::from_str(json).context("could not parse key file JSON")?;
    parse_key_file(file, password)
}

fn read_key_file(path: &Path) -> Result<KeyFile> {
    let contents = std::fs::read_to_string(path)
        .with_context(|| format!("could not read key file {}", path.display()))?;
    serde_json::from_str(&contents)
        .with_context(|| format!("could not parse key file {}", path.display()))
}

fn parse_key_file(file: KeyFile, password: Option<&str>) -> Result<PrivateKey> {
    match (file.private_key, file.crypto) {
        (Some(_), Some(_)) => bail!("key file has both `privateKey` and `crypto`"),
        (Some(decimal), None) => {
            let fr = Fr::from_str(&decimal)
                .map_err(|_| anyhow!("`privateKey` is not a valid decimal scalar"))?;
            Ok(PrivateKey::from(fr))
        }
        (None, Some(crypto)) => {
            // Like eigensdk-go, require `pubKey` so an ECDSA keystore (same `crypto`
            // layout) is not silently decrypted as a BLS key.
            ensure!(
                file.pub_key.is_some_and(|k| !k.is_empty()),
                "encrypted key file has no `pubKey`; is it an ECDSA keystore?"
            );
            let password = password
                .ok_or_else(|| anyhow!("key file is encrypted but no password was given"))?;
            let secret = decrypt_v3(&crypto, password)?;
            ensure!(
                secret.len() == 32,
                "decrypted BLS key is {} bytes, expected 32",
                secret.len()
            );
            Ok(PrivateKey::from(Fr::from_be_bytes_mod_order(&secret)))
        }
        (None, None) => bail!("key file has neither `privateKey` nor `crypto`"),
    }
}

/// Decrypts a Web3 Secret Storage v3 `crypto` object.
fn decrypt_v3(crypto: &CryptoJson, password: &str) -> Result<Vec<u8>> {
    ensure!(
        crypto.cipher == "aes-128-ctr",
        "unsupported cipher {:?}",
        crypto.cipher
    );

    let derived = derive_key(crypto, password.as_bytes())?;
    let mut buf = hex::decode(&crypto.ciphertext).context("ciphertext is not hex")?;
    let mac = hex::decode(&crypto.mac).context("mac is not hex")?;
    let mut preimage = Vec::with_capacity(16 + buf.len());
    preimage.extend_from_slice(&derived[16..32]);
    preimage.extend_from_slice(&buf);
    ensure!(
        keccak256(&preimage).as_slice() == mac.as_slice(),
        "wrong password or corrupted key file (MAC mismatch)"
    );

    let iv = hex::decode(&crypto.cipherparams.iv).context("iv is not hex")?;
    let mut cipher = Aes128Ctr::new_from_slices(&derived[..16], &iv)
        .map_err(|_| anyhow!("iv must be 16 bytes, got {}", iv.len()))?;
    cipher.apply_keystream(&mut buf);
    Ok(buf)
}

fn derive_key(crypto: &CryptoJson, password: &[u8]) -> Result<[u8; 32]> {
    let mut derived = [0u8; 32];
    match crypto.kdf.as_str() {
        "scrypt" => {
            let p: ScryptParams = serde_json::from_value(crypto.kdfparams.clone())
                .context("invalid scrypt kdfparams")?;
            ensure!(p.dklen == 32, "unsupported dklen {}", p.dklen);
            ensure!(
                p.n > 1 && p.n.is_power_of_two(),
                "scrypt n must be a power of two, got {}",
                p.n
            );
            let log_n = p.n.trailing_zeros() as u8;
            let params = scrypt::Params::new(log_n, p.r, p.p, p.dklen)
                .map_err(|e| anyhow!("invalid scrypt params: {e}"))?;
            let salt = hex::decode(&p.salt).context("salt is not hex")?;
            scrypt::scrypt(password, &salt, &params, &mut derived)
                .map_err(|e| anyhow!("scrypt failed: {e}"))?;
        }
        "pbkdf2" => {
            let p: Pbkdf2Params = serde_json::from_value(crypto.kdfparams.clone())
                .context("invalid pbkdf2 kdfparams")?;
            ensure!(p.dklen == 32, "unsupported dklen {}", p.dklen);
            ensure!(p.prf == "hmac-sha256", "unsupported prf {:?}", p.prf);
            let salt = hex::decode(&p.salt).context("salt is not hex")?;
            pbkdf2::pbkdf2_hmac::<sha2::Sha256>(password, &salt, p.c, &mut derived);
        }
        other => bail!("unsupported kdf {other:?}"),
    }
    Ok(derived)
}

#[cfg(test)]
mod tests {
    use super::*;

    // Test vectors built independently (Python hashlib + `cryptography`), with the
    // construction checked against the Web3 Secret Storage spec vector. Scalar and
    // password are arbitrary test values.
    const SCALAR: &str =
        "4207313375066203519893419001398283839049536051289043516425108357713429391735";
    const PASSWORD: &str = "correct horse battery staple";

    const SCRYPT_KEYSTORE: &str = r#"{"pubKey": "E([1,2])", "crypto": {"cipher": "aes-128-ctr", "ciphertext": "00b110a60ecc438cee54b1dc74382083863ab6ce006c81b5950be64a5f00854b", "cipherparams": {"iv": "6465666768696a6b6c6d6e6f70717273"}, "kdf": "scrypt", "kdfparams": {"dklen": 32, "n": 1024, "p": 1, "r": 8, "salt": "000102030405060708090a0b0c0d0e0f101112131415161718191a1b1c1d1e1f"}, "mac": "7550688feed096bc395bb0c2961636d97e088edbf0f6c94fa7237a8c8afe706b"}}"#;

    const PBKDF2_KEYSTORE: &str = r#"{"pubKey": "E([1,2])", "crypto": {"cipher": "aes-128-ctr", "ciphertext": "db688510407562c61cc3e8273f6afd53436bb3814d231d23d480786df65f787e", "cipherparams": {"iv": "6465666768696a6b6c6d6e6f70717273"}, "kdf": "pbkdf2", "kdfparams": {"c": 1000, "dklen": 32, "prf": "hmac-sha256", "salt": "000102030405060708090a0b0c0d0e0f101112131415161718191a1b1c1d1e1f"}, "mac": "fe20ec5b59667196e7970f2d9fc93cfac3281f22d5887dd3c6c7308eb9ffc6f7"}}"#;

    fn expected() -> PrivateKey {
        PrivateKey::from(Fr::from_str(SCALAR).unwrap())
    }

    #[test]
    fn plaintext_key_file() {
        let json = format!(r#"{{"privateKey": "{SCALAR}"}}"#);
        assert_eq!(private_key_from_json(&json, None).unwrap(), expected());
        // A password is ignored for plaintext files.
        assert_eq!(private_key_from_json(&json, Some("x")).unwrap(), expected());
    }

    #[test]
    fn scrypt_keystore() {
        let key = private_key_from_json(SCRYPT_KEYSTORE, Some(PASSWORD)).unwrap();
        assert_eq!(key, expected());
    }

    #[test]
    fn pbkdf2_keystore() {
        let key = private_key_from_json(PBKDF2_KEYSTORE, Some(PASSWORD)).unwrap();
        assert_eq!(key, expected());
    }

    #[test]
    fn wrong_password_is_rejected() {
        let err = private_key_from_json(SCRYPT_KEYSTORE, Some("wrong")).unwrap_err();
        assert!(err.to_string().contains("MAC mismatch"), "{err}");
    }

    #[test]
    fn encrypted_without_password_is_rejected() {
        let err = private_key_from_json(PBKDF2_KEYSTORE, None).unwrap_err();
        assert!(err.to_string().contains("no password"), "{err}");
    }

    #[test]
    fn keystore_without_pub_key_is_rejected() {
        let json = PBKDF2_KEYSTORE.replace(r#""pubKey": "E([1,2])", "#, "");
        let err = private_key_from_json(&json, Some(PASSWORD)).unwrap_err();
        assert!(err.to_string().contains("pubKey"), "{err}");
    }

    #[test]
    fn web3_secret_storage_spec_vector_decrypts() {
        // pbkdf2 test vector from the Web3 Secret Storage definition.
        let crypto: CryptoJson = serde_json::from_str(
            r#"{"cipher": "aes-128-ctr", "cipherparams": {"iv": "6087dab2f9fdbbfaddc31a909735c1e6"}, "ciphertext": "5318b4d5bcd28de64ee5559e671353e16f075ecae9f99c7a79a38af5f869aa46", "kdf": "pbkdf2", "kdfparams": {"c": 262144, "dklen": 32, "prf": "hmac-sha256", "salt": "ae3cd4e7013836a3df6bd7241b12db061dbe2c6785853cce422d148a624ce0bd"}, "mac": "517ead924a9d0dc3124507e3393d175ce3ff7c1e96529c6c555ce9e51205e9b2"}"#,
        )
        .unwrap();
        let secret = decrypt_v3(&crypto, "testpassword").unwrap();
        assert_eq!(
            hex::encode(secret),
            "7a28b5ba57c53603b0b07b56bba752f7784bf506fa95edc395f5cf6c7514fe9d"
        );
    }
}
