//! `<home>/hub/`: this machine's key, the machines it trusts, and whether it takes new work. Each file is written
//! whole and read when it is needed, so a repaired one counts at once. One that can't be read is refused with its
//! path: taking it for an absent one would lose a key, a trust or a drain.

use crate::hub::keys::{Fingerprint, Identity, Kind, SigningKey};
use crate::machine::{is_machine_id, is_machine_name};
use crate::platform;
use crate::transport::{Home, error, replace_private};
use data_encoding::BASE64URL_NOPAD;
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;
use std::fs;
use std::io;
use std::path::PathBuf;
use std::sync::Arc;

const VERSION: u32 = 1;
const DEVICE: &str = "device.key";
const TRUSTED: &str = "trusted-peers.json";
const DRAIN: &str = "drain.json";

pub struct HubFiles(PathBuf);

/// The key that is this machine at any hub, and what it signed with it. In one file, as neither is worth
/// anything without the other.
#[derive(Clone)]
pub struct Device {
    pub key: Arc<SigningKey>,
    pub identity: Identity,
}

#[derive(Serialize, Deserialize)]
struct DeviceFile {
    identity: Identity,
    /// PKCS #8, in base64url.
    private_key: String,
}

/// Another machine, as its owner approved it. The hub changes nothing here.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TrustedPeer {
    pub machine_id: String,
    pub kind: Kind,
    /// What it is called here, whatever the hub calls it later.
    pub name: String,
    /// Covers its ID, kind and key, so whoever shows a key with this fingerprint is that machine.
    pub fingerprint: Fingerprint,
    pub approved_at: u64,
}

#[derive(Serialize, Deserialize)]
struct TrustedFile {
    peers: Vec<TrustedPeer>,
}

/// There while the machine takes nothing new. That it has finished follows from nothing running.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Drain {
    pub since: u64,
    #[serde(default)]
    pub retire_at: Option<u64>,
}

impl HubFiles {
    pub fn new(home: &Home) -> Self {
        Self(home.root.join("hub"))
    }

    fn problem(&self, name: &str, why: &str, remedy: &str) -> io::Error {
        let path = self.0.join(name);
        let what = format!("{} can't be read: {why}\n{remedy}", path.display());
        error(io::ErrorKind::InvalidData, what)
    }

    fn read<T: DeserializeOwned>(&self, name: &str, remedy: &str) -> io::Result<Option<T>> {
        #[derive(Deserialize)]
        struct Version {
            v: u32,
        }
        let json = match fs::read(self.0.join(name)) {
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(self.problem(name, &error.to_string(), remedy)),
            Ok(json) => json,
        };
        // The error's own text could quote a key.
        let damaged = |error: serde_json::Error| {
            let why = format!(
                "it is damaged at line {}, column {}",
                error.line(),
                error.column()
            );
            self.problem(name, &why, remedy)
        };
        let Version { v } = serde_json::from_slice(&json).map_err(damaged)?;
        if v > VERSION {
            let why = format!("a newer Meridian wrote it (format {v})");
            return Err(self.problem(name, &why, "Upgrade this one."));
        }
        serde_json::from_slice(&json).map(Some).map_err(damaged)
    }

    fn write(&self, name: &str, record: &impl Serialize) -> io::Result<()> {
        #[derive(Serialize)]
        struct Versioned<'a, T> {
            v: u32,
            #[serde(flatten)]
            record: &'a T,
        }
        platform::private_directory(&self.0)?;
        let versioned = Versioned { v: VERSION, record };
        let mut json = serde_json::to_vec_pretty(&versioned)?;
        json.push(b'\n');
        replace_private(&self.0.join(name), &json)
    }

    fn remove(&self, name: &str) -> io::Result<()> {
        match fs::remove_file(self.0.join(name)) {
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
            Err(error) => Err(error),
            Ok(()) => platform::sync_directory(&self.0),
        }
    }

    pub fn device(&self) -> io::Result<Option<Device>> {
        let remedy = "Restore it, or give this machine a new key: `meridian-next hub leave`, then join again.";
        let Some(DeviceFile {
            identity,
            private_key,
        }) = self.read(DEVICE, remedy)?
        else {
            return Ok(None);
        };
        let der = BASE64URL_NOPAD.decode(private_key.as_bytes()).ok();
        let key = der.and_then(|der| SigningKey::from_pkcs8(&der));
        let key = key.filter(|it| *it.verify_key() == identity.verify_key && identity.is_valid());
        let key =
            key.ok_or_else(|| self.problem(DEVICE, "its key isn't its identity's", remedy))?;
        let key = Arc::new(key);
        Ok(Some(Device { key, identity }))
    }

    /// Whether there is one, readable or not.
    pub fn has_device(&self) -> bool {
        fs::symlink_metadata(self.0.join(DEVICE)).is_ok()
    }

    /// Only where there is none: this machine is nobody without the key it enrolled.
    pub fn save_device(&self, device: &Device) -> io::Result<()> {
        let file = DeviceFile {
            identity: device.identity.clone(),
            private_key: BASE64URL_NOPAD.encode(&device.key.to_pkcs8()),
        };
        self.write(DEVICE, &file)
    }

    pub fn delete_device(&self) -> io::Result<()> {
        self.remove(DEVICE)
    }

    pub fn trusted(&self) -> io::Result<Vec<TrustedPeer>> {
        let remedy =
            "Repair it, or move it away and trust each machine again after comparing fingerprints.";
        let peers = self
            .read(TRUSTED, remedy)?
            .map_or(Vec::new(), |TrustedFile { peers }| peers);
        let mut called = BTreeSet::new();
        let is_sound = peers.iter().all(|it| {
            is_machine_id(&it.machine_id)
                && is_machine_name(&it.name)
                && called.insert(&it.machine_id)
                && called.insert(&it.name)
        });
        match is_sound {
            true => Ok(peers),
            false => Err(self.problem(
                TRUSTED,
                "it has an ID or a name twice, or one that can't be one",
                remedy,
            )),
        }
    }

    pub fn save_trusted(&self, peers: Vec<TrustedPeer>) -> io::Result<()> {
        self.write(TRUSTED, &TrustedFile { peers })
    }

    pub fn drain(&self) -> io::Result<Option<Drain>> {
        let remedy = "Until then this machine takes no new work. `meridian-next hub drain` writes it again, and with \
                      --cancel removes it.";
        self.read(DRAIN, remedy)
    }

    pub fn save_drain(&self, drain: &Drain) -> io::Result<()> {
        self.write(DRAIN, drain)
    }

    pub fn cancel_drain(&self) -> io::Result<()> {
        self.remove(DRAIN)
    }
}
