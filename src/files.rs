//! What was copied, and files, from one computer to the other, in streams of the link (input.rs).
//!
//! What was copied goes along with the arrow: a text or a picture whole, and of files only that
//! they exist (`Clip`). They come when the person pastes: `Fetch` asks for them, and the answer is
//! `Total`, then each `Entry` with its bytes, and `Done`. To send files is the same after a yes:
//! `Offer` asks the person there, and their computer fetches.
//!
//! Only what the person copied or sent can be fetched, by its number, and only by the computer it
//! was for. What comes is written in a new folder; the names cannot leave it, and the links are
//! made last, so that nothing is written through one.

use crate::input::Side;
use crate::net::{self, Msg};
use crate::service::Service;
use crate::{hex, random};
use quinn::{Connection, ReadError, ReadExactError, RecvStream, SendStream, WriteError};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::{HashMap, HashSet};
use std::fs;
use std::io::{self, Read, Write};
use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt};
use std::path::{Component, Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, SystemTime};
use tokio::sync::{Notify, mpsc};

/// The most of a text or a picture that goes along with the arrow.
const CLIP_MAX: u64 = 32 << 20;
const CHUNK: usize = 256 << 10;
/// The files that were pasted stay this long, for who copies them slowly.
const KEEP: Duration = Duration::from_secs(3600);
/// Why a stream was cut.
const CANCELLED: u8 = 1;
const SOURCE: u8 = 2;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Why {
    /// By the person here, or there.
    Cancelled,
    Refused,
    /// The connection fell, or it is not there.
    Lost,
    /// No room in the disk here.
    Full,
    /// A file there could not be read, or is no longer there.
    Source,
    /// It could not be written here.
    Write,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
enum Phase {
    Asking,
    Going,
    Done,
    Failed,
}

struct Transfer {
    turn: u64,
    /// The number of the offer.
    id: u64,
    peer: String,
    name: String,
    incoming: bool,
    /// Pasted: nobody is asked.
    paste: bool,
    names: Vec<String>,
    files: u64,
    total: u64,
    done: Arc<AtomicU64>,
    phase: Phase,
    why: Option<Why>,
    saved: Vec<PathBuf>,
    stop: Arc<Notify>,
}

/// What a paired computer may fetch.
struct Offer {
    peer: String,
    paths: Vec<PathBuf>,
    /// The transfer of who sends; none for what was copied.
    turn: Option<u64>,
}

#[derive(Default)]
pub struct Files {
    transfers: Vec<Transfer>,
    offers: HashMap<u64, Offer>,
    turn: u64,
}

#[derive(Serialize)]
pub struct View {
    turn: u64,
    incoming: bool,
    paste: bool,
    name: String,
    names: Vec<String>,
    files: u64,
    total: u64,
    done: u64,
    phase: Phase,
    why: Option<Why>,
    saved: Vec<String>,
}

impl Files {
    pub fn view(&self) -> Vec<View> {
        self.transfers.iter().map(|t| View { turn: t.turn, incoming: t.incoming, paste: t.paste, name: t.name.clone(), names: t.names.clone(), files: t.files, total: t.total, done: t.done.load(Ordering::Relaxed), phase: t.phase, why: t.why, saved: t.saved.iter().map(|p| p.to_string_lossy().into_owned()).collect() }).collect()
    }

    /// A link is needed with this one, even without a place beside this computer.
    pub fn needs(&self, peer: &str) -> bool {
        self.transfers.iter().any(|t| t.peer == peer && matches!(t.phase, Phase::Asking | Phase::Going))
    }

    fn get(&mut self, turn: u64) -> Option<&mut Transfer> {
        self.transfers.iter_mut().find(|t| t.turn == turn)
    }

    #[allow(clippy::too_many_arguments)]
    fn begin(&mut self, id: u64, peer: &str, name: String, incoming: bool, paste: bool, names: Vec<String>, files: u64, total: u64) -> u64 {
        self.turn += 1;
        let phase = if paste { Phase::Going } else { Phase::Asking };
        self.transfers.push(Transfer { turn: self.turn, id, peer: peer.into(), name, incoming, paste, names, files, total, done: Arc::default(), phase, why: None, saved: Vec::new(), stop: Arc::default() });
        self.turn
    }

    fn end(&mut self, turn: u64, r: Result<Vec<PathBuf>, Why>) {
        let Some(t) = self.get(turn).filter(|t| matches!(t.phase, Phase::Asking | Phase::Going)) else { return };
        match r {
            Ok(saved) => (t.phase, t.saved) = (Phase::Done, saved),
            Err(w) => (t.phase, t.why) = (Phase::Failed, Some(w)),
        }
        self.offers.retain(|_, o| o.turn != Some(turn));
    }

    /// The link fell: nobody answers any more. What was going sees it by itself.
    pub fn unlinked(&mut self, peer: &str) {
        for turn in self.transfers.iter().filter(|t| t.peer == peer && t.phase == Phase::Asking && t.incoming).map(|t| t.turn).collect::<Vec<_>>() {
            self.end(turn, Err(Why::Lost));
        }
    }

    /// Forgotten: nothing more goes to it.
    pub fn forget(&mut self, peer: &str) {
        self.offers.retain(|_, o| o.peer != peer);
        for t in self.transfers.iter().filter(|t| t.peer == peer) {
            t.stop.notify_one();
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Kind {
    Dir,
    File,
    /// Its bytes are where it points to.
    Link,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Entry {
    path: String,
    kind: Kind,
    size: u64,
    exec: bool,
    /// Seconds since 1970.
    time: u64,
}

/// Something of a transfer, from the disk to the network or the other way.
enum Part {
    Entry(Entry),
    Bytes(Vec<u8>),
    Chunk(quinn::Chunk),
}

// --- the disk ---------------------------------------------------------------------------------

/// All that is in `paths`, each folder before what is in it.
fn walk(paths: &[PathBuf]) -> io::Result<Vec<(PathBuf, Entry)>> {
    fn add(p: &Path, name: String, top: bool, out: &mut Vec<(PathBuf, Entry)>) -> io::Result<()> {
        // What the person chose is sent itself, not as a link to a place of this computer.
        let m = if top { fs::metadata(p)? } else { fs::symlink_metadata(p)? };
        let kind = match m.file_type() {
            t if t.is_dir() => Kind::Dir,
            t if t.is_file() => Kind::File,
            t if t.is_symlink() => Kind::Link,
            _ => return Ok(()),
        };
        let size = match kind {
            Kind::Dir => 0,
            Kind::File => m.len(),
            Kind::Link => fs::read_link(p)?.as_os_str().len() as u64,
        };
        let e = Entry { path: name.clone(), kind, size, exec: m.mode() & 0o100 != 0, time: m.mtime().max(0) as u64 };
        out.push((p.into(), e));
        if kind == Kind::Dir {
            let mut inside: Vec<_> = fs::read_dir(p)?.collect::<Result<_, _>>()?;
            inside.sort_by_key(|e| e.file_name());
            for e in inside {
                add(&e.path(), format!("{name}/{}", e.file_name().to_string_lossy()), false, out)?;
            }
        }
        Ok(())
    }
    let (mut out, mut used) = (Vec::new(), HashSet::new());
    for p in paths {
        let name = p.file_name().ok_or(io::ErrorKind::InvalidInput)?.to_string_lossy().into_owned();
        let mut n = name.clone();
        let mut k = 2;
        while !used.insert(n.clone()) {
            n = numbered(&name, k);
            k += 1;
        }
        add(p, n, true, &mut out)?;
    }
    Ok(out)
}

/// "foto.png" → "foto 2.png".
fn numbered(name: &str, k: u32) -> String {
    match name.rfind('.').filter(|i| *i > 0) {
        Some(i) => format!("{} {k}{}", &name[..i], &name[i..]),
        None => format!("{name} {k}"),
    }
}

/// Reads all of it into the channel.
fn read_out(all: Vec<(PathBuf, Entry)>, to: &mpsc::Sender<Part>) -> io::Result<()> {
    let gone = |_| io::Error::from(io::ErrorKind::BrokenPipe);
    for (p, e) in all {
        let (kind, mut left) = (e.kind, e.size);
        match kind {
            Kind::Dir => to.blocking_send(Part::Entry(e)).map_err(gone)?,
            Kind::Link => {
                let target = fs::read_link(&p)?.into_os_string().into_encoded_bytes();
                if target.len() as u64 != left {
                    return Err(io::ErrorKind::InvalidData.into());
                }
                to.blocking_send(Part::Entry(e)).map_err(gone)?;
                to.blocking_send(Part::Bytes(target)).map_err(gone)?;
            }
            Kind::File => {
                let mut f = fs::OpenOptions::new().read(true).custom_flags(libc::O_NONBLOCK | libc::O_CLOEXEC).open(&p)?;
                to.blocking_send(Part::Entry(e)).map_err(gone)?;
                while left > 0 {
                    let mut b = vec![0; CHUNK.min(left as usize)];
                    let n = f.read(&mut b)?;
                    if n == 0 {
                        return Err(io::ErrorKind::UnexpectedEof.into());
                    }
                    b.truncate(n);
                    left -= n as u64;
                    to.blocking_send(Part::Bytes(b)).map_err(gone)?;
                }
            }
        }
    }
    Ok(())
}

/// Where an entry goes in `dir`. None: a name that would leave it.
fn place(dir: &Path, name: &str) -> Option<PathBuf> {
    let ok = !name.is_empty() && name.len() < 4096 && !name.contains('\0') && name.split('/').all(|c| !c.is_empty() && c.len() <= 255) && Path::new(name).components().all(|c| matches!(c, Component::Normal(_))) && !name.split('/').any(|c| c == ".");
    ok.then(|| dir.join(name))
}

/// Writes what comes from the channel in `dir`, that is new. Returns what is at its top.
fn write_in(dir: &Path, mut from: mpsc::Receiver<Part>) -> io::Result<Vec<PathBuf>> {
    let bad = || io::Error::from(io::ErrorKind::InvalidData);
    let mut top = Vec::new();
    let mut links: Vec<(PathBuf, Vec<u8>)> = Vec::new();
    let mut file: Option<(fs::File, u64)> = None;
    let close = |f: Option<(fs::File, u64)>| {
        if let Some((f, time)) = f {
            let _ = f.set_modified(SystemTime::UNIX_EPOCH + Duration::from_secs(time.min(1 << 40)));
        }
    };
    while let Some(p) = from.blocking_recv() {
        let bytes = match &p {
            Part::Entry(e) => {
                close(file.take());
                let at = place(dir, &e.path).ok_or_else(bad)?;
                if !e.path.contains('/') {
                    top.push(at.clone());
                }
                match e.kind {
                    Kind::Dir => fs::create_dir(&at)?,
                    Kind::Link => links.push((at, Vec::new())),
                    Kind::File => {
                        let f = fs::OpenOptions::new().write(true).create_new(true).mode(if e.exec { 0o777 } else { 0o666 }).open(&at)?;
                        file = Some((f, e.time));
                    }
                }
                continue;
            }
            Part::Bytes(b) => &b[..],
            Part::Chunk(c) => &c.bytes[..],
        };
        match (&mut file, links.last_mut()) {
            (Some((f, _)), _) => f.write_all(bytes)?,
            (None, Some((_, to))) if to.len() + bytes.len() < 4096 => to.extend_from_slice(bytes),
            _ => return Err(bad()),
        }
    }
    close(file);
    for (at, to) in links {
        use std::os::unix::ffi::OsStrExt;
        std::os::unix::fs::symlink(std::ffi::OsStr::from_bytes(&to), at)?;
    }
    Ok(top)
}

/// A new folder, only for the person.
fn fresh(dir: &Path) -> io::Result<()> {
    let _ = fs::remove_dir_all(dir);
    fs::DirBuilder::new().recursive(true).mode(0o700).create(dir)
}

fn home() -> PathBuf {
    std::env::var_os("HOME").map(PathBuf::from).unwrap_or_else(|| "/tmp".into())
}

/// Where what is pasted waits: Glove moves it from here to the folder where it was pasted.
fn stage() -> PathBuf {
    std::env::var_os("XDG_CACHE_HOME").map(PathBuf::from).filter(|p| p.is_absolute()).unwrap_or_else(|| home().join(".cache")).join("glove/nearby")
}

fn downloads() -> PathBuf {
    let conf = std::env::var_os("XDG_CONFIG_HOME").map(PathBuf::from).unwrap_or_else(|| home().join(".config"));
    let text = fs::read_to_string(conf.join("user-dirs.dirs")).unwrap_or_default();
    text.lines()
        .find_map(|l| l.trim().strip_prefix("XDG_DOWNLOAD_DIR="))
        .map(|v| v.trim_matches('"'))
        .map(|v| v.strip_prefix("$HOME").map_or_else(|| PathBuf::from(v), |r| home().join(r.trim_start_matches('/'))))
        .filter(|p| p.is_absolute() && *p != home())
        .unwrap_or_else(|| home().join("Downloads"))
}

/// Out of the partial folder, each with a name that is free.
fn settle(from: Vec<PathBuf>, dir: &Path) -> io::Result<Vec<PathBuf>> {
    let mut out = Vec::new();
    for p in from {
        let name = p.file_name().unwrap_or_default().to_string_lossy().into_owned();
        let mut to = dir.join(&name);
        let mut k = 2;
        while to.symlink_metadata().is_ok() {
            to = dir.join(numbered(&name, k));
            k += 1;
        }
        fs::rename(&p, &to)?;
        out.push(to);
    }
    Ok(out)
}

fn written(e: io::Error) -> Why {
    match e.kind() {
        io::ErrorKind::StorageFull | io::ErrorKind::QuotaExceeded => Why::Full,
        _ => Why::Write,
    }
}

fn cut(e: ReadError) -> Why {
    match e {
        ReadError::Reset(c) if c == CANCELLED.into() => Why::Cancelled,
        ReadError::Reset(_) => Why::Source,
        _ => Why::Lost,
    }
}

/// The next message of a stream that may be cut.
async fn next(rx: &mut RecvStream) -> Result<Msg, Why> {
    let broken = |e| match e {
        ReadExactError::ReadError(e) => cut(e),
        ReadExactError::FinishedEarly(_) => Why::Lost,
    };
    let mut n = [0; 4];
    rx.read_exact(&mut n).await.map_err(broken)?;
    let n = u32::from_be_bytes(n) as usize;
    if n > net::MSG_MAX {
        return Err(Why::Lost);
    }
    let mut b = vec![0; n];
    rx.read_exact(&mut b).await.map_err(broken)?;
    serde_json::from_slice(&b).map_err(|_| Why::Lost)
}

// --- the two sides ----------------------------------------------------------------------------

/// Asks for an offer and writes it in `dir`.
async fn fetch(c: &Connection, id: u64, dir: &Path, done: &AtomicU64, total: impl FnOnce(u64, u64)) -> Result<Vec<PathBuf>, Why> {
    let (mut tx, mut rx) = tokio::time::timeout(Duration::from_secs(8), c.open_bi()).await.map_err(|_| Why::Lost)?.map_err(|_| Why::Lost)?;
    net::send(&mut tx, &Msg::Fetch { id }).await.map_err(|_| Why::Lost)?;
    let _ = tx.finish();
    // A big folder takes a while to be looked at.
    let first = tokio::time::timeout(Duration::from_secs(120), next(&mut rx)).await.map_err(|_| Why::Lost)??;
    let Msg::Total { files, bytes } = first else { return Err(Why::Source) };
    total(files, bytes);
    fresh(dir).map_err(written)?;
    let (to, from) = mpsc::channel(16);
    let d = dir.to_path_buf();
    let writer = tokio::task::spawn_blocking(move || write_in(&d, from));
    let r = async {
        loop {
            match next(&mut rx).await? {
                Msg::Entry(e) => {
                    let mut left = if e.kind == Kind::Dir { 0 } else { e.size };
                    if to.send(Part::Entry(e)).await.is_err() {
                        return Ok(());
                    }
                    while left > 0 {
                        let c = rx.read_chunk(CHUNK.min(left as usize), true).await.map_err(cut)?.ok_or(Why::Lost)?;
                        let n = c.bytes.len() as u64;
                        left -= n;
                        // The writer stopped: it says why.
                        if to.send(Part::Chunk(c)).await.is_err() {
                            return Ok(());
                        }
                        done.fetch_add(n, Ordering::Relaxed);
                    }
                }
                Msg::Done => return Ok(()),
                _ => return Err(Why::Lost),
            }
        }
    }
    .await;
    drop(to);
    let w = writer.await.map_err(|_| Why::Write)?;
    r?;
    w.map_err(written)
}

/// Sends what is in `paths` to who asked.
async fn give(tx: &mut SendStream, paths: Vec<PathBuf>, done: &AtomicU64, total: impl FnOnce(u64, u64)) -> Result<(), Why> {
    let sent = |e: WriteError| if matches!(e, WriteError::Stopped(_)) { Why::Cancelled } else { Why::Lost };
    let all = tokio::task::spawn_blocking(move || walk(&paths)).await.map_err(|_| Why::Source)?.map_err(|_| Why::Source)?;
    let (files, bytes) = (all.iter().filter(|e| e.1.kind != Kind::Dir).count() as u64, all.iter().map(|e| e.1.size).sum());
    total(files, bytes);
    let framed = |m: &Msg| {
        let b = serde_json::to_vec(m).unwrap_or_default();
        [&(b.len() as u32).to_be_bytes()[..], &b].concat()
    };
    tx.write_all(&framed(&Msg::Total { files, bytes })).await.map_err(sent)?;
    let (to, mut from) = mpsc::channel(8);
    let reader = tokio::task::spawn_blocking(move || read_out(all, &to));
    while let Some(p) = from.recv().await {
        match p {
            Part::Entry(e) => tx.write_all(&framed(&Msg::Entry(e))).await.map_err(sent)?,
            Part::Bytes(b) => {
                tx.write_all(&b).await.map_err(sent)?;
                done.fetch_add(b.len() as u64, Ordering::Relaxed);
            }
            Part::Chunk(_) => {}
        }
    }
    reader.await.map_err(|_| Why::Source)?.map_err(|_| Why::Source)?;
    tx.write_all(&framed(&Msg::Done)).await.map_err(sent)?;
    let _ = tx.finish();
    // Until all of it arrived there.
    match tx.stopped().await {
        Ok(None) => Ok(()),
        Ok(Some(_)) => Err(Why::Cancelled),
        Err(_) => Err(Why::Lost),
    }
}

/// How the compositor and this service give each other what was copied: the types with the length
/// of each, and a file with all of them, one after the other.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Piece {
    pub mime: String,
    pub len: u64,
}

fn whole(data: &[Piece]) -> Option<u64> {
    let n = data.iter().try_fold(0u64, |n, p| n.checked_add(p.len))?;
    (n <= CLIP_MAX && data.len() <= 16 && data.iter().all(|p| p.mime.len() < 128)).then_some(n)
}

impl Service {
    /// The person copied something in this computer and the arrow goes to `side`.
    pub(crate) fn copied(self: &Arc<Self>, v: &Value) {
        let blob = v["path"].as_str().map(|p| {
            let b = fs::read(p);
            let _ = fs::remove_file(p);
            b.unwrap_or_default()
        });
        let side: Option<Side> = serde_json::from_value(v["side"].clone()).ok();
        let data: Vec<Piece> = serde_json::from_value(v["data"].clone()).unwrap_or_default();
        let paths: Vec<PathBuf> = serde_json::from_value(v["files"].clone()).unwrap_or_default();
        let (blob, id) = (blob.unwrap_or_default(), u64::from_be_bytes(random()) >> 11);
        if whole(&data) != Some(blob.len() as u64) || (paths.is_empty() && data.is_empty()) {
            return;
        }
        let conn = {
            let mut s = self.lock();
            let Some(peer) = s.store.saved.paired.iter().find(|p| p.side.is_some() && p.side == side).map(|p| p.id.clone()) else { return };
            if !s.store.saved.clipboard {
                return;
            }
            // Only the last thing copied can be fetched.
            s.files.offers.retain(|_, o| o.peer != peer || o.turn.is_some());
            if !paths.is_empty() {
                s.files.offers.insert(id, Offer { peer: peer.clone(), paths: paths.clone(), turn: None });
            }
            let Some(c) = s.input.conn(&peer) else { return };
            c
        };
        let names = names(&paths);
        tokio::spawn(async move {
            let Ok(Ok((mut tx, _rx))) = tokio::time::timeout(Duration::from_secs(8), conn.open_bi()).await else { return };
            let files = paths.len() as u64;
            if net::send(&mut tx, &Msg::Clip { id, data, files, names }).await.is_ok() && tx.write_all(&blob).await.is_ok() {
                let _ = tx.finish();
                let _ = tx.stopped().await;
            }
        });
    }

    /// The streams that the other side opens in a link, until it ends.
    pub(crate) async fn streams(self: Arc<Self>, c: Connection, who: String) {
        while let Ok((tx, mut rx)) = c.accept_bi().await {
            let (svc, who) = (self.clone(), who.clone());
            tokio::spawn(async move {
                match net::read_soon(&mut rx).await {
                    Ok(Msg::Clip { id, data, files, names }) => {
                        if let Some(n) = whole(&data)
                            && let Ok(blob) = rx.read_to_end(n as usize).await
                            && blob.len() as u64 == n
                        {
                            svc.clip_came(&who, id, data, files, names, &blob);
                        }
                    }
                    Ok(Msg::Fetch { id }) => svc.fetched(&who, id, tx).await,
                    Ok(Msg::Screen { turn, w, h, scale, arrow }) => svc.show_screen(&who, turn, (w, h, scale), arrow, tx, rx).await,
                    _ => {}
                }
            });
        }
    }

    fn clip_came(&self, who: &str, id: u64, data: Vec<Piece>, files: u64, names: Vec<String>, blob: &[u8]) {
        let s = self.lock();
        let Some(side) = s.store.saved.paired.iter().find(|p| p.id == who).and_then(|p| p.side) else { return };
        if !s.store.saved.clipboard || !s.input.has_desk() {
            return;
        }
        let mut v = json!({"do": "clip", "side": side, "id": id, "data": data, "files": files, "names": tidy(names)});
        if !blob.is_empty() {
            let Some(dir) = std::env::var_os("XDG_RUNTIME_DIR") else { return };
            let p = PathBuf::from(dir).join(format!("glove-nearby-clip-{}", hex(&random::<8>())));
            let ok = fs::OpenOptions::new().write(true).create_new(true).mode(0o600).open(&p).and_then(|mut f| f.write_all(blob));
            if ok.is_err() {
                let _ = fs::remove_file(&p);
                return;
            }
            v["path"] = json!(p);
        }
        s.input.desk(v);
    }

    /// The person pasted here files that were copied in the computer of `side`.
    pub(crate) fn paste(self: &Arc<Self>, v: &Value) {
        let side: Option<Side> = serde_json::from_value(v["side"].clone()).ok();
        let Some(id) = v["id"].as_u64() else { return };
        let found = {
            let mut s = self.lock();
            let p = s.store.saved.paired.iter().find(|p| p.side.is_some() && p.side == side).map(|p| (p.id.clone(), p.name.clone()));
            p.and_then(|(peer, name)| {
                let c = s.input.conn(&peer)?;
                let t = s.files.begin(id, &peer, name, true, true, Vec::new(), 0, 0);
                Some((c, t))
            })
        };
        let Some((c, turn)) = found else {
            self.lock().input.desk(json!({"do": "fetched", "id": id, "why": Why::Lost}));
            return;
        };
        let svc = self.clone();
        tokio::spawn(async move {
            // Something quick needs no window.
            let window = async {
                tokio::time::sleep(Duration::from_millis(700)).await;
                svc.tell();
                open_window(turn);
                std::future::pending::<()>().await
            };
            // Each time in another folder: what is there may be moving out.
            let dir = stage().join(hex(&random::<8>()));
            let r = tokio::select! { r = svc.bring(&c, turn, id, &dir) => r, () = window => Err(Why::Lost) };
            svc.lock().input.desk(match &r {
                Ok(p) => json!({"do": "fetched", "id": id, "paths": p}),
                Err(w) => json!({"do": "fetched", "id": id, "why": w}),
            });
            let ok = r.is_ok();
            svc.over(turn, r);
            if ok {
                tokio::time::sleep(KEEP).await;
            }
            let _ = tokio::task::spawn_blocking(move || fs::remove_dir_all(dir)).await;
        });
    }

    /// Fetches, showing how it goes, until the end or until the person stops it.
    async fn bring(self: &Arc<Self>, c: &Connection, turn: u64, id: u64, dir: &Path) -> Result<Vec<PathBuf>, Why> {
        let (done, stop) = self.going(turn)?;
        let total = |files, bytes| self.total(turn, files, bytes);
        tokio::select! {
            r = fetch(c, id, dir, &done, total) => r,
            () = stop.notified() => Err(Why::Cancelled),
            () = self.pace(&done) => Err(Why::Lost),
        }
    }

    fn going(&self, turn: u64) -> Result<(Arc<AtomicU64>, Arc<Notify>), Why> {
        let mut s = self.lock();
        let t = s.files.get(turn).filter(|t| matches!(t.phase, Phase::Asking | Phase::Going)).ok_or(Why::Cancelled)?;
        t.phase = Phase::Going;
        Ok((t.done.clone(), t.stop.clone()))
    }

    fn total(&self, turn: u64, files: u64, bytes: u64) {
        if let Some(t) = self.lock().files.get(turn) {
            (t.files, t.total) = (files, bytes);
        }
        self.tell();
    }

    /// Tells the screens how it goes, while it goes.
    async fn pace(&self, done: &AtomicU64) {
        let mut last = 0;
        loop {
            tokio::time::sleep(Duration::from_millis(200)).await;
            let n = done.load(Ordering::Relaxed);
            if n != last {
                last = n;
                self.tell();
            }
        }
    }

    /// The end of a transfer. How it ended stays a while, for the window to show.
    fn over(self: &Arc<Self>, turn: u64, r: Result<Vec<PathBuf>, Why>) {
        self.lock().files.end(turn, r);
        self.tell();
        let svc = self.clone();
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_secs(20)).await;
            svc.lock().files.transfers.retain(|t| t.turn != turn);
            svc.tell();
        });
    }

    /// The other side fetches what was offered to it.
    async fn fetched(self: &Arc<Self>, who: &str, id: u64, mut tx: SendStream) {
        let offer = self.lock().files.offers.get(&id).filter(|o| o.peer == who).map(|o| (o.paths.clone(), o.turn));
        let Some((paths, turn)) = offer else {
            let _ = tx.reset(SOURCE.into());
            return;
        };
        let r = match turn.map(|t| (t, self.going(t))) {
            None => give(&mut tx, paths, &AtomicU64::new(0), |_, _| ()).await,
            Some((_, Err(w))) => Err(w),
            Some((turn, Ok((done, stop)))) => tokio::select! {
                r = give(&mut tx, paths, &done, |f, b| self.total(turn, f, b)) => r,
                () = stop.notified() => Err(Why::Cancelled),
                () = self.pace(&done) => Err(Why::Lost),
            },
        };
        match r {
            Err(Why::Cancelled) => drop(tx.reset(CANCELLED.into())),
            Err(_) => drop(tx.reset(SOURCE.into())),
            Ok(()) => {}
        }
        if let Some(turn) = turn {
            self.over(turn, r.map(|()| Vec::new()));
        }
    }

    /// The person sends files to a paired computer.
    pub(crate) fn send_files(self: &Arc<Self>, peer: String, paths: Vec<PathBuf>) {
        let id = u64::from_be_bytes(random()) >> 11;
        let turn = {
            let mut s = self.lock();
            let Some(name) = s.store.saved.paired.iter().find(|p| p.id == peer).map(|p| p.name.clone()) else { return };
            if paths.is_empty() || !paths.iter().all(|p| p.is_absolute()) {
                return;
            }
            let turn = s.files.begin(id, &peer, name, false, false, names(&paths), paths.len() as u64, 0);
            s.files.offers.insert(id, Offer { peer: peer.clone(), paths: paths.clone(), turn: Some(turn) });
            turn
        };
        // The link comes, if there is none.
        self.tell();
        open_window(turn);
        let svc = self.clone();
        tokio::spawn(async move {
            let ready = async {
                let sizes = tokio::task::spawn_blocking(move || walk(&paths)).await.map_err(|_| Why::Source)?.map_err(|_| Why::Source)?;
                let (files, bytes) = (sizes.iter().filter(|e| e.1.kind != Kind::Dir).count() as u64, sizes.iter().map(|e| e.1.size).sum());
                svc.total(turn, files, bytes);
                let mut news = svc.changed.subscribe();
                let linked = async {
                    while !svc.lock().input.links.contains_key(&peer) {
                        if news.changed().await.is_err() {
                            return;
                        }
                    }
                };
                tokio::time::timeout(Duration::from_secs(12), linked).await.map_err(|_| Why::Lost)?;
                let mut s = svc.lock();
                let names = s.files.get(turn).filter(|t| t.phase == Phase::Asking).map(|t| t.names.clone()).ok_or(Why::Cancelled)?;
                s.input.link(&peer, Msg::Offer { id, files, bytes, names });
                Ok(())
            };
            if let Err(w) = ready.await {
                svc.over(turn, Err(w));
                return;
            }
            // Until the answer, or until the link falls.
            let mut news = svc.changed.subscribe();
            loop {
                {
                    let mut s = svc.lock();
                    if s.files.get(turn).is_none_or(|t| t.phase != Phase::Asking) {
                        return;
                    }
                    if !s.input.links.contains_key(&peer) {
                        break;
                    }
                }
                if news.changed().await.is_err() {
                    return;
                }
            }
            svc.over(turn, Err(Why::Lost));
        });
    }

    /// A paired computer wants to send files.
    pub(crate) fn offered(self: &Arc<Self>, who: &str, id: u64, files: u64, bytes: u64, names: Vec<String>) {
        let turn = {
            let mut s = self.lock();
            let Some(name) = s.store.saved.paired.iter().find(|p| p.id == who).map(|p| p.name.clone()) else { return };
            // One question at a time from each one.
            if s.files.transfers.iter().any(|t| t.peer == who && t.incoming && t.phase == Phase::Asking) {
                s.input.link(who, Msg::Refused { id });
                return;
            }
            s.files.begin(id, who, name, true, false, tidy(names), files, bytes)
        };
        self.tell();
        open_window(turn);
    }

    /// The person there does not want it, or here gave up before the answer.
    pub(crate) fn turned_down(self: &Arc<Self>, who: &str, id: u64) {
        let turn = self.lock().files.transfers.iter().find(|t| t.peer == who && t.id == id && t.phase == Phase::Asking).map(|t| (t.turn, t.incoming));
        if let Some((turn, incoming)) = turn {
            self.over(turn, Err(if incoming { Why::Cancelled } else { Why::Refused }));
        }
    }

    pub(crate) fn accept(self: &Arc<Self>, turn: u64, yes: bool) {
        let (conn, peer, id) = {
            let mut s = self.lock();
            let Some(t) = s.files.get(turn).filter(|t| t.incoming && !t.paste && t.phase == Phase::Asking) else { return };
            let (peer, id) = (t.peer.clone(), t.id);
            if yes {
                t.phase = Phase::Going;
            }
            (s.input.conn(&peer), peer, id)
        };
        if !yes {
            self.lock().input.link(&peer, Msg::Refused { id });
            self.over(turn, Err(Why::Cancelled));
            return;
        }
        let Some(c) = conn else { return self.over(turn, Err(Why::Lost)) };
        self.tell();
        let svc = self.clone();
        tokio::spawn(async move {
            let to = downloads();
            let part = to.join(".glove-partial").join(format!("{id:x}"));
            let r = svc.bring(&c, turn, id, &part).await.and_then(|p| settle(p, &to).map_err(written));
            let _ = tokio::task::spawn_blocking(move || {
                let _ = fs::remove_dir_all(&part);
                // Only when there is no other one going.
                part.parent().map(fs::remove_dir)
            })
            .await;
            svc.over(turn, r);
        });
    }

    /// The person stops a transfer, or closes the window of one that ended.
    pub(crate) fn stop(self: &Arc<Self>, turn: u64) {
        let asking = {
            let mut s = self.lock();
            let Some(t) = s.files.get(turn) else { return };
            match t.phase {
                Phase::Going => {
                    t.stop.notify_one();
                    return;
                }
                Phase::Asking => {
                    let (peer, id) = (t.peer.clone(), t.id);
                    s.input.link(&peer, Msg::Refused { id });
                    true
                }
                Phase::Done | Phase::Failed => {
                    s.files.transfers.retain(|t| t.turn != turn);
                    false
                }
            }
        };
        if asking { self.over(turn, Err(Why::Cancelled)) } else { self.tell() }
    }
}

/// The first names, for the person to know what it is.
fn names(paths: &[PathBuf]) -> Vec<String> {
    tidy(paths.iter().take(3).filter_map(|p| Some(p.file_name()?.to_string_lossy().into_owned())).collect())
}

fn tidy(names: Vec<String>) -> Vec<String> {
    names.into_iter().take(3).map(|n| clean_file(&n)).collect()
}

/// A name of a file as one line to be shown.
fn clean_file(n: &str) -> String {
    n.chars().filter(|c| !c.is_control() && !matches!(c, '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}')).take(255).collect()
}

/// Nothing from another run is worth.
pub fn clean() {
    let _ = fs::remove_dir_all(stage());
    let _ = fs::remove_dir_all(downloads().join(".glove-partial"));
}

fn open_window(turn: u64) {
    let cmd = std::env::var("GLOVE_NEARBY_WINDOW").unwrap_or_else(|_| "glove-prefs".into());
    crate::service::open(&format!("{cmd} --nearby-transfer {turn}"));
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    fn dir(n: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("glove-nearby-files-{n}-{}", std::process::id()));
        fresh(&d).unwrap();
        d
    }

    fn put(parts: Vec<Part>, to: &Path) -> io::Result<Vec<PathBuf>> {
        let (tx, rx) = mpsc::channel(64);
        parts.into_iter().for_each(|p| tx.try_send(p).ok().unwrap());
        drop(tx);
        write_in(to, rx)
    }

    fn entry(path: &str, kind: Kind, size: u64) -> Part {
        Part::Entry(Entry { path: path.into(), kind, size, exec: false, time: 1 })
    }

    #[test]
    fn a_folder_goes_and_comes_whole() {
        let (a, b) = (dir("a"), dir("b"));
        fs::create_dir_all(a.join("one/pasta vazia")).unwrap();
        fs::write(a.join("one/ação.txt"), "olá").unwrap();
        fs::write(a.join("one/empty"), "").unwrap();
        fs::write(a.join("one/run"), vec![7; CHUNK * 2 + 5]).unwrap();
        fs::set_permissions(a.join("one/run"), fs::Permissions::from_mode(0o755)).unwrap();
        std::os::unix::fs::symlink("run", a.join("one/link")).unwrap();
        fs::create_dir(a.join("two")).unwrap();
        fs::write(a.join("two/empty"), "x").unwrap();
        // Two of the same name, of different folders.
        let all = walk(&[a.join("one"), a.join("one/empty"), a.join("two/empty")]).unwrap();
        let (tx, rx) = mpsc::channel(64);
        read_out(all, &tx).unwrap();
        drop(tx);
        let top = write_in(&b, rx).unwrap();
        assert_eq!(top, [b.join("one"), b.join("empty"), b.join("empty 2")]);
        assert_eq!(fs::read_to_string(b.join("one/ação.txt")).unwrap(), "olá");
        assert_eq!(fs::read(b.join("one/run")).unwrap(), vec![7; CHUNK * 2 + 5]);
        assert!(fs::metadata(b.join("one/run")).unwrap().mode() & 0o100 != 0);
        assert!(b.join("one/pasta vazia").is_dir());
        assert_eq!(fs::read_link(b.join("one/link")).unwrap(), Path::new("run"));
        assert_eq!(fs::read_to_string(b.join("empty 2")).unwrap(), "x");
        let time = |p: PathBuf| fs::metadata(p).unwrap().mtime();
        assert_eq!(time(a.join("one/run")), time(b.join("one/run")));
        [a, b].iter().for_each(|d| fs::remove_dir_all(d).unwrap());
    }

    #[test]
    fn nothing_leaves_the_folder() {
        let d = dir("out");
        for n in ["../x", "/etc/x", "a/../../x", "", "a//b", ".", "./a", "a/.", "a/", "a\0b"] {
            assert!(put(vec![entry(n, Kind::File, 0)], &d).is_err(), "{n:?}");
        }
        // Not through a link either: it is only made at the end.
        let r = put(vec![entry("l", Kind::Link, 4), Part::Bytes(b"/tmp".to_vec()), entry("l/x", Kind::File, 0)], &d);
        assert!(r.is_err());
        // Nor over what is there.
        fs::write(d.join("f"), "mine").unwrap();
        assert!(put(vec![entry("f", Kind::File, 0)], &d).is_err());
        assert_eq!(fs::read_to_string(d.join("f")).unwrap(), "mine");
        fs::remove_dir_all(d).unwrap();
    }

    #[test]
    fn a_name_that_is_taken_gets_a_number() {
        let (a, b) = (dir("c"), dir("d"));
        fs::write(a.join("foto.png"), "new").unwrap();
        fs::write(b.join("foto.png"), "old").unwrap();
        assert_eq!(settle(vec![a.join("foto.png")], &b).unwrap(), [b.join("foto 2.png")]);
        assert_eq!(fs::read_to_string(b.join("foto.png")).unwrap(), "old");
        assert_eq!((numbered(".bashrc", 2), numbered("pasta", 3)), (".bashrc 2".into(), "pasta 3".into()));
        [a, b].iter().for_each(|d| fs::remove_dir_all(d).unwrap());
    }
}
