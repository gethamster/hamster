//! One-time local gateway signing-key migration, before its process starts.
use super::{private_dir, private_file};
use anyhow::{Context, Result, ensure};
use base64::Engine as _;
use p384::pkcs8::{
    DecodePrivateKey, DecodePublicKey, EncodePrivateKey, EncodePublicKey, LineEnding,
};
use sha2::{Digest, Sha256};
use std::{fs, path::Path};

/// Preserve the retired signer offline and publish a complete P384 bundle together.
/// Only the known legacy Ed25519 encoding is migrated; corrupt material is refused.
pub(crate) fn refresh_signer(tls: &Path) -> Result<bool> {
    let jwt = tls.join("jwt");
    let retired = if jwt.exists() {
        let public = fs::read_to_string(jwt.join("public.pem"))?;
        if let Ok(key) = p384::PublicKey::from_public_key_pem(&public) {
            let private = fs::read_to_string(jwt.join("signing.pem"))?;
            ensure!(
                p384::SecretKey::from_pkcs8_pem(&private)?.public_key() == key,
                "local gateway signing keys do not match"
            );
            return Ok(false);
        }
        let encoded: String = public
            .lines()
            .filter(|line| !line.starts_with("---"))
            .collect();
        let der = base64::engine::general_purpose::STANDARD.decode(encoded)?;
        ensure!(
            der.len() == 44
                && der.starts_with(&[0x30, 0x2a, 0x30, 5, 6, 3, 0x2b, 0x65, 0x70, 3, 0x21, 0]),
            "local gateway signing key is neither P384 nor the supported legacy Ed25519 key"
        );
        let retired = tls.join(format!("retired-jwt-{:x}", Sha256::digest(&der)));
        ensure!(
            !retired.exists(),
            "retired local signing-key destination already exists"
        );
        Some(retired)
    } else {
        // Also completes an interrupted migration whose old directory was already
        // moved offline. Its retained copy is never overwritten or reactivated.
        None
    };
    let temporary = tempfile::Builder::new()
        .prefix("p384-jwt-")
        .tempdir_in(tls)?;
    private_dir(temporary.path())?;
    let key = p384::SecretKey::random(&mut p384::elliptic_curve::rand_core::OsRng);
    let public = key.public_key();
    let kid = Sha256::digest(public.to_public_key_der()?.as_bytes());
    let kid = kid[..16]
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect::<String>();
    private_file(
        &temporary.path().join("signing.pem"),
        key.to_pkcs8_pem(LineEnding::LF)?.as_bytes(),
    )?;
    private_file(
        &temporary.path().join("public.pem"),
        public.to_public_key_pem(LineEnding::LF)?.as_bytes(),
    )?;
    private_file(&temporary.path().join("kid"), kid.as_bytes())?;
    if let Some(retired) = &retired {
        fs::rename(&jwt, retired).context("preserving the retired local gateway signer")?;
    }
    // A crash between the two renames leaves the old bundle in its deterministic
    // backup, never mixed old/new files. Restore it if publication fails.
    if let Err(error) = fs::rename(temporary.path(), &jwt) {
        if let Some(retired) = &retired {
            fs::rename(retired, &jwt).context("restoring the retained gateway signer")?;
        }
        return Err(error.into());
    }
    fs::File::open(tls)?.sync_all()?;
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn p384_signer_is_preserved_and_mismatched_material_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        let jwt = dir.path().join("jwt");
        let key = p384::SecretKey::random(&mut p384::elliptic_curve::rand_core::OsRng);
        private_file(
            &jwt.join("public.pem"),
            key.public_key()
                .to_public_key_pem(LineEnding::LF)
                .unwrap()
                .as_bytes(),
        )
        .unwrap();
        private_file(
            &jwt.join("signing.pem"),
            key.to_pkcs8_pem(LineEnding::LF).unwrap().as_bytes(),
        )
        .unwrap();
        let before = fs::read(jwt.join("signing.pem")).unwrap();
        assert!(!refresh_signer(dir.path()).unwrap());
        assert_eq!(before, fs::read(jwt.join("signing.pem")).unwrap());
        let wrong = p384::SecretKey::random(&mut p384::elliptic_curve::rand_core::OsRng);
        private_file(
            &jwt.join("signing.pem"),
            wrong.to_pkcs8_pem(LineEnding::LF).unwrap().as_bytes(),
        )
        .unwrap();
        assert!(refresh_signer(dir.path()).is_err());
    }
    #[test]
    fn absent_signer_is_created_and_interrupted_retirement_stays_offline() {
        let dir = tempfile::tempdir().unwrap();
        let retained = dir.path().join("retired-jwt-recovery-evidence");
        private_file(&retained.join("signing.pem"), b"retained-only").unwrap();
        assert!(refresh_signer(dir.path()).unwrap());
        assert!(!refresh_signer(dir.path()).unwrap());
        assert_eq!(
            fs::read(retained.join("signing.pem")).unwrap(),
            b"retained-only"
        );
    }

    #[test]
    fn real_legacy_ed25519_signer_is_retired_without_reusing_it() {
        let dir = tempfile::tempdir().unwrap();
        let jwt = dir.path().join("jwt");
        private_dir(&jwt).unwrap();
        let openssl = if Path::new("/opt/homebrew/opt/openssl@3/bin/openssl").exists() {
            "/opt/homebrew/opt/openssl@3/bin/openssl"
        } else {
            "/usr/bin/openssl"
        };
        assert!(
            std::process::Command::new(openssl)
                .args(["genpkey", "-algorithm", "ED25519", "-out"])
                .arg(jwt.join("signing.pem"))
                .output()
                .unwrap()
                .status
                .success()
        );
        assert!(
            std::process::Command::new(openssl)
                .args(["pkey", "-in"])
                .arg(jwt.join("signing.pem"))
                .args(["-pubout", "-out"])
                .arg(jwt.join("public.pem"))
                .output()
                .unwrap()
                .status
                .success()
        );
        let old = fs::read(jwt.join("signing.pem")).unwrap();
        assert!(refresh_signer(dir.path()).unwrap());
        assert!(!refresh_signer(dir.path()).unwrap());
        let retired = fs::read_dir(dir.path())
            .unwrap()
            .map(|e| e.unwrap().path())
            .find(|p| {
                p.file_name()
                    .unwrap()
                    .to_string_lossy()
                    .starts_with("retired-jwt-")
            })
            .unwrap();
        assert_eq!(fs::read(retired.join("signing.pem")).unwrap(), old);
        assert_ne!(fs::read(jwt.join("signing.pem")).unwrap(), old);
    }
}
