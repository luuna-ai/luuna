//! Sealing: every journal row that holds content is AES-256-GCM sealed under the key the app sent
//! in `hello`. Luuna keeps the key in memory for the connection and never writes it; the journal
//! records only its SHA-256, which binds a conversation to it.
//!
//! A sealed row is `nonce (12 bytes) || ciphertext || tag (16 bytes)`, with a random nonce per row
//! and AAD = `conversation_id` NUL `kind` NUL `sequence`, so a row cannot be moved to another
//! conversation, kind or position without failing to open.

use crate::{AgentError, Code};
use base64::Engine as _;
use ring::aead::{Aad, LessSafeKey, Nonce, UnboundKey, AES_256_GCM, NONCE_LEN};

/// A connection's seal key. The raw bytes are zeroed on drop.
pub struct SealKey {
    raw: [u8; 32],
    key: LessSafeKey,
    hash: String,
}

impl std::fmt::Debug for SealKey {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SealKey").field("hash", &self.hash).finish()
    }
}

impl Drop for SealKey {
    fn drop(&mut self) {
        zeroize::Zeroize::zeroize(&mut self.raw);
    }
}

impl SealKey {
    pub fn from_bytes(raw: [u8; 32]) -> Result<SealKey, AgentError> {
        let key = UnboundKey::new(&AES_256_GCM, &raw)
            .map_err(|_| AgentError::internal("cannot build the seal key"))?;
        Ok(SealKey {
            hash: crate::sha256_hex(&raw),
            key: LessSafeKey::new(key),
            raw,
        })
    }

    /// Decodes `hello.seal_key`: standard base64 of exactly 32 bytes.
    pub fn from_base64(text: &str) -> Result<SealKey, AgentError> {
        // The decoded bytes are zeroed when dropped, whatever the outcome.
        let bytes = zeroize::Zeroizing::new(
            base64::engine::general_purpose::STANDARD
                .decode(text.trim())
                .map_err(|_| AgentError::bad_request("seal_key must be base64"))?,
        );
        let raw: [u8; 32] = bytes
            .as_slice()
            .try_into()
            .map_err(|_| AgentError::bad_request("seal_key must be 32 bytes"))?;
        SealKey::from_bytes(raw)
    }

    /// Lowercase hex SHA-256 of the key: what a conversation is bound to.
    pub fn hash(&self) -> &str {
        &self.hash
    }

    fn aad(conversation_id: &str, kind: &str, seq: i64) -> Vec<u8> {
        format!("{conversation_id}\0{kind}\0{seq}").into_bytes()
    }

    pub fn seal(
        &self,
        conversation_id: &str,
        kind: &str,
        seq: i64,
        plaintext: &[u8],
    ) -> Result<Vec<u8>, AgentError> {
        let nonce_bytes = crate::random_bytes::<NONCE_LEN>()?;
        let mut buffer = plaintext.to_vec();
        self.key
            .seal_in_place_append_tag(
                Nonce::assume_unique_for_key(nonce_bytes),
                Aad::from(Self::aad(conversation_id, kind, seq)),
                &mut buffer,
            )
            .map_err(|_| AgentError::internal("sealing failed"))?;
        let mut out = Vec::with_capacity(NONCE_LEN + buffer.len());
        out.extend_from_slice(&nonce_bytes);
        out.extend_from_slice(&buffer);
        Ok(out)
    }

    pub fn open(
        &self,
        conversation_id: &str,
        kind: &str,
        seq: i64,
        sealed: &[u8],
    ) -> Result<Vec<u8>, AgentError> {
        if sealed.len() < NONCE_LEN + AES_256_GCM.tag_len() {
            return Err(AgentError::internal("a sealed row is truncated"));
        }
        let (nonce, body) = sealed.split_at(NONCE_LEN);
        let nonce = Nonce::try_assume_unique_for_key(nonce)
            .map_err(|_| AgentError::internal("a sealed row has a bad nonce"))?;
        let mut buffer = body.to_vec();
        let plain = self
            .key
            .open_in_place(
                nonce,
                Aad::from(Self::aad(conversation_id, kind, seq)),
                &mut buffer,
            )
            .map_err(|_| {
                AgentError::new(
                    Code::SealKeyMismatch,
                    "a journal row does not open with this seal key",
                )
            })?;
        Ok(plain.to_vec())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trip_and_binding() {
        let key = SealKey::from_bytes([7u8; 32]).unwrap();
        let sealed = key.seal("c1", "user", 3, b"hello canary").unwrap();
        assert!(!sealed.windows(6).any(|w| w == b"canary"));
        assert_eq!(key.open("c1", "user", 3, &sealed).unwrap(), b"hello canary");
        // Another row position, kind or conversation does not open.
        assert!(key.open("c1", "user", 4, &sealed).is_err());
        assert!(key.open("c1", "assistant", 3, &sealed).is_err());
        assert!(key.open("c2", "user", 3, &sealed).is_err());
        let other = SealKey::from_bytes([8u8; 32]).unwrap();
        assert_eq!(
            other.open("c1", "user", 3, &sealed).unwrap_err().code,
            Code::SealKeyMismatch
        );
        // A fresh nonce per row.
        assert_ne!(sealed, key.seal("c1", "user", 3, b"hello canary").unwrap());
    }

    #[test]
    fn base64_key_must_be_32_bytes() {
        let ok = base64::engine::general_purpose::STANDARD.encode([1u8; 32]);
        assert!(SealKey::from_base64(&ok).is_ok());
        let short = base64::engine::general_purpose::STANDARD.encode([1u8; 16]);
        assert_eq!(
            SealKey::from_base64(&short).unwrap_err().code,
            Code::BadRequest
        );
        assert_eq!(
            SealKey::from_base64("not base64!").unwrap_err().code,
            Code::BadRequest
        );
    }
}
