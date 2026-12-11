//! BN254 signing key loading for the counter router and nodes.

use anyhow::{Context, Result};
use commonware_avs_core::bn254::Bn254;
use commonware_avs_core::bn254::keystore::{is_encrypted_key_file, load_private_key};

/// Environment variable holding the password for an encrypted key file, used when no
/// `--key-password-file` is given.
pub const KEY_PASSWORD_ENV: &str = "BLS_KEY_PASSWORD";

/// Loads the BN254 signer from `key_file`: either a plaintext `{"privateKey": ...}`
/// file or an encrypted EigenLayer BLS keystore. For an encrypted keystore the
/// password is read from `password_file` (trailing newline stripped) if given, else
/// from the `BLS_KEY_PASSWORD` environment variable.
pub fn load_signer(key_file: &str, password_file: Option<&str>) -> Result<Bn254> {
    let password = if is_encrypted_key_file(key_file)? {
        Some(read_password(password_file)?)
    } else {
        // Logged with eprintln: key loading runs before the tracing subscriber is set up.
        if password_file.is_some() {
            eprintln!("warning: {key_file} is not encrypted; ignoring --key-password-file");
        }
        eprintln!(
            "warning: loading plaintext BLS key {key_file}; use an encrypted keystore outside development"
        );
        None
    };
    let key = load_private_key(key_file, password.as_deref())?;
    Bn254::new(key).context("invalid BLS private key")
}

fn read_password(password_file: Option<&str>) -> Result<String> {
    match password_file {
        Some(path) => {
            let contents = std::fs::read_to_string(path)
                .with_context(|| format!("could not read password file {path}"))?;
            Ok(contents.trim_end_matches(['\n', '\r']).to_string())
        }
        None => std::env::var(KEY_PASSWORD_ENV).with_context(|| {
            format!("key file is encrypted: pass --key-password-file or set {KEY_PASSWORD_ENV}")
        }),
    }
}
