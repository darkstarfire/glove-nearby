//! What is kept: who can find this computer and the paired ones.

use crate::{hex, input::Side, key::Print, net::Msg, unhex};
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
    /// Where it is beside this computer, and how many times that was changed, here or there.
    #[serde(default)]
    pub side: Option<Side>,
    #[serde(default)]
    pub stamp: u64,
    /// It may see the desk of this computer while its arrow is here.
    #[serde(default)]
    pub show: bool,
    /// Its desk comes to this monitor while the arrow of this computer is there, if it allows.
    #[serde(default = "yes")]
    pub view: bool,
    /// The resolution of that desk here, by its lines: 1440, 1080, 720; 0: the one of this
    /// monitor. Fewer pixels are more pictures a second.
    #[serde(default)]
    pub lines: Option<u32>,
    /// What there was before `lines`: 1440 on a 4K monitor.
    #[serde(default, skip_serializing)]
    pub fluid: bool,
    /// The arrow goes there, and what came from there goes back, by pushing the edge.
    #[serde(default = "yes")]
    pub edge: bool,
    /// The shortcut that goes there and comes back ("Super+F1"); empty: none.
    #[serde(default)]
    pub keys: String,
}

/// How far the arrow has to push the edges of this computer, in points.
pub const PUSH: std::ops::RangeInclusive<u32> = 20..=120;

pub fn yes() -> bool {
    true
}

impl Peer {
    pub fn print(&self) -> Option<Print> {
        unhex(&self.id)?.try_into().ok()
    }
    pub fn lines(&self) -> u32 {
        self.lines.unwrap_or(if self.fluid { 1440 } else { 0 })
    }
    pub fn secret(&self) -> Vec<u8> {
        unhex(&self.secret).unwrap_or_default()
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Saved {
    pub visibility: Visibility,
    pub paired: Vec<Peer>,
    /// The keyboard of another computer also at the lock screen and in the password windows.
    pub locked: bool,
    /// What is copied goes along with the arrow.
    pub clipboard: bool,
    /// See `PUSH`.
    pub push: u32,
}

impl Default for Saved {
    fn default() -> Self {
        Self { visibility: Visibility::default(), paired: Vec::new(), locked: false, clipboard: true, push: 60 }
    }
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

    /// One computer in each side: who was where `id` is now leaves it. Who they are.
    pub fn make_room(&mut self, id: &str) -> Vec<String> {
        let side = self.saved.paired.iter().find(|p| p.id == id).and_then(|p| p.side);
        let mut out = Vec::new();
        for p in self.saved.paired.iter_mut().filter(|p| p.id != id && p.side.is_some() && p.side == side) {
            (p.side, p.stamp) = (None, p.stamp.saturating_add(1));
            out.push(p.id.clone());
        }
        out
    }

    /// What to tell that computer of its place.
    pub fn place_of(&self, id: &str) -> Msg {
        let p = self.saved.paired.iter().find(|p| p.id == id);
        Msg::Place { side: p.and_then(|p| p.side), stamp: p.map_or(0, |p| p.stamp) }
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
        let p = Peer { id: hex(&[7; 32]), name: "Mesa".into(), secret: hex(&[1; 32]), side: None, stamp: 0, show: false, view: true, lines: None, fluid: false, edge: true, keys: String::new() };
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
        s.add(Peer { id: "b".into(), side: Some(Side::Left), ..p.clone() }).unwrap();
        s.saved.paired[0].side = Some(Side::Left);
        assert_eq!(s.make_room(&p.id), ["b"]);
        assert_eq!((s.saved.paired[1].side, s.saved.paired[1].stamp), (None, 1));
        s.forget("b").unwrap();
        let old = |f: bool| serde_json::from_str::<Peer>(&format!(r#"{{"id":"a","name":"b","secret":"c","fluid":{f}}}"#)).unwrap().lines();
        assert_eq!((old(true), old(false)), (1440, 0));
        // The file of the first version.
        assert!(serde_json::from_str::<Saved>(r#"{"visibility":"paired","paired":[{"id":"a","name":"b","secret":"c"}]}"#).is_ok_and(|s| s.clipboard && s.push == 60 && s.paired[0].edge && s.paired[0].keys.is_empty()));
        assert!(s.forget(&p.id).unwrap().is_some() && s.saved.paired.is_empty());
        // A broken file is not "nothing paired".
        std::fs::write(d.join("devices.json"), "{").unwrap();
        assert!(Store::open(d.clone()).is_err());
        std::fs::remove_dir_all(&d).unwrap();
    }
}
