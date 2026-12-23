//! Sendspin's Noise layer: `Noise_KKpsk2_25519_ChaChaPoly_SHA256` with the
//! player as responder (connection.md "Encryption", 1.0.0-rc2).
//!
//! The player holds no pairing records yet, so every session is keyed by
//! the published Sentinel PSK: unpaired, and admitted for playback only
//! when Music Assistant's operator approves this player's `client_id`.

use std::fs;
use std::io;
use std::path::Path;

use sha2::{Digest, Sha256};
use snow::{Builder, HandshakeState, TransportState};

use crate::b64;
use crate::json;

pub const PROTOCOL: &str = "Noise_KKpsk2_25519_ChaChaPoly_SHA256";
/// The suite named in `client/init`.
pub const SUITE: &str = "25519_ChaChaPoly_SHA256";

/// `SHA-256("sendspin-sentinel-psk-v1")`, published in the spec.
pub const SENTINEL_PSK: [u8; 32] = [
    0x1b, 0x5e, 0x24, 0xdb, 0xc1, 0xae, 0xd9, 0x5f, 0xc2, 0xa5, 0xa3, 0x38, 0xa9, 0x0c, 0x05, 0xdf,
    0x44, 0xbd, 0x10, 0xf5, 0xec, 0x1f, 0x4c, 0xd6, 0x6c, 0xbf, 0x86, 0x27, 0x27, 0x67, 0xb9, 0xd3,
];

/// Largest Noise transport message.
pub const MAX_MESSAGE: usize = 65535;
const TAG: usize = 16;

#[derive(Debug)]
pub struct Error(pub String);

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl From<snow::Error> for Error {
    fn from(e: snow::Error) -> Self {
        Error(format!("noise: {e}"))
    }
}

/// `psk_id = base64url(SHA-256("sendspin-psk-id-v1" || PSK))`.
pub fn psk_id(psk: &[u8; 32]) -> String {
    let mut sha = Sha256::new();
    sha.update(b"sendspin-psk-id-v1");
    sha.update(psk);
    b64::encode_url(&sha.finalize())
}

/// The player's long-lived Curve25519 identity. `client_id` is its public
/// key; changing it makes the player a new client to every server.
#[derive(Clone, PartialEq, Eq)]
pub struct Identity {
    private: [u8; 32],
    pub public: [u8; 32],
}

impl std::fmt::Debug for Identity {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Identity({})", self.client_id())
    }
}

impl Identity {
    /// A new key pair from the system CSPRNG.
    pub fn generate() -> Result<Identity, Error> {
        let pair = Builder::new(PROTOCOL.parse()?).generate_keypair()?;
        let mut id = Identity {
            private: [0; 32],
            public: [0; 32],
        };
        id.private.copy_from_slice(&pair.private);
        id.public.copy_from_slice(&pair.public);
        Ok(id)
    }

    pub fn client_id(&self) -> String {
        b64::encode_url(&self.public)
    }

    /// Load from `path` (64 bytes: private then public), or create and
    /// save a new one with mode 0600.
    pub fn load_or_create(path: &Path) -> io::Result<(Identity, bool)> {
        if let Ok(bytes) = fs::read(path) {
            if bytes.len() == 64 {
                let mut id = Identity {
                    private: [0; 32],
                    public: [0; 32],
                };
                id.private.copy_from_slice(&bytes[..32]);
                id.public.copy_from_slice(&bytes[32..]);
                return Ok((id, false));
            }
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "identity file is not 64 bytes",
            ));
        }
        let id = Identity::generate().map_err(|e| io::Error::other(e.0))?;
        if let Some(dir) = path.parent() {
            fs::create_dir_all(dir)?;
        }
        let mut bytes = id.private.to_vec();
        bytes.extend_from_slice(&id.public);
        write_private(path, &bytes)?;
        Ok((id, true))
    }
}

#[cfg(unix)]
fn write_private(path: &Path, bytes: &[u8]) -> io::Result<()> {
    use std::io::Write;
    use std::os::unix::fs::OpenOptionsExt;
    let mut file = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(path)?;
    file.write_all(bytes)
}

#[cfg(not(unix))]
fn write_private(path: &Path, bytes: &[u8]) -> io::Result<()> {
    fs::write(path, bytes)
}

/// What the server's first handshake message said about the PSK.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PskChoice {
    pub psk_id: String,
    pub category: String,
    /// The server referenced a PSK we don't hold (or not as Sentinel): we
    /// completed with the Sentinel PSK, as the spec's fallback requires.
    pub fallback: bool,
}

/// Process Noise message 1 and produce message 2. `prologue` is the exact
/// bytes of `client/init` followed by those of `server/init`.
pub fn respond(
    identity: &Identity,
    server_id: &str,
    prologue: &[u8],
    message1: &[u8],
) -> Result<(Vec<u8>, Transport, PskChoice), Error> {
    let server_key = b64::decode_url(server_id)
        .filter(|k| k.len() == 32)
        .ok_or_else(|| Error("server_id is not a 32-byte base64url key".into()))?;
    let mut hs: HandshakeState = Builder::new(PROTOCOL.parse()?)
        .local_private_key(&identity.private)?
        .remote_public_key(&server_key)?
        .prologue(prologue)?
        .psk(2, &SENTINEL_PSK)?
        .build_responder()?;
    let mut payload = vec![0u8; MAX_MESSAGE];
    let n = hs.read_message(message1, &mut payload)?;
    let choice = parse_choice(&payload[..n])?;
    // With no pairing records, every PSK lookup other than the Sentinel
    // misses, and the initial handshake then falls back to the Sentinel.
    let mut message2 = vec![0u8; MAX_MESSAGE];
    let n = hs.write_message(b"{}", &mut message2)?;
    message2.truncate(n);
    let transport = Transport {
        state: hs.into_transport_mode()?,
    };
    Ok((message2, transport, choice))
}

fn parse_choice(payload: &[u8]) -> Result<PskChoice, Error> {
    let malformed = || Error("malformed noise message 1 payload".into());
    let text = std::str::from_utf8(payload).map_err(|_| malformed())?;
    let value = json::parse(text).map_err(|_| malformed())?;
    let psk_id = value
        .get("psk_id")
        .and_then(json::Value::as_str)
        .ok_or_else(malformed)?;
    let category = value
        .get("psk_category")
        .and_then(json::Value::as_str)
        .ok_or_else(malformed)?;
    if psk_id.len() != 43 || b64::decode_url(psk_id).is_none() {
        return Err(malformed());
    }
    if !["lt", "pr", "sn"].contains(&category) {
        return Err(malformed());
    }
    let fallback = !(category == "sn" && psk_id == psk_id_sentinel());
    Ok(PskChoice {
        psk_id: psk_id.to_string(),
        category: category.to_string(),
        fallback,
    })
}

fn psk_id_sentinel() -> String {
    psk_id(&SENTINEL_PSK)
}

/// An established session.
pub struct Transport {
    state: TransportState,
}

impl Transport {
    /// Encrypt one binary message: `kind` then `body`.
    pub fn seal(&mut self, kind: u8, body: &[u8]) -> Result<Vec<u8>, Error> {
        if body.len() + 1 + TAG > MAX_MESSAGE {
            return Err(Error(
                "message too large for one noise transport message".into(),
            ));
        }
        let mut plain = Vec::with_capacity(body.len() + 1);
        plain.push(kind);
        plain.extend_from_slice(body);
        let mut out = vec![0u8; plain.len() + TAG];
        let n = self.state.write_message(&plain, &mut out)?;
        out.truncate(n);
        Ok(out)
    }

    /// Decrypt one binary message. A failure ends the session.
    pub fn open(&mut self, message: &[u8]) -> Result<Vec<u8>, Error> {
        if message.len() > MAX_MESSAGE {
            return Err(Error("noise transport message too large".into()));
        }
        let mut out = vec![0u8; message.len()];
        let n = self.state.read_message(message, &mut out)?;
        out.truncate(n);
        Ok(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sentinel_constants_match_the_spec() {
        let mut sha = Sha256::new();
        sha.update(b"sendspin-sentinel-psk-v1");
        assert_eq!(sha.finalize().as_slice(), &SENTINEL_PSK);
        assert_eq!(
            psk_id(&SENTINEL_PSK),
            "GFsV9tLaSQm9HcFWpKsgYQOr7wFTvNUtkmFwuVz3zoo"
        );
    }

    /// Plays the server: the Noise initiator with its own key.
    fn server_handshake(
        client: &Identity,
        prologue: &[u8],
        payload: &[u8],
    ) -> (Identity, HandshakeState, Vec<u8>) {
        let server = Identity::generate().unwrap();
        let mut hs = Builder::new(PROTOCOL.parse().unwrap())
            .local_private_key(&server.private)
            .unwrap()
            .remote_public_key(&client.public)
            .unwrap()
            .prologue(prologue)
            .unwrap()
            .psk(2, &SENTINEL_PSK)
            .unwrap()
            .build_initiator()
            .unwrap();
        let mut msg1 = vec![0u8; 1024];
        let n = hs.write_message(payload, &mut msg1).unwrap();
        msg1.truncate(n);
        (server, hs, msg1)
    }

    const SENTINEL_PAYLOAD: &[u8] =
        br#"{"psk_id":"GFsV9tLaSQm9HcFWpKsgYQOr7wFTvNUtkmFwuVz3zoo","psk_category":"sn"}"#;

    #[test]
    fn handshake_and_transport_with_a_simulated_server() {
        let client = Identity::generate().unwrap();
        let prologue = b"{client/init}{server/init}";
        let (server, mut hs, msg1) = server_handshake(&client, prologue, SENTINEL_PAYLOAD);
        let (msg2, mut transport, choice) =
            respond(&client, &server.client_id(), prologue, &msg1).unwrap();
        assert_eq!(choice.category, "sn");
        assert!(!choice.fallback);
        let mut got = [0u8; 64];
        let n = hs.read_message(&msg2, &mut got).unwrap();
        assert_eq!(&got[..n], b"{}");
        let mut server_t = hs.into_transport_mode().unwrap();

        // Server to client.
        let mut c = vec![0u8; 100];
        let n = server_t
            .write_message(b"\0{\"type\":\"server/hello\"}", &mut c)
            .unwrap();
        let first = c[..n].to_vec();
        assert_eq!(
            transport.open(&first).unwrap(),
            b"\0{\"type\":\"server/hello\"}"
        );
        // A replayed ciphertext fails: the receive nonce moved on.
        assert!(transport.open(&first).is_err());
        // Client to server.
        let sealed = transport.seal(0, b"{}").unwrap();
        let mut p = vec![0u8; 100];
        let n = server_t.read_message(&sealed, &mut p).unwrap();
        assert_eq!(&p[..n], b"\0{}");
    }

    #[test]
    fn a_different_prologue_breaks_the_handshake() {
        let client = Identity::generate().unwrap();
        let (server, _, msg1) = server_handshake(&client, b"original", SENTINEL_PAYLOAD);
        assert!(respond(&client, &server.client_id(), b"tampered", &msg1).is_err());
    }

    #[test]
    fn unknown_psk_falls_back_and_bad_payloads_fail() {
        let client = Identity::generate().unwrap();
        let other =
            br#"{"psk_id":"AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA","psk_category":"lt"}"#;
        let (server, _, msg1) = server_handshake(&client, b"p", other);
        let (_, _, choice) = respond(&client, &server.client_id(), b"p", &msg1).unwrap();
        assert!(choice.fallback);

        for bad in [
            &br#"{"psk_id":"short","psk_category":"sn"}"#[..],
            br#"{"psk_category":"xx"}"#,
            b"not json",
        ] {
            let (server, _, msg1) = server_handshake(&client, b"p", bad);
            assert!(respond(&client, &server.client_id(), b"p", &msg1).is_err());
        }
        assert!(respond(&client, "not-a-key", b"p", &[0; 48]).is_err());
    }

    #[test]
    fn identity_persists_with_private_permissions() {
        let dir = std::env::temp_dir().join(format!("ls9-noise-test-{}", std::process::id()));
        let path = dir.join("identity");
        let _ = fs::remove_dir_all(&dir);
        let (a, created) = Identity::load_or_create(&path).unwrap();
        assert!(created);
        let (b, created) = Identity::load_or_create(&path).unwrap();
        assert!(!created);
        assert_eq!(a, b);
        assert_eq!(a.client_id().len(), 43);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(
                fs::metadata(&path).unwrap().permissions().mode() & 0o777,
                0o600
            );
        }
        fs::remove_dir_all(&dir).unwrap();
    }
}
