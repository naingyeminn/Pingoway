use gateway_config::{CompiledCredential, CompiledSnapshot};
use sha2::{Digest, Sha256};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VerifyError {
    Missing,
    Malformed,
    UnknownKey,
    ConsumerNotAllowed,
    BadHash,
}

impl VerifyError {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Missing => "missing_key",
            Self::Malformed => "malformed_key",
            Self::UnknownKey => "unknown_key",
            Self::ConsumerNotAllowed => "consumer_not_allowed",
            Self::BadHash => "invalid_key",
        }
    }
}

/// Verify a presented API key against hashed credentials in the snapshot.
///
/// Key format: `pk_<env>_<prefix>_<secret>`. The prefix is only a lookup aid;
/// the full key is hashed and compared in constant time.
///
/// `allowed_consumers` is `None` when every credential is acceptable. An empty
/// slice means no consumer is allowed, which is what a route gated only by
/// catalog subscriptions uses when nobody has a grant.
pub fn verify<'a>(
    snapshot: &'a CompiledSnapshot,
    allowed_consumers: Option<&[String]>,
    key: &str,
) -> Result<&'a CompiledCredential, VerifyError> {
    if key.is_empty() {
        return Err(VerifyError::Missing);
    }
    let prefix = prefix_of(key).ok_or(VerifyError::Malformed)?;
    let credential = snapshot
        .find_credential(prefix)
        .ok_or(VerifyError::UnknownKey)?;

    let digest = Sha256::digest(key.as_bytes());
    let presented = hex::encode(digest);
    if !constant_time_eq(&presented, &credential.hash) {
        return Err(VerifyError::BadHash);
    }

    if let Some(allowed) = allowed_consumers {
        if !allowed
            .iter()
            .any(|consumer| consumer == &credential.consumer)
        {
            return Err(VerifyError::ConsumerNotAllowed);
        }
    }

    Ok(credential)
}

fn prefix_of(key: &str) -> Option<&str> {
    let mut parts = key.split('_');
    if parts.next()? != "pk" {
        return None;
    }
    let _environment = parts.next()?;
    let prefix = parts.next()?;
    let secret = parts.next()?;
    if prefix.is_empty() || secret.is_empty() || parts.next().is_some() {
        return None;
    }
    Some(prefix)
}

fn constant_time_eq(a: &str, b: &str) -> bool {
    let (a, b) = (a.as_bytes(), b.as_bytes());
    if a.len() != b.len() {
        return false;
    }
    let mut diff = 0u8;
    for (x, y) in a.iter().zip(b) {
        diff |= x ^ y;
    }
    diff == 0
}

#[cfg(test)]
mod tests {
    use super::*;
    use gateway_config::{compile_with_credentials, SpecBundle};

    fn snapshot(key: &str) -> CompiledSnapshot {
        let credential = CompiledCredential {
            consumer: "acme".into(),
            prefix: "abcd1234".into(),
            hash: hex::encode(Sha256::digest(key.as_bytes())),
            scopes: vec![],
        };
        compile_with_credentials(&SpecBundle::default(), "edge", 1, "now", &[credential]).unwrap()
    }

    #[test]
    fn accepts_matching_keys_for_allowed_consumers() {
        let key = "pk_live_abcd1234_secretsecretsecretsecret";
        let snapshot = snapshot(key);
        let credential = verify(&snapshot, None, key).unwrap();
        assert_eq!(credential.consumer, "acme");

        assert!(verify(&snapshot, Some(&["acme".to_string()]), key).is_ok());
        assert_eq!(
            verify(&snapshot, Some(&["other".to_string()]), key).unwrap_err(),
            VerifyError::ConsumerNotAllowed
        );
        assert_eq!(
            verify(&snapshot, Some(&[]), key).unwrap_err(),
            VerifyError::ConsumerNotAllowed
        );
    }

    #[test]
    fn rejects_wrong_and_malformed_keys() {
        let snapshot = snapshot("pk_live_abcd1234_secretsecretsecretsecret");
        assert_eq!(
            verify(&snapshot, None, "pk_live_abcd1234_wrong").unwrap_err(),
            VerifyError::BadHash
        );
        assert_eq!(
            verify(&snapshot, None, "not-a-key").unwrap_err(),
            VerifyError::Malformed
        );
        assert_eq!(
            verify(&snapshot, None, "").unwrap_err(),
            VerifyError::Missing
        );
        assert_eq!(
            verify(&snapshot, None, "pk_live_ffffffff_secret").unwrap_err(),
            VerifyError::UnknownKey
        );
    }
}
