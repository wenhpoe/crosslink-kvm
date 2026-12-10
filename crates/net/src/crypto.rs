use chacha20poly1305::{
    aead::{Aead, KeyInit},
    ChaCha20Poly1305, Nonce,
};
use hkdf::Hkdf;
use hmac::{Hmac, Mac};
use rand::rngs::OsRng;
use rand::RngCore;
use sha2::{Digest, Sha256};
use thiserror::Error;
use x25519_dalek::{PublicKey, StaticSecret};

type HmacSha256 = Hmac<Sha256>;

#[derive(Debug, Error)]
pub enum CryptoError {
    #[error("AEAD encryption failed")]
    EncryptFailed,
    #[error("AEAD decryption failed (corrupted frame or tampered ciphertext)")]
    DecryptFailed,
    #[error("invalid authentication proof (wrong PIN or mismatched session)")]
    AuthFailed,
    #[error("key derivation failed")]
    KdfFailed,
    #[error("nonce counter overflow; reconnect required")]
    NonceOverflow,
}

/// Generate a random 32-byte nonce.
pub fn random_nonce32() -> [u8; 32] {
    let mut buf = [0u8; 32];
    OsRng.fill_bytes(&mut buf);
    buf
}

/// Generate an ephemeral X25519 keypair.
pub fn generate_ephemeral_keypair() -> (StaticSecret, [u8; 32]) {
    let secret = StaticSecret::random_from_rng(OsRng);
    let public = PublicKey::from(&secret);
    (secret, *public.as_bytes())
}

/// Compute a short human-readable device fingerprint (e.g. `A1B2-C3D4-E5F6-0718`).
pub fn compute_fingerprint(device_id: &str) -> String {
    let hash = Sha256::digest(device_id.as_bytes());
    let hex_str = hex::encode_upper(&hash[..8]);
    format!(
        "{}-{}-{}-{}",
        &hex_str[0..4],
        &hex_str[4..8],
        &hex_str[8..12],
        &hex_str[12..16]
    )
}

/// Transcript hash tying together ephemeral public keys and nonces so both sides
/// prove possession of the shared PIN over the exact Diffie-Hellman exchange.
pub fn handshake_transcript(
    client_pub: &[u8; 32],
    server_pub: &[u8; 32],
    client_nonce: &[u8; 32],
    server_nonce: &[u8; 32],
) -> [u8; 32] {
    let mut hasher = Sha256::new();
    hasher.update(b"crosslink-v1-transcript");
    hasher.update(client_pub);
    hasher.update(server_pub);
    hasher.update(client_nonce);
    hasher.update(server_nonce);
    hasher.finalize().into()
}

/// Compute mutual authentication HMAC proof bound to the DH shared secret,
/// transcript, PIN, and role label.
pub fn compute_auth_proof(
    shared_secret: &[u8; 32],
    transcript: &[u8; 32],
    pin: &str,
    role_label: &[u8],
) -> [u8; 32] {
    let mut key_material = Vec::with_capacity(32 + pin.len());
    key_material.extend_from_slice(shared_secret);
    key_material.extend_from_slice(pin.trim().as_bytes());

    let mut mac = <HmacSha256 as Mac>::new_from_slice(&key_material).expect("HMAC accepts any key");
    mac.update(b"crosslink-auth-proof-v1:");
    mac.update(role_label);
    mac.update(transcript);
    mac.finalize().into_bytes().into()
}

pub fn verify_auth_proof(expected: &[u8; 32], actual: &[u8; 32]) -> Result<(), CryptoError> {
    // Constant-time comparison via XOR accumulator.
    let mut diff = 0u8;
    for (a, b) in expected.iter().zip(actual.iter()) {
        diff |= a ^ b;
    }
    if diff == 0 {
        Ok(())
    } else {
        Err(CryptoError::AuthFailed)
    }
}

/// Directional ChaCha20-Poly1305 AEAD state with strictly monotonic 64-bit counter nonce.
pub struct CipherHalf {
    cipher: ChaCha20Poly1305,
    counter: u64,
    nonce_prefix: [u8; 4],
}

impl CipherHalf {
    fn new(key: [u8; 32], nonce_prefix: [u8; 4]) -> Self {
        Self {
            cipher: ChaCha20Poly1305::new((&key).into()),
            counter: 0,
            nonce_prefix,
        }
    }

    fn next_nonce(&mut self) -> Result<[u8; 12], CryptoError> {
        if self.counter == u64::MAX {
            return Err(CryptoError::NonceOverflow);
        }
        let mut nonce = [0u8; 12];
        nonce[..4].copy_from_slice(&self.nonce_prefix);
        nonce[4..].copy_from_slice(&self.counter.to_be_bytes());
        self.counter += 1;
        Ok(nonce)
    }

    pub fn encrypt(&mut self, plaintext: &[u8]) -> Result<Vec<u8>, CryptoError> {
        let nonce_bytes = self.next_nonce()?;
        let nonce = Nonce::from_slice(&nonce_bytes);
        self.cipher
            .encrypt(nonce, plaintext)
            .map_err(|_| CryptoError::EncryptFailed)
    }

    pub fn decrypt(&mut self, ciphertext: &[u8]) -> Result<Vec<u8>, CryptoError> {
        let nonce_bytes = self.next_nonce()?;
        let nonce = Nonce::from_slice(&nonce_bytes);
        self.cipher
            .decrypt(nonce, ciphertext)
            .map_err(|_| CryptoError::DecryptFailed)
    }
}

pub struct SessionCipherPair {
    pub tx: CipherHalf,
    pub rx: CipherHalf,
}

/// Derive distinct unidirectional TX/RX AEAD keys from the X25519 shared secret,
/// transcript salt, and pairing PIN.
pub fn derive_session_ciphers(
    shared_secret: &[u8; 32],
    transcript: &[u8; 32],
    pin: &str,
    is_server: bool,
) -> Result<SessionCipherPair, CryptoError> {
    let mut ikm = Vec::with_capacity(32 + pin.len());
    ikm.extend_from_slice(shared_secret);
    ikm.extend_from_slice(pin.trim().as_bytes());

    let hk = Hkdf::<Sha256>::new(Some(transcript), &ikm);

    let mut c2s_key = [0u8; 32];
    let mut s2c_key = [0u8; 32];
    let mut c2s_prefix = [0u8; 4];
    let mut s2c_prefix = [0u8; 4];

    hk.expand(b"crosslink-c2s-key-v1", &mut c2s_key)
        .map_err(|_| CryptoError::KdfFailed)?;
    hk.expand(b"crosslink-s2c-key-v1", &mut s2c_key)
        .map_err(|_| CryptoError::KdfFailed)?;
    hk.expand(b"crosslink-c2s-nonce-v1", &mut c2s_prefix)
        .map_err(|_| CryptoError::KdfFailed)?;
    hk.expand(b"crosslink-s2c-nonce-v1", &mut s2c_prefix)
        .map_err(|_| CryptoError::KdfFailed)?;

    if is_server {
        Ok(SessionCipherPair {
            tx: CipherHalf::new(s2c_key, s2c_prefix),
            rx: CipherHalf::new(c2s_key, c2s_prefix),
        })
    } else {
        Ok(SessionCipherPair {
            tx: CipherHalf::new(c2s_key, c2s_prefix),
            rx: CipherHalf::new(s2c_key, s2c_prefix),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ecdh_auth_and_aead_roundtrip() {
        let (c_sec, c_pub) = generate_ephemeral_keypair();
        let (s_sec, s_pub) = generate_ephemeral_keypair();
        let c_nonce = random_nonce32();
        let s_nonce = random_nonce32();

        let c_shared = c_sec.diffie_hellman(&PublicKey::from(s_pub)).to_bytes();
        let s_shared = s_sec.diffie_hellman(&PublicKey::from(c_pub)).to_bytes();
        assert_eq!(c_shared, s_shared);

        let transcript = handshake_transcript(&c_pub, &s_pub, &c_nonce, &s_nonce);
        let pin = "482910";

        let s_proof = compute_auth_proof(&s_shared, &transcript, pin, b"server");
        let expected_s = compute_auth_proof(&c_shared, &transcript, pin, b"server");
        verify_auth_proof(&expected_s, &s_proof).unwrap();

        let wrong_proof = compute_auth_proof(&s_shared, &transcript, "000000", b"server");
        assert!(verify_auth_proof(&expected_s, &wrong_proof).is_err());

        let mut server = derive_session_ciphers(&s_shared, &transcript, pin, true).unwrap();
        let mut client = derive_session_ciphers(&c_shared, &transcript, pin, false).unwrap();

        let ct = server.tx.encrypt(b"hello remote desktop").unwrap();
        let pt = client.rx.decrypt(&ct).unwrap();
        assert_eq!(pt, b"hello remote desktop");

        let ct2 = client.tx.encrypt(b"reply from client").unwrap();
        let pt2 = server.rx.decrypt(&ct2).unwrap();
        assert_eq!(pt2, b"reply from client");
    }
}
