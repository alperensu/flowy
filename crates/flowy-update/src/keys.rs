//! Trusted update keys.
//!
//! Key rotation: generate the next key pair offline, add its public key as a
//! second `include_str!` entry in [`EMBEDDED_PUBLIC_KEYS`] and ship a release
//! signed with the *current* key. Once most installs run that release, sign
//! new releases with the new key and later drop the old entry. Signatures are
//! matched to a key by minisign key id, so both keys are accepted meanwhile.
//! A compromised key goes into [`REVOKED_PUBLIC_KEYS`] (builds then refuse it).

use minisign_verify::{PublicKey, Signature};

use crate::error::{Result, UpdateError};

/// Public keys accepted for update signatures, one minisign `.pub` text each.
/// Entries that are still the placeholder are skipped; if no real key
/// remains, verification fails with [`UpdateError::KeyNotConfigured`].
pub const EMBEDDED_PUBLIC_KEYS: &[&str] = &[include_str!("../keys/flowy-update.pub")];

/// Base64 key lines that must never be trusted. The first entry is the test
/// key that was briefly committed with its secret half (commit 1083644), so
/// its secret key is public in git history.
pub const REVOKED_PUBLIC_KEYS: &[&str] =
    &["RWR3Jh8sdcTTwusoEDRJiJs+8Q5Jv+SAlC6F9cXK/CMsZ3L0hKrLuF4z"];

const PLACEHOLDER_MARKER: &str = "PLACEHOLDER";

const fn contains(hay: &[u8], needle: &[u8]) -> bool {
    if needle.is_empty() || needle.len() > hay.len() {
        return false;
    }
    let mut i = 0;
    while i + needle.len() <= hay.len() {
        let mut j = 0;
        while j < needle.len() && hay[i + j] == needle[j] {
            j += 1;
        }
        if j == needle.len() {
            return true;
        }
        i += 1;
    }
    false
}

const fn embeds_revoked_key() -> bool {
    let mut k = 0;
    while k < EMBEDDED_PUBLIC_KEYS.len() {
        let mut r = 0;
        while r < REVOKED_PUBLIC_KEYS.len() {
            if contains(
                EMBEDDED_PUBLIC_KEYS[k].as_bytes(),
                REVOKED_PUBLIC_KEYS[r].as_bytes(),
            ) {
                return true;
            }
            r += 1;
        }
        k += 1;
    }
    false
}

// Build-time guard: a revoked (publicly known) key can never be embedded.
const _: () = assert!(
    !embeds_revoked_key(),
    "keys/flowy-update.pub contains a revoked update key"
);

/// `true` if `text` holds a revoked key.
pub fn is_revoked_public_key(text: &str) -> bool {
    REVOKED_PUBLIC_KEYS.iter().any(|r| text.contains(r))
}

fn is_placeholder(text: &str) -> bool {
    text.contains(PLACEHOLDER_MARKER)
}

/// Parses the configured keys. Revoked keys fail closed; placeholders are
/// skipped; at least one real key is required.
pub(crate) fn load_keys<S: AsRef<str>>(texts: &[S]) -> Result<Vec<PublicKey>> {
    let mut keys = Vec::new();
    for text in texts {
        let text = text.as_ref();
        if is_revoked_public_key(text) {
            return Err(UpdateError::KeyRevoked);
        }
        if is_placeholder(text) {
            continue;
        }
        keys.push(PublicKey::decode(text.trim()).map_err(|_| UpdateError::KeyNotConfigured)?);
    }
    if keys.is_empty() {
        return Err(UpdateError::KeyNotConfigured);
    }
    Ok(keys)
}

/// Picks the key whose id matches the signature.
pub(crate) fn key_for<'a>(keys: &'a [PublicKey], sig: &Signature) -> Option<&'a PublicKey> {
    keys.iter().find(|k| k.verify_stream(sig).is_ok())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn embedded_keys_are_not_revoked() {
        for k in EMBEDDED_PUBLIC_KEYS {
            assert!(!is_revoked_public_key(k));
        }
        assert!(!embeds_revoked_key());
    }

    #[test]
    fn revoked_and_placeholder_keys_are_refused() {
        let revoked = format!(
            "untrusted comment: minisign public key: C2D3C4752C1F2677\n{}\n",
            REVOKED_PUBLIC_KEYS[0]
        );
        assert!(matches!(
            load_keys(&[revoked]),
            Err(UpdateError::KeyRevoked)
        ));
        let placeholder = "untrusted comment: PLACEHOLDER\nPLACEHOLDER\n";
        assert!(matches!(
            load_keys(&[placeholder]),
            Err(UpdateError::KeyNotConfigured)
        ));
        assert!(contains(b"abcdef", b"cde") && !contains(b"abc", b"abcd"));
    }
}
