use std::path::Path;

use anyhow::{anyhow, bail, Context};
use base64::engine::general_purpose::STANDARD;
use base64::Engine as _;
use ed25519_dalek::{Signature, VerifyingKey};
use gateway_config::SNAPSHOT_SIGNING_CONTEXT;

/// Largest snapshot the data plane will read into memory. Configurations are
/// small; a larger file is a mistake or a local denial-of-service attempt.
pub const MAX_SNAPSHOT_BYTES: u64 = 64 * 1024 * 1024;

/// Read a snapshot while refusing implausibly large files.
pub fn read_bounded(path: &Path) -> anyhow::Result<Vec<u8>> {
    let metadata =
        std::fs::metadata(path).with_context(|| format!("reading {}", path.display()))?;
    if metadata.len() > MAX_SNAPSHOT_BYTES {
        bail!(
            "snapshot {} is {} bytes, above the {} byte limit",
            path.display(),
            metadata.len(),
            MAX_SNAPSHOT_BYTES
        );
    }
    std::fs::read(path).with_context(|| format!("reading {}", path.display()))
}

/// Read a signed snapshot, verify the Ed25519 signature, and return the bytes.
///
/// The public-key file may contain several base64 keys, one per line or
/// whitespace separated. Accepting a set lets operators append a new key
/// before switching the signer, so rotation does not need a flag day.
pub fn verify_file(snapshot: &Path, signature: &Path, pubkey: &Path) -> anyhow::Result<Vec<u8>> {
    let bytes = read_bounded(snapshot)?;
    let signature = STANDARD
        .decode(
            std::fs::read_to_string(signature)
                .with_context(|| format!("reading {}", signature.display()))?
                .trim(),
        )
        .context("decoding snapshot signature")?;
    let keys = read_public_keys(pubkey)?;

    let signature = Signature::from_slice(&signature).context("invalid Ed25519 signature")?;

    let mut message = Vec::with_capacity(SNAPSHOT_SIGNING_CONTEXT.len() + bytes.len());
    message.extend_from_slice(SNAPSHOT_SIGNING_CONTEXT);
    message.extend_from_slice(&bytes);

    if keys
        .iter()
        .any(|key| key.verify_strict(&message, &signature).is_ok())
    {
        Ok(bytes)
    } else {
        bail!("snapshot signature does not match any trusted key")
    }
}

fn read_public_keys(path: &Path) -> anyhow::Result<Vec<VerifyingKey>> {
    let raw =
        std::fs::read_to_string(path).with_context(|| format!("reading {}", path.display()))?;
    let mut keys = Vec::new();
    for line in raw.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        for token in line.split_whitespace() {
            let decoded = STANDARD
                .decode(token)
                .context("decoding snapshot public key")?;
            let bytes: [u8; 32] = decoded
                .try_into()
                .map_err(|_| anyhow!("snapshot public key must be 32 bytes"))?;
            keys.push(VerifyingKey::from_bytes(&bytes).context("invalid Ed25519 public key")?);
        }
    }
    if keys.is_empty() {
        bail!("no public keys found in {}", path.display());
    }
    Ok(keys)
}

#[cfg(test)]
mod tests {
    use super::*;
    use ed25519_dalek::{Signer, SigningKey};
    use std::path::PathBuf;

    fn temp_dir(name: &str) -> PathBuf {
        let dir =
            std::env::temp_dir().join(format!("pingoway-signature-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn verifies_a_detached_signature_and_rejects_changes() {
        let dir = temp_dir("round-trip");
        let snapshot = dir.join("snapshot.json");
        let signature = dir.join("snapshot.json.sig");
        let public = dir.join("pgwctl.pub");
        let payload = b"{\"gateway\":\"edge\"}";
        std::fs::write(&snapshot, payload).unwrap();

        let signing = SigningKey::from_bytes(&[9u8; 32]);
        let other = SigningKey::from_bytes(&[3u8; 32]);
        let mut message = SNAPSHOT_SIGNING_CONTEXT.to_vec();
        message.extend_from_slice(payload);
        std::fs::write(
            &signature,
            STANDARD.encode(signing.sign(&message).to_bytes()),
        )
        .unwrap();
        // Two keys, one wrong and one right: the file is a trust set so a new
        // key can be added before the signer rotates.
        std::fs::write(
            &public,
            format!(
                "# rotation set\n{}\n{}\n",
                STANDARD.encode(other.verifying_key().to_bytes()),
                STANDARD.encode(signing.verifying_key().to_bytes())
            ),
        )
        .unwrap();

        assert_eq!(
            verify_file(&snapshot, &signature, &public).unwrap(),
            payload
        );

        std::fs::write(&snapshot, b"{\"gateway\":\"other\"}").unwrap();
        assert!(verify_file(&snapshot, &signature, &public).is_err());

        let _ = std::fs::remove_dir_all(&dir);
    }
}
