//! What is kept: who can find this computer and the paired ones.

use crate::{hex, key::Print, unhex};
use serde::{Deserialize, Serialize};
use std::io::{self, Write};
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
use std::path::{Path, PathBuf};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum Visibility {
    Nobody,
    #[default]
    Paired,
    Everyone,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Peer {
    /// The SHA-256 of its certificate, in hex.
    pub id: String,
    pub name: String,
    /// Only the two know it: with it they find each other without telling the network who they are.
    pub secret: String,
}

impl Peer {
    pub fn print(&self) -> Option<Print> {
        unhex(&self.id)?.try_into().ok()
    }
    pub fn secret(&self) -> Vec<u8> {
        unhex(&self.secret).unwrap_or_default()
    }
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Saved {
    pub visibility: Visibility,
    pub paired: Vec<Peer>,
}

pub struct Store {
    pub dir: PathBuf,
    pub saved: Saved,
}

/// Written beside and moved into place, so that a power cut leaves the old one or the new one.
pub fn write(path: &Path, data: &[u8]) -> io::Result<()> {
    let tmp = path.with_extension("new");
    let _ = std::fs::remove_file(&tmp);
    let mut f = std::fs::OpenOptions::new().write(true).create_new(true).mode(0o600).open(&tmp)?;
    f.write_all(data)?;
    f.sync_all()?;
    std::fs::rename(&tmp, path)
}

pub fn dir() -> PathBuf {
    if let Some(d) = std::env::var_os("GLOVE_NEARBY_DIR") {
        return d.into();
    }
    let home = || PathBuf::from(std::env::var_os("HOME").unwrap_or_default());
    std::env::var_os("XDG_DATA_HOME").filter(|d| !d.is_empty()).map(PathBuf::from).unwrap_or_else(|| home().join(".local/share")).join("glove/nearby")
}

impl Store {
    pub fn open(dir: PathBuf) -> io::Result<Self> {
        std::fs::DirBuilder::new().recursive(true).mode(0o700).create(&dir)?;
        let saved = match std::fs::read(dir.join("devices.json")) {
            Ok(b) => serde_json::from_slice(&b)?,
            Err(e) if e.kind() == io::ErrorKind::NotFound => Saved::default(),
            Err(e) => return Err(e),
        };
        Ok(Self { dir, saved })
    }

    pub fn save(&self) -> io::Result<()> {
        write(&self.dir.join("devices.json"), &serde_json::to_vec_pretty(&self.saved)?)
    }

    pub fn find(&self, print: &Print) -> Option<&Peer> {
        let id = hex(print);
        self.saved.paired.iter().find(|p| p.id == id)
    }

    /// Keeps it, in the place of the one with the same key.
    pub fn add(&mut self, p: Peer) -> io::Result<()> {
        self.saved.paired.retain(|o| o.id != p.id);
        self.saved.paired.push(p);
        self.save()
    }

    pub fn forget(&mut self, id: &str) -> io::Result<Option<Peer>> {
        let Some(i) = self.saved.paired.iter().position(|p| p.id == id) else { return Ok(None) };
        let p = self.saved.paired.remove(i);
        self.save()?;
        Ok(Some(p))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    #[test]
    fn it_is_kept_and_only_for_the_person() {
        let d = std::env::temp_dir().join(format!("nearby-store-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        let mut s = Store::open(d.clone()).unwrap();
        assert_eq!(s.saved.visibility, Visibility::Paired);
        let p = Peer { id: hex(&[7; 32]), name: "Mesa".into(), secret: hex(&[1; 32]) };
        s.add(p.clone()).unwrap();
        s.add(Peer { name: "Sala".into(), ..p.clone() }).unwrap();
        let k = crate::key::Key::load(&d).unwrap();
        assert_eq!(k.print, crate::key::Key::load(&d).unwrap().print);
        let mut s = Store::open(d.clone()).unwrap();
        assert_eq!(s.saved.paired.len(), 1);
        assert_eq!(s.find(&[7; 32]).unwrap().name, "Sala");
        for f in ["devices.json", "key.der"] {
            assert_eq!(std::fs::metadata(d.join(f)).unwrap().permissions().mode() & 0o777, 0o600);
        }
        assert!(s.forget(&p.id).unwrap().is_some() && s.saved.paired.is_empty());
        // A broken file is not "nothing paired".
        std::fs::write(d.join("devices.json"), "{").unwrap();
        assert!(Store::open(d.clone()).is_err());
        std::fs::remove_dir_all(&d).unwrap();
    }
}
