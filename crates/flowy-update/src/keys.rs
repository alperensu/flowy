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

/// Base64 key lines (minisign `.pub` second line) that must never be
/// trusted. Matching is on the decoded key id *or* key bytes, never on text.
/// The first entry is the test key that was briefly committed with its
/// secret half (commit 1083644), so its secret key is public in git history.
pub const REVOKED_PUBLIC_KEYS: &[&str] =
    &["RWR3Jh8sdcTTwusoEDRJiJs+8Q5Jv+SAlC6F9cXK/CMsZ3L0hKrLuF4z"];

const PLACEHOLDER_MARKER: &str = "PLACEHOLDER";

/// Decoded minisign public key: 2 bytes algorithm, 8 bytes key id, 32 bytes key.
type RawKey = [u8; 42];
const B64_KEY_LEN: usize = 56;

const fn b64_val(c: u8) -> i32 {
    match c {
        b'A'..=b'Z' => (c - b'A') as i32,
        b'a'..=b'z' => (c - b'a') as i32 + 26,
        b'0'..=b'9' => (c - b'0') as i32 + 52,
        b'+' => 62,
        b'/' => 63,
        _ => -1,
    }
}

/// Decodes exactly one 56-char base64 key in `b[start..end]`.
const fn decode_b64(b: &[u8], start: usize, end: usize) -> Option<RawKey> {
    if end < start || end - start != B64_KEY_LEN || end > b.len() {
        return None;
    }
    let mut out = [0u8; 42];
    let mut i = start;
    let mut o = 0;
    while i < end {
        let (w, x, y, z) = (
            b64_val(b[i]),
            b64_val(b[i + 1]),
            b64_val(b[i + 2]),
            b64_val(b[i + 3]),
        );
        if w < 0 || x < 0 || y < 0 || z < 0 {
            return None;
        }
        let n = ((w << 18) | (x << 12) | (y << 6) | z) as u32;
        out[o] = (n >> 16) as u8;
        out[o + 1] = (n >> 8) as u8;
        out[o + 2] = n as u8;
        o += 3;
        i += 4;
    }
    Some(out)
}

const fn is_space(c: u8) -> bool {
    matches!(c, b' ' | b'\t' | b'\r' | b'\n')
}

/// Decodes a single base64 key line (surrounding whitespace allowed).
const fn decode_line(b: &[u8], mut start: usize, mut end: usize) -> Option<RawKey> {
    while start < end && is_space(b[start]) {
        start += 1;
    }
    while end > start && is_space(b[end - 1]) {
        end -= 1;
    }
    decode_b64(b, start, end)
}

/// Decodes the key of a minisign `.pub` text (comment line + key line), or a
/// bare key line.
pub(crate) const fn decode_key(text: &str) -> Option<RawKey> {
    let b = text.as_bytes();
    let mut nl = 0;
    while nl < b.len() && b[nl] != b'\n' {
        nl += 1;
    }
    if nl >= b.len() {
        return decode_line(b, 0, b.len());
    }
    let start = nl + 1;
    let mut end = start;
    while end < b.len() && b[end] != b'\n' {
        end += 1;
    }
    decode_line(b, start, end)
}

const fn same(a: &RawKey, b: &RawKey, from: usize, to: usize) -> bool {
    let mut i = from;
    while i < to {
        if a[i] != b[i] {
            return false;
        }
        i += 1;
    }
    true
}

/// `true` if `key` shares its key id or its key bytes with a revoked key.
const fn is_revoked(key: &RawKey) -> bool {
    let mut r = 0;
    while r < REVOKED_PUBLIC_KEYS.len() {
        let bytes = REVOKED_PUBLIC_KEYS[r].as_bytes();
        if let Some(rev) = decode_line(bytes, 0, bytes.len())
            && (same(key, &rev, 2, 10) || same(key, &rev, 10, 42))
        {
            return true;
        }
        r += 1;
    }
    false
}

const fn embeds_revoked_key() -> bool {
    let mut k = 0;
    while k < EMBEDDED_PUBLIC_KEYS.len() {
        if let Some(key) = decode_key(EMBEDDED_PUBLIC_KEYS[k])
            && is_revoked(&key)
        {
            return true;
        }
        k += 1;
    }
    false
}

const fn revoked_list_decodes() -> bool {
    let mut r = 0;
    while r < REVOKED_PUBLIC_KEYS.len() {
        let bytes = REVOKED_PUBLIC_KEYS[r].as_bytes();
        if decode_line(bytes, 0, bytes.len()).is_none() {
            return false;
        }
        r += 1;
    }
    true
}

// Build-time guards: the revoked list is well-formed, and a revoked
// (publicly known) key id or key can never be embedded.
const _: () = assert!(
    revoked_list_decodes(),
    "REVOKED_PUBLIC_KEYS: malformed entry"
);
const _: () = assert!(
    !embeds_revoked_key(),
    "keys/flowy-update.pub contains a revoked update key"
);

/// `true` if `text` (a `.pub` file or a bare key line) decodes to a key whose
/// id or key bytes are revoked.
pub fn is_revoked_public_key(text: &str) -> bool {
    decode_key(text).is_some_and(|k| is_revoked(&k))
}

/// Parses the configured keys. Revoked keys and duplicate key ids fail
/// closed; placeholders are skipped; at least one real key is required.
pub(crate) fn load_keys<S: AsRef<str>>(texts: &[S]) -> Result<Vec<PublicKey>> {
    let mut keys = Vec::new();
    let mut ids: Vec<[u8; 8]> = Vec::new();
    for text in texts {
        let text = text.as_ref();
        let Some(raw) = decode_key(text) else {
            if text.contains(PLACEHOLDER_MARKER) {
                continue;
            }
            return Err(UpdateError::KeyNotConfigured);
        };
        if is_revoked(&raw) {
            return Err(UpdateError::KeyRevoked);
        }
        let mut id = [0u8; 8];
        id.copy_from_slice(&raw[2..10]);
        if ids.contains(&id) {
            return Err(UpdateError::KeyNotConfigured);
        }
        ids.push(id);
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

    const REV: &str = "RWR3Jh8sdcTTwusoEDRJiJs+8Q5Jv+SAlC6F9cXK/CMsZ3L0hKrLuF4z";

    fn fresh_pub() -> String {
        minisign::KeyPair::generate_unencrypted_keypair(minisign::KeyAlgorithm::Ed25519)
            .unwrap()
            .pk
            .to_box()
            .unwrap()
            .into_string()
    }

    fn encode(raw: &RawKey) -> String {
        const A: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
        raw.chunks(3)
            .flat_map(|c| {
                let n = (u32::from(c[0]) << 16) | (u32::from(c[1]) << 8) | u32::from(c[2]);
                [18, 12, 6, 0].map(|s| A[((n >> s) & 63) as usize] as char)
            })
            .collect()
    }

    #[test]
    fn embedded_keys_are_not_revoked() {
        for k in EMBEDDED_PUBLIC_KEYS {
            assert!(!is_revoked_public_key(k));
        }
        assert!(!embeds_revoked_key());
        assert!(revoked_list_decodes());
    }

    #[test]
    fn revocation_matches_decoded_id_or_key_not_text() {
        let rev = decode_line(REV.as_bytes(), 0, REV.len()).unwrap();
        assert_eq!(encode(&rev), REV);
        // Different comment / line endings / surrounding spaces: still revoked.
        assert!(is_revoked_public_key(&format!(
            "untrusted comment: x\r\n  {REV}  \r\n"
        )));
        assert!(is_revoked_public_key(REV));
        // Same key id, different key bytes.
        let mut same_id = decode_key(&fresh_pub()).unwrap();
        same_id[2..10].copy_from_slice(&rev[2..10]);
        assert!(is_revoked(&same_id));
        // Same key bytes, different key id.
        let mut same_key = rev;
        same_key[2..10].copy_from_slice(&[9; 8]);
        assert!(is_revoked(&same_key));
        let text = format!("untrusted comment: x\n{}\n", encode(&same_key));
        assert!(matches!(load_keys(&[text]), Err(UpdateError::KeyRevoked)));
        assert!(!is_revoked_public_key(&fresh_pub()));
    }

    #[test]
    fn revoked_placeholder_and_duplicate_keys_are_refused() {
        let revoked = format!("untrusted comment: minisign public key: C2D3C4752C1F2677\n{REV}\n");
        assert!(matches!(
            load_keys(&[revoked]),
            Err(UpdateError::KeyRevoked)
        ));
        let placeholder = "untrusted comment: PLACEHOLDER\nPLACEHOLDER\n";
        assert!(matches!(
            load_keys(&[placeholder]),
            Err(UpdateError::KeyNotConfigured)
        ));
        let k = fresh_pub();
        assert_eq!(load_keys(std::slice::from_ref(&k)).unwrap().len(), 1);
        assert!(matches!(
            load_keys(&[k.clone(), k]),
            Err(UpdateError::KeyNotConfigured)
        ));
        assert!(matches!(
            load_keys(&["untrusted comment: x\nnot-a-key\n"]),
            Err(UpdateError::KeyNotConfigured)
        ));
    }
}
