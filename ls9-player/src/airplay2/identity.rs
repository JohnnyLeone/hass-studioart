//! What keeps the receiver the same device across restarts: its hardware
//! address (the AirPlay device ID) and its Ed25519 pairing identity.

use std::fs;
use std::io::{self, Read, Write};
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};

use shairplay::{MemoryPairingStore, PairingStore};

/// Read `len` bytes from `path`, or create them with `make` (mode 0600).
fn load_or_create(path: &Path, len: usize, make: impl FnOnce() -> Vec<u8>) -> io::Result<Vec<u8>> {
    match fs::read(path) {
        Ok(bytes) if bytes.len() == len => return Ok(bytes),
        Ok(_) => fs::remove_file(path)?,
        Err(e) if e.kind() == io::ErrorKind::NotFound => {}
        Err(e) => return Err(e),
    }
    if let Some(dir) = path.parent() {
        fs::create_dir_all(dir)?;
    }
    let bytes = make();
    let mut file = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(path)?;
    file.write_all(&bytes)?;
    Ok(bytes)
}

fn random(len: usize) -> Vec<u8> {
    let mut bytes = vec![0u8; len];
    if let Ok(mut f) = fs::File::open("/dev/urandom") {
        let _ = f.read_exact(&mut bytes);
    }
    bytes
}

/// A locally administered unicast MAC, kept in `path`. It must differ from
/// the speaker's own, which the stock AirPlay receiver advertises.
pub fn hardware_address(path: &Path) -> io::Result<[u8; 6]> {
    let bytes = load_or_create(path, 6, || {
        let mut mac = random(6);
        mac[0] = (mac[0] & 0xFC) | 0x02;
        mac
    })?;
    let mut mac = [0u8; 6];
    mac.copy_from_slice(&bytes);
    Ok(mac)
}

/// Pairing store that keeps the accessory's identity seed in a file, so
/// senders see the same public key after a restart. Paired peers (only used
/// with a PIN) stay in memory.
pub struct FileStore {
    path: PathBuf,
    peers: MemoryPairingStore,
}

impl FileStore {
    pub fn new(path: PathBuf) -> Self {
        FileStore {
            path,
            peers: MemoryPairingStore::default(),
        }
    }
}

impl PairingStore for FileStore {
    fn get(&self, device_id: &str) -> Option<[u8; 32]> {
        self.peers.get(device_id)
    }

    fn put(&self, device_id: &str, public_key: [u8; 32]) {
        self.peers.put(device_id, public_key);
    }

    fn remove(&self, device_id: &str) {
        self.peers.remove(device_id);
    }

    fn has_any_pairing(&self) -> bool {
        self.peers.has_any_pairing()
    }

    fn load_identity(&self) -> Option<[u8; 32]> {
        fs::read(&self.path).ok()?.try_into().ok()
    }

    fn save_identity(&self, seed: [u8; 32]) {
        let _ = load_or_create(&self.path, 32, || seed.to_vec());
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    fn dir(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("ls9-airplay-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&d);
        d
    }

    #[test]
    fn hardware_address_is_local_and_stable() {
        let d = dir("mac");
        let path = d.join("hwaddr");
        let a = hardware_address(&path).unwrap();
        assert_eq!(a[0] & 0x03, 0x02);
        assert_eq!(hardware_address(&path).unwrap(), a);
        assert_eq!(
            fs::metadata(&path).unwrap().permissions().mode() & 0o777,
            0o600
        );
        fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn identity_seed_survives_a_new_store() {
        let d = dir("id");
        let path = d.join("identity");
        let store = FileStore::new(path.clone());
        assert_eq!(store.load_identity(), None);
        store.save_identity([7; 32]);
        assert_eq!(FileStore::new(path).load_identity(), Some([7; 32]));
        fs::remove_dir_all(&d).unwrap();
    }
}
