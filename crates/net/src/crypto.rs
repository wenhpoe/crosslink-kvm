use chacha20poly1305::{
    aead::{Aead, AeadInPlace, KeyInit},
    ChaCha20Poly1305, Nonce, Tag,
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

    /// Zero-allocation in-place encryption of `buf[start..]`, appending the 16-byte Poly1305 tag.
    /// Returns the total ciphertext length (`plaintext.len() + 16`).
    pub fn encrypt_in_place_into(
        &mut self,
        buf: &mut Vec<u8>,
        start: usize,
    ) -> Result<usize, CryptoError> {
        if start > buf.len() {
            return Err(CryptoError::EncryptFailed);
        }
        let nonce_bytes = self.next_nonce()?;
        let nonce = Nonce::from_slice(&nonce_bytes);
        let tag = self
            .cipher
            .encrypt_in_place_detached(nonce, b"", &mut buf[start..])
            .map_err(|_| CryptoError::EncryptFailed)?;
        buf.extend_from_slice(tag.as_slice());
        Ok(buf.len() - start)
    }

    /// Zero-allocation in-place decryption of `buf` (ciphertext + 16-byte Poly1305 tag).
    /// Returns the plaintext length (`buf.len() - 16`) residing in `buf[..pt_len]`.
    pub fn decrypt_in_place(&mut self, buf: &mut [u8]) -> Result<usize, CryptoError> {
        if buf.len() < 16 {
            return Err(CryptoError::DecryptFailed);
        }
        let pt_len = buf.len() - 16;
        let nonce_bytes = self.next_nonce()?;
        let nonce = Nonce::from_slice(&nonce_bytes);
        let (pt, tag_bytes) = buf.split_at_mut(pt_len);
        let tag = Tag::from_slice(tag_bytes);
        self.cipher
            .decrypt_in_place_detached(nonce, b"", pt, tag)
            .map_err(|_| CryptoError::DecryptFailed)?;
        Ok(pt_len)
    }
}

pub struct SessionCipherPair {
    pub tx: CipherHalf,
    pub rx: CipherHalf,
    pub udp_session_token: [u8; 8],
    pub udp_tx_key: [u8; 32],
    pub udp_rx_key: [u8; 32],
    pub udp_tx_prefix: [u8; 4],
    pub udp_rx_prefix: [u8; 4],
}

/// Derive distinct unidirectional TX/RX AEAD keys (both TCP stream and UDP fast-lane)
/// from the X25519 shared secret, transcript salt, and pairing PIN.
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
    let mut udp_token = [0u8; 8];
    let mut udp_c2s_key = [0u8; 32];
    let mut udp_s2c_key = [0u8; 32];
    let mut udp_c2s_prefix = [0u8; 4];
    let mut udp_s2c_prefix = [0u8; 4];

    hk.expand(b"crosslink-c2s-key-v1", &mut c2s_key)
        .map_err(|_| CryptoError::KdfFailed)?;
    hk.expand(b"crosslink-s2c-key-v1", &mut s2c_key)
        .map_err(|_| CryptoError::KdfFailed)?;
    hk.expand(b"crosslink-c2s-nonce-v1", &mut c2s_prefix)
        .map_err(|_| CryptoError::KdfFailed)?;
    hk.expand(b"crosslink-s2c-nonce-v1", &mut s2c_prefix)
        .map_err(|_| CryptoError::KdfFailed)?;
    hk.expand(b"crosslink-udp-token-v1", &mut udp_token)
        .map_err(|_| CryptoError::KdfFailed)?;
    hk.expand(b"crosslink-udp-c2s-key-v1", &mut udp_c2s_key)
        .map_err(|_| CryptoError::KdfFailed)?;
    hk.expand(b"crosslink-udp-s2c-key-v1", &mut udp_s2c_key)
        .map_err(|_| CryptoError::KdfFailed)?;
    hk.expand(b"crosslink-udp-c2s-nonce-v1", &mut udp_c2s_prefix)
        .map_err(|_| CryptoError::KdfFailed)?;
    hk.expand(b"crosslink-udp-s2c-nonce-v1", &mut udp_s2c_prefix)
        .map_err(|_| CryptoError::KdfFailed)?;

    if is_server {
        Ok(SessionCipherPair {
            tx: CipherHalf::new(s2c_key, s2c_prefix),
            rx: CipherHalf::new(c2s_key, c2s_prefix),
            udp_session_token: udp_token,
            udp_tx_key: udp_s2c_key,
            udp_rx_key: udp_c2s_key,
            udp_tx_prefix: udp_s2c_prefix,
            udp_rx_prefix: udp_c2s_prefix,
        })
    } else {
        Ok(SessionCipherPair {
            tx: CipherHalf::new(c2s_key, c2s_prefix),
            rx: CipherHalf::new(s2c_key, s2c_prefix),
            udp_session_token: udp_token,
            udp_tx_key: udp_c2s_key,
            udp_rx_key: udp_s2c_key,
            udp_tx_prefix: udp_c2s_prefix,
            udp_rx_prefix: udp_s2c_prefix,
        })
    }
}

/// Stateless-nonce ChaCha20-Poly1305 AEAD helper for UDP Fast-Lane datagrams.
/// Uses explicit packet sequence number as nonce suffix so out-of-order/dropped
/// UDP datagrams never desynchronize the cipher.
pub struct UdpDatagramCipher {
    cipher: ChaCha20Poly1305,
    nonce_prefix: [u8; 4],
}

impl UdpDatagramCipher {
    pub fn new(key: [u8; 32], nonce_prefix: [u8; 4]) -> Self {
        Self {
            cipher: ChaCha20Poly1305::new((&key).into()),
            nonce_prefix,
        }
    }

    fn make_nonce(&self, seq: u64) -> [u8; 12] {
        let mut nonce = [0u8; 12];
        nonce[..4].copy_from_slice(&self.nonce_prefix);
        nonce[4..].copy_from_slice(&seq.to_be_bytes());
        nonce
    }

    pub fn encrypt_seq(&self, seq: u64, plaintext: &[u8]) -> Result<Vec<u8>, CryptoError> {
        let n = self.make_nonce(seq);
        self.cipher
            .encrypt(Nonce::from_slice(&n), plaintext)
            .map_err(|_| CryptoError::EncryptFailed)
    }

    pub fn decrypt_seq(&self, seq: u64, ciphertext: &[u8]) -> Result<Vec<u8>, CryptoError> {
        let n = self.make_nonce(seq);
        self.cipher
            .decrypt(Nonce::from_slice(&n), ciphertext)
            .map_err(|_| CryptoError::DecryptFailed)
    }

    /// Zero-allocation stack encryption: writes `plaintext.len() + 16` bytes into `out`.
    pub fn encrypt_seq_into(
        &self,
        seq: u64,
        plaintext: &[u8],
        out: &mut [u8],
    ) -> Result<usize, CryptoError> {
        let total = plaintext.len() + 16;
        if out.len() < total {
            return Err(CryptoError::EncryptFailed);
        }
        out[..plaintext.len()].copy_from_slice(plaintext);
        let n = self.make_nonce(seq);
        let tag = self
            .cipher
            .encrypt_in_place_detached(Nonce::from_slice(&n), b"", &mut out[..plaintext.len()])
            .map_err(|_| CryptoError::EncryptFailed)?;
        out[plaintext.len()..total].copy_from_slice(tag.as_slice());
        Ok(total)
    }

    /// Zero-allocation stack decryption: writes `ciphertext.len() - 16` bytes into `out`.
    pub fn decrypt_seq_into(
        &self,
        seq: u64,
        ciphertext: &[u8],
        out: &mut [u8],
    ) -> Result<usize, CryptoError> {
        if ciphertext.len() < 16 {
            return Err(CryptoError::DecryptFailed);
        }
        let pt_len = ciphertext.len() - 16;
        if out.len() < pt_len {
            return Err(CryptoError::DecryptFailed);
        }
        out[..pt_len].copy_from_slice(&ciphertext[..pt_len]);
        let tag = Tag::from_slice(&ciphertext[pt_len..]);
        let n = self.make_nonce(seq);
        self.cipher
            .decrypt_in_place_detached(Nonce::from_slice(&n), b"", &mut out[..pt_len], tag)
            .map_err(|_| CryptoError::DecryptFailed)?;
        Ok(pt_len)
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

        // Verify zero-alloc in-place methods are wire-identical to allocating encrypt/decrypt.
        let mut frame = vec![0u8, 0, 0, 0];
        frame.extend_from_slice(b"desktop video frame payload");
        let ct_len = server.tx.encrypt_in_place_into(&mut frame, 4).unwrap();
        assert_eq!(ct_len, b"desktop video frame payload".len() + 16);
        let pt3 = client.rx.decrypt(&frame[4..]).unwrap();
        assert_eq!(pt3, b"desktop video frame payload");

        let mut ct4 = client.tx.encrypt(b"in-place decrypt check").unwrap();
        let pt4_len = server.rx.decrypt_in_place(&mut ct4).unwrap();
        assert_eq!(&ct4[..pt4_len], b"in-place decrypt check");
    }
}
