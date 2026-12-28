//! A hub's files: its key, one for each machine and one for each token, each written whole.

use super::admin::KEY;
use super::keys::SigningKey;
use super::presence::{File, Record, TokenRecord};
use crate::platform;
use crate::transport::{error, replace_private};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

const VERSION: u32 = 1;

/// What a machine's or a token's file holds.
pub fn contents(record: &impl Serialize) -> Vec<u8> {
    #[derive(Serialize)]
    struct Versioned<'a, T> {
        v: u32,
        #[serde(flatten)]
        record: &'a T,
    }
    let versioned = Versioned { v: VERSION, record };
    serde_json::to_vec(&versioned).expect("a record is plain data")
}

pub struct Registry {
    root: PathBuf,
}

impl Registry {
    /// Only for the holder of the hub's lock.
    pub fn open(root: &Path) -> io::Result<Self> {
        for name in ["machines", "tokens"] {
            platform::private_directory(&root.join(name), root)?;
        }
        let root = root.to_owned();
        Ok(Self { root })
    }

    /// Made once. Another key is another hub, which no machine that joined this one would talk to.
    pub fn key(&self, has_machines: bool) -> io::Result<SigningKey> {
        let path = self.root.join(KEY);
        let problem = |what: &str| {
            error(
                io::ErrorKind::InvalidData,
                format!("{} {what}", path.display()),
            )
        };
        match fs::read(&path) {
            Ok(der) => SigningKey::from_pkcs8(&der).ok_or_else(|| problem("isn't a hub's key")),
            Err(error) if error.kind() == io::ErrorKind::NotFound && has_machines => Err(problem(
                "is gone, and the machines enrolled here trust no other key. Restore it, or use another \
                 --data-dir and enroll them again",
            )),
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                let key = SigningKey::generate();
                replace_private(&path, &key.to_pkcs8())?;
                Ok(key)
            }
            Err(error) => Err(error),
        }
    }

    pub fn machines(&self) -> io::Result<Vec<Record>> {
        self.read_all("machines", |it: &Record| it.identity.machine_id.clone())
    }

    pub fn tokens(&self) -> io::Result<Vec<TokenRecord>> {
        self.read_all("tokens", |it: &TokenRecord| it.id.to_string())
    }

    /// A file that can't be read is left out, and so refuses what it would have let in.
    fn read_all<T: DeserializeOwned>(
        &self,
        directory: &str,
        name: impl Fn(&T) -> String,
    ) -> io::Result<Vec<T>> {
        #[derive(Deserialize)]
        struct Version {
            v: u32,
        }
        let mut all = Vec::new();
        for entry in fs::read_dir(self.root.join(directory))? {
            let path = entry?.path();
            if path.extension().is_none_or(|it| it != "json") {
                continue;
            }
            let json = fs::read(&path)?;
            let version = serde_json::from_slice(&json).map(|it: Version| it.v);
            if matches!(version, Ok(v) if v > VERSION) {
                let problem = format!("{} was written by a newer Meridian", path.display());
                return Err(error(io::ErrorKind::Unsupported, problem));
            }
            let read = version.and_then(|_| serde_json::from_slice::<T>(&json));
            match read {
                Ok(it) if path.file_stem().is_some_and(|stem| *stem == *name(&it)) => all.push(it),
                Ok(_) => eprintln!("{} is named after something else: left out", path.display()),
                Err(problem) => eprintln!("{}: {problem}: left out", path.display()),
            }
        }
        Ok(all)
    }

    /// On disk, or gone without contents, once this returns. One at a time.
    pub fn write(&self, file: &File, contents: Option<&[u8]>) -> io::Result<()> {
        let path = match file {
            File::Machine(id) => format!("machines/{id}.json"),
            File::Token(id) => format!("tokens/{id}.json"),
        };
        let path = self.root.join(path);
        match contents {
            Some(contents) => replace_private(&path, contents),
            None => match fs::remove_file(&path) {
                Err(error) if error.kind() != io::ErrorKind::NotFound => Err(error),
                _ => Ok(()),
            },
        }
    }
}
