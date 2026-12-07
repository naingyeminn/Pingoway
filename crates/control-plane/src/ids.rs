//! Random identifier helpers shared by the API, BFF and Keycloak client code.

use rand::distr::Alphanumeric;
use rand::RngExt;

/// Random lower-case alphanumeric string.
///
/// Callers use this for API-key prefixes, credential ids, session keys and
/// secrets. Lower-case keeps ids usable as DNS labels and API-key components.
pub(crate) fn random_token(length: usize) -> String {
    rand::rng()
        .sample_iter(Alphanumeric)
        .take(length)
        .map(char::from)
        .collect::<String>()
        .to_ascii_lowercase()
}
