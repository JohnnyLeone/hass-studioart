//! `POST /auth-setup`: MFi authentication with an Apple coprocessor.
//!
//! Layout as the A100's stock AirPlay receiver (Apple's AirPlay SDK)
//! implements it:
//!
//! - Request: `0x01` followed by the sender's 32-byte Curve25519 key.
//! - The receiver makes its own key pair and the shared secret, rejecting an
//!   all-zero one, and derives an AES-128 key and IV as the first 16 bytes of
//!   `SHA-1("AES-KEY" || shared)` and `SHA-1("AES-IV" || shared)`.
//! - The coprocessor signs `receiver key || sender key`.
//! - Response: receiver key (32 bytes), certificate length (4 bytes,
//!   big-endian), certificate, signature length (4 bytes, big-endian), and the
//!   signature encrypted with AES-128-CTR.

use sha1::{Digest, Sha1};

use crate::crypto::aes::AesCtr;
use crate::proto::http::{HttpRequest, HttpResponse};
use crate::raop::MfiSigner;
use crate::raop::handlers_ap1::RaopConnection;

/// First byte of an auth-setup request: Curve25519 key exchange.
const VERSION: u8 = 1;

#[derive(Debug)]
enum AuthError {
    Request(String),
    Signer(String),
}

fn derive(label: &[u8], shared: &[u8; 32]) -> [u8; 16] {
    let mut hasher = Sha1::new();
    hasher.update(label);
    hasher.update(shared);
    let digest = hasher.finalize();
    let mut out = [0u8; 16];
    out.copy_from_slice(&digest[..16]);
    out
}

/// Answer an auth-setup request with the receiver's `secret` key.
fn respond(signer: &dyn MfiSigner, request: &[u8], secret: [u8; 32]) -> Result<Vec<u8>, AuthError> {
    let (&version, peer) = request
        .split_first()
        .ok_or_else(|| AuthError::Request("empty request".into()))?;
    if version != VERSION || peer.len() != 32 {
        return Err(AuthError::Request(format!(
            "unsupported request: version {version}, {} key bytes",
            peer.len()
        )));
    }
    let peer: [u8; 32] = peer.try_into().expect("checked length");
    let secret = x25519_dalek::StaticSecret::from(secret);
    let ours = x25519_dalek::PublicKey::from(&secret);
    let shared = secret.diffie_hellman(&x25519_dalek::PublicKey::from(peer));
    if shared.as_bytes().iter().all(|&b| b == 0) {
        return Err(AuthError::Request("degenerate shared secret".into()));
    }
    let key = derive(b"AES-KEY", shared.as_bytes());
    let iv = derive(b"AES-IV", shared.as_bytes());

    let mut signed = Vec::with_capacity(64);
    signed.extend_from_slice(ours.as_bytes());
    signed.extend_from_slice(&peer);
    let certificate = signer.certificate().map_err(AuthError::Signer)?;
    if certificate.is_empty() {
        return Err(AuthError::Signer("empty certificate".into()));
    }
    // The chip may sleep or NACK while busy. Give the LS9's other RTSP
    // connections and PTP tasks a worker during synchronous bus transfers.
    let sign = || signer.sign(&signed);
    let mut signature = if tokio::runtime::Handle::try_current()
        .is_ok_and(|rt| rt.runtime_flavor() == tokio::runtime::RuntimeFlavor::MultiThread)
    {
        tokio::task::block_in_place(sign)
    } else {
        sign()
    }
    .map_err(AuthError::Signer)?;
    if signature.is_empty() {
        return Err(AuthError::Signer("empty signature".into()));
    }
    AesCtr::new(&key, &iv).encrypt(&mut signature);

    let mut out = Vec::with_capacity(40 + certificate.len() + signature.len());
    out.extend_from_slice(ours.as_bytes());
    out.extend_from_slice(&(certificate.len() as u32).to_be_bytes());
    out.extend_from_slice(&certificate);
    out.extend_from_slice(&(signature.len() as u32).to_be_bytes());
    out.extend_from_slice(&signature);
    Ok(out)
}

/// RTSP handler for `POST /auth-setup`.
pub(crate) fn handle_auth_setup(
    conn: &mut RaopConnection,
    request: &HttpRequest,
    response: &mut HttpResponse,
) -> Option<Vec<u8>> {
    let cseq = request.header("CSeq").unwrap_or("0");
    let Some(signer) = conn.shared.mfi.as_deref() else {
        *response = super::rtsp::new_response(404, "Not Found", cseq);
        return None;
    };
    let started = std::time::Instant::now();
    let mut secret = [0u8; 32];
    rand::Rng::fill_bytes(&mut rand::rng(), &mut secret);
    match respond(signer, request.data().unwrap_or_default(), secret) {
        Ok(body) => {
            conn.shared.handler.on_mfi_response(started.elapsed());
            response.add_header("Content-Type", "application/octet-stream");
            Some(body)
        }
        Err(error) => {
            let (code, reason, e) = match error {
                AuthError::Request(e) => (400, "Bad Request", e),
                AuthError::Signer(e) => (503, "Service Unavailable", e),
            };
            *response = super::rtsp::new_response(code, reason, cseq);
            conn.shared
                .handler
                .on_error(&crate::error::ShairplayError::Protocol(
                    crate::error::ProtocolError::InvalidRtsp(format!("auth-setup: {e}")),
                ));
            None
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// "Signs" by hashing, so the test can check what was signed.
    struct Fake;

    impl MfiSigner for Fake {
        fn certificate(&self) -> Result<Vec<u8>, String> {
            Ok(vec![0x30, 0x82, 0x01, 0x02, 0xAA])
        }
        fn sign(&self, data: &[u8]) -> Result<Vec<u8>, String> {
            Ok(Sha1::digest(data).to_vec())
        }
    }

    #[test]
    fn response_layout_and_signature_decrypt() {
        let client = x25519_dalek::StaticSecret::from([7u8; 32]);
        let client_pk = x25519_dalek::PublicKey::from(&client);
        let mut request = vec![VERSION];
        request.extend_from_slice(client_pk.as_bytes());

        let body = respond(&Fake, &request, [9u8; 32]).unwrap();
        let server_pk: [u8; 32] = body[..32].try_into().unwrap();
        let cert_len = u32::from_be_bytes(body[32..36].try_into().unwrap()) as usize;
        assert_eq!(&body[36..36 + cert_len], &Fake.certificate().unwrap()[..]);
        let at = 36 + cert_len;
        let sig_len = u32::from_be_bytes(body[at..at + 4].try_into().unwrap()) as usize;
        let mut signature = body[at + 4..].to_vec();
        assert_eq!(signature.len(), sig_len);

        // The sender's side: same shared secret, same key, decrypt.
        let shared = client.diffie_hellman(&x25519_dalek::PublicKey::from(server_pk));
        let key = derive(b"AES-KEY", shared.as_bytes());
        let iv = derive(b"AES-IV", shared.as_bytes());
        AesCtr::new(&key, &iv).encrypt(&mut signature);
        let mut signed = server_pk.to_vec();
        signed.extend_from_slice(client_pk.as_bytes());
        assert_eq!(signature, Fake.sign(&signed).unwrap());
    }

    #[test]
    fn rejects_other_versions_and_lengths() {
        assert!(respond(&Fake, &[2; 33], [1; 32]).is_err());
        assert!(respond(&Fake, &[1; 20], [1; 32]).is_err());
        assert!(respond(&Fake, &[], [1; 32]).is_err());
        // A zero key gives an all-zero shared secret.
        let mut zero = vec![VERSION];
        zero.extend_from_slice(&[0; 32]);
        assert!(respond(&Fake, &zero, [1; 32]).is_err());
    }
}
