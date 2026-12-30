//! The service: one per person, with a local socket (`$XDG_RUNTIME_DIR/glove-nearby.sock`) that
//! speaks lines of JSON. Each change sends the whole state to who is connected:
//!
//! ```text
//! {"name":"mesa","visibility":"paired","port":53327,"devices":[{"id":"…","name":"sala",
//!  "paired":true,"near":true,"changed":false}],"pairing":null,"last":null}
//! ```
//!
//! and takes: `{"do":"open"}` (the screen of the nearby computers is open: while this connection
//! lives, everyone finds this one), `{"do":"visibility","value":"nobody|paired|everyone"}`,
//! `{"do":"pair","id":"…"}`, `{"do":"answer","yes":true}`, `{"do":"cancel"}`, `{"do":"forget","id":"…"}`,
//! `{"do":"place","id":"…","side":"left|right|top|bottom"|null}` (where it is beside this one, for
//! the keyboard and the mouse: input.rs) and `{"do":"locked","value":true}` (their input also at the
//! lock screen here), `{"do":"clipboard","value":true}` (what is copied goes along with the arrow),
//! `{"do":"lines","id":"…","value":1080}` (the resolution of its desk here; 0: the one of the monitor),
//! `{"do":"edge","id":"…","value":true}` (the arrow passes by pushing the edge),
//! `{"do":"keys","id":"…","value":"Super+F1"}` (the shortcut that goes there and comes back),
//! `{"do":"push","value":60}` (how far to push, from 20 to 120 points),
//! `{"do":"send","id":"…","paths":["/…"]}`, and for the `transfers` (files.rs)
//! `{"do":"accept","turn":1,"yes":true}` and `{"do":"stop","turn":1}`.

use crate::announce::{self, Who};
use crate::files::{self, Files};
use crate::input::{Input, Side};
use crate::key::{Key, Print};
use crate::net::{self, End, Gate, Msg, Want};
use crate::store::{self, Peer, Store, Visibility};
use crate::{clean_name, hex, random};
use mdns_sd::{ServiceDaemon, ServiceEvent, ServiceInfo};
use quinn::{Connection, Endpoint};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashMap, VecDeque};
use std::io;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, MutexGuard, RwLock};
use std::time::{Duration, Instant};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::{UnixListener, UnixStream};
use tokio::sync::{mpsc, watch};

/// Somebody the network tells of, as it came.
struct Seen {
    record: HashMap<String, String>,
    addrs: Vec<SocketAddr>,
}

struct Pairing {
    turn: u64,
    /// Asked by the other side.
    incoming: bool,
    name: String,
    code: Option<String>,
    /// The person here said yes, and waits for the other side.
    answered: bool,
    answer: mpsc::Sender<bool>,
    task: Option<tokio::task::AbortHandle>,
}

#[derive(Clone, Serialize)]
struct Last {
    /// Grows with each pairing, so that a screen knows a new ending from the one it showed.
    turn: u64,
    name: String,
    /// None: paired.
    end: Option<End>,
}

pub struct State {
    pub store: Store,
    pub input: Input,
    pub files: Files,
    name: String,
    port: u16,
    /// Connections with the screen open, and all of them.
    screens: usize,
    clients: usize,
    seen: BTreeMap<String, Seen>,
    pairing: Option<Pairing>,
    turn: u64,
    last: Option<Last>,
    /// Who was turned down, and when each of the last requests came.
    declined: HashMap<Print, Instant>,
    asked: VecDeque<Instant>,
}

pub struct Service {
    pub key: Key,
    state: Mutex<State>,
    pub changed: watch::Sender<u64>,
    gate: Arc<RwLock<Gate>>,
    pub endpoint: Endpoint,
    server: quinn::ServerConfig,
}

#[derive(Serialize)]
struct Device {
    id: String,
    name: String,
    paired: bool,
    near: bool,
    /// It has the name of a paired one that is not here, and another key.
    changed: bool,
    /// Where it is beside this one, and whether the input can go there now.
    side: Option<Side>,
    linked: bool,
    show: bool,
    view: bool,
    lines: u32,
    edge: bool,
    keys: String,
}

#[derive(Serialize)]
struct PairingView<'a> {
    turn: u64,
    incoming: bool,
    name: &'a str,
    code: Option<&'a str>,
    answered: bool,
}

#[derive(Serialize)]
struct View<'a> {
    version: &'static str,
    name: &'a str,
    visibility: Visibility,
    port: u16,
    locked: bool,
    clipboard: bool,
    push: u32,
    transfers: Vec<files::View>,
    devices: Vec<Device>,
    pairing: Option<PairingView<'a>>,
    last: Option<&'a Last>,
}

#[derive(Deserialize)]
#[serde(tag = "do", rename_all = "lowercase")]
enum Order {
    Open,
    Visibility { value: Visibility },
    Pair { id: String },
    Answer { yes: bool },
    Cancel,
    Forget { id: String },
    Place { id: String, side: Option<Side> },
    Locked { value: bool },
    Show { id: String, value: bool },
    View { id: String, value: bool },
    /// The resolution of that desk here, by its lines (0: the one of the monitor).
    Lines { id: String, value: u32 },
    /// Whether the arrow passes by pushing the edge; the shortcut to go there and come back; and
    /// how far to push, for all the edges of this computer.
    Edge { id: String, value: bool },
    Keys { id: String, value: String },
    Push { value: u32 },
    Clipboard { value: bool },
    Send { id: String, paths: Vec<PathBuf> },
    Accept { turn: u64, yes: bool },
    Stop { turn: u64 },
}

impl State {
    /// Everyone finds this computer: the person chose it, or has the screen open now.
    fn everyone(&self) -> bool {
        match self.store.saved.visibility {
            Visibility::Nobody => false,
            Visibility::Everyone => true,
            Visibility::Paired => self.screens > 0,
        }
    }

    /// Whether there is a reason to be running with no screen open.
    fn needed(&self) -> bool {
        match self.store.saved.visibility {
            Visibility::Nobody => false,
            Visibility::Everyone => true,
            Visibility::Paired => !self.store.saved.paired.is_empty(),
        }
    }

    fn who(&self, me: &Print, s: &Seen) -> Option<Who> {
        announce::who(me, &self.store.saved.paired, |k| s.record.get(k).map(String::as_str))
    }

    fn devices(&self, me: &Print) -> Vec<Device> {
        let found: Vec<Who> = self.seen.values().filter_map(|s| self.who(me, s)).collect();
        let mut out: Vec<Device> = self.store.saved.paired.iter().map(|p| Device { id: p.id.clone(), name: p.name.clone(), paired: true, near: self.input.links.contains_key(&p.id) || found.contains(&Who::Paired(p.id.clone())), changed: false, side: p.side, linked: self.input.links.contains_key(&p.id), show: p.show, view: p.view, lines: p.lines(), edge: p.edge, keys: p.keys.clone() }).collect();
        for w in &found {
            let Who::Other { key, name } = w else { continue };
            let id = hex(key);
            if !out.iter().any(|d| d.id == id) {
                let changed = out.iter().any(|d| d.paired && !d.near && d.name == *name);
                out.push(Device { id, name: name.clone(), paired: false, near: true, changed, side: None, linked: false, show: false, view: true, lines: 0, edge: true, keys: String::new() });
            }
        }
        out
    }

    /// Where the one with this id is.
    pub fn addrs(&self, me: &Print, id: &str) -> Vec<SocketAddr> {
        let mut a: Vec<SocketAddr> = self
            .seen
            .values()
            .filter(|s| match self.who(me, s) {
                Some(Who::Paired(p)) => p == id,
                Some(Who::Other { key, .. }) => hex(&key) == id,
                None => false,
            })
            .flat_map(|s| s.addrs.clone())
            .collect();
        a.sort_by_key(|a| a.is_ipv6());
        a.dedup();
        a
    }
}

fn host_name() -> String {
    let n = std::env::var("GLOVE_NEARBY_NAME").ok().or_else(|| std::fs::read_to_string("/proc/sys/kernel/hostname").ok()).unwrap_or_default();
    let n = clean_name(&n);
    if n.is_empty() { "Glove".into() } else { n }
}

fn runtime() -> io::Result<PathBuf> {
    std::env::var_os("XDG_RUNTIME_DIR").map(PathBuf::from).ok_or_else(|| io::Error::other("no XDG_RUNTIME_DIR"))
}

impl Service {
    pub fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// After any change: who may come in, and the news to the screens and to the announcement.
    pub fn tell(&self) {
        {
            let s = self.lock();
            let mut g = self.gate.write().unwrap_or_else(|e| e.into_inner());
            g.open = s.everyone();
            g.known = s.store.saved.paired.iter().filter_map(Peer::print).collect();
            // Nobody: not even the door.
            let shut = s.store.saved.visibility == Visibility::Nobody;
            self.endpoint.set_server_config((!shut).then(|| self.server.clone()));
        }
        self.changed.send_modify(|n| *n += 1);
    }

    fn view(&self) -> String {
        let s = self.lock();
        let v = View {
            version: env!("CARGO_PKG_VERSION"),
            name: &s.name,
            visibility: s.store.saved.visibility,
            port: s.port,
            locked: s.store.saved.locked,
            clipboard: s.store.saved.clipboard,
            push: s.store.saved.push,
            transfers: s.files.view(),
            devices: s.devices(&self.key.print),
            pairing: s.pairing.as_ref().map(|p| PairingView { turn: p.turn, incoming: p.incoming, name: &p.name, code: p.code.as_deref(), answered: p.answered }),
            last: s.last.as_ref(),
        };
        serde_json::to_string(&v).unwrap_or_default() + "\n"
    }

    /// Takes the one place of a pairing. None: there is one going on.
    fn begin(&self, incoming: bool, name: String) -> Option<(u64, mpsc::Receiver<bool>)> {
        let mut s = self.lock();
        if s.pairing.is_some() {
            return None;
        }
        let (tx, rx) = mpsc::channel(1);
        s.turn += 1;
        let turn = s.turn;
        s.pairing = Some(Pairing { turn, incoming, name, code: None, answered: false, answer: tx, task: None });
        Some((turn, rx))
    }

    fn show(&self, turn: u64, shown: net::Shown) {
        if let Some(p) = self.lock().pairing.as_mut().filter(|p| p.turn == turn) {
            (p.name, p.code) = (shown.name, Some(shown.code));
        }
        self.tell();
    }

    /// Not if the person gave up in the meantime.
    fn keep(&self, turn: u64, p: net::Paired) -> io::Result<()> {
        let mut s = self.lock();
        if s.pairing.as_ref().is_none_or(|p| p.turn != turn) {
            return Err(io::ErrorKind::Interrupted.into());
        }
        s.store.add(Peer { id: hex(&p.print), name: p.name, secret: hex(&p.secret), side: None, stamp: 0, show: false, view: true, lines: None, fluid: false, edge: true, keys: String::new() })
    }

    fn end(&self, turn: u64, r: Result<(), End>) {
        {
            let mut s = self.lock();
            let Some(p) = s.pairing.take_if(|p| p.turn == turn) else { return };
            s.last = Some(Last { turn, name: p.name, end: r.err() });
        }
        self.tell();
    }

    fn pair(self: &Arc<Self>, id: String) {
        let me = self.key.print;
        let (name, addrs, want) = {
            let s = self.lock();
            let Some(d) = s.devices(&me).into_iter().find(|d| d.id == id && !d.paired) else { return };
            let Some(want) = crate::unhex(&id).and_then(|k| k.try_into().ok()) else { return };
            (d.name, s.addrs(&me, &id), Want::Starts(want))
        };
        let Some((turn, answer)) = self.begin(false, name) else { return };
        let svc = self.clone();
        let t = tokio::spawn(async move {
            let r = async {
                let c = net::connect(&svc.endpoint, &svc.key, want, &addrs).await.map_err(|_| End::Unreachable)?;
                let name = svc.lock().name.clone();
                let r = net::ask(&c, &me, &name, |s| svc.show(turn, s), answer, |p| svc.keep(turn, p)).await;
                c.close(0u8.into(), b"");
                r
            }
            .await;
            svc.end(turn, r);
        });
        if let Some(p) = self.lock().pairing.as_mut().filter(|p| p.turn == turn) {
            p.task = Some(t.abort_handle());
        }
        self.tell();
    }

    /// Whether a request to pair may reach the person: one at a time, not from who was just
    /// turned down, and not a rain of them.
    fn may_ask(&self, who: &Print) -> bool {
        let mut s = self.lock();
        let now = Instant::now();
        let minute = Duration::from_secs(60);
        s.declined.retain(|_, t| now - *t < minute);
        while s.asked.front().is_some_and(|t| now - *t > minute) {
            s.asked.pop_front();
        }
        if !s.everyone() || s.pairing.is_some() || s.declined.contains_key(who) || s.asked.len() >= 6 {
            return false;
        }
        s.asked.push_back(now);
        true
    }

    async fn incoming(self: Arc<Self>, c: Connection) {
        let Some(who) = net::print(&c) else { return };
        let Ok(Ok((mut tx, mut rx))) = tokio::time::timeout(Duration::from_secs(8), c.accept_bi()).await else { return };
        match net::read_soon(&mut rx).await {
            Ok(Msg::Pair { name, commit }) => {
                let turn = if self.may_ask(&who) { self.begin(true, clean_name(&name)) } else { None };
                let Some((turn, answer)) = turn else {
                    let _ = net::send(&mut tx, &Msg::Busy).await;
                    let _ = tx.finish();
                    let _ = tokio::time::timeout(Duration::from_secs(2), tx.stopped()).await;
                    return;
                };
                let screen = self.lock().screens > 0;
                let me = self.lock().name.clone();
                let svc = self.clone();
                let shown = |s| {
                    svc.show(turn, s);
                    if !screen {
                        open_window();
                    }
                };
                let r = net::asked(&c, (tx, rx), &self.key.print, &me, name, commit, shown, answer, |p| self.keep(turn, p)).await;
                if matches!(r, Err(End::Declined | End::Timeout | End::Broken)) {
                    self.lock().declined.insert(who, Instant::now());
                }
                self.end(turn, r);
            }
            // Only the paired ones: the door may be open to everyone now.
            Ok(Msg::Link { side, stamp }) => {
                if self.lock().store.find(&who).is_some() {
                    self.link(c.clone(), tx, rx, hex(&who), false, Some((side, stamp))).await;
                }
            }
            // Only of its own pairing.
            Ok(Msg::Forget) => {
                let r = {
                    let mut s = self.lock();
                    s.input.drop_link(&hex(&who));
                    s.files.forget(&hex(&who));
                    s.store.forget(&hex(&who))
                };
                if matches!(r, Ok(Some(_))) {
                    self.tell();
                }
                let _ = net::send(&mut tx, &Msg::Kept).await;
                let _ = tx.finish();
                let _ = tokio::time::timeout(Duration::from_secs(2), tx.stopped()).await;
            }
            _ => {}
        }
        c.close(0u8.into(), b"");
    }

    fn forget(self: &Arc<Self>, id: &str) {
        let me = self.key.print;
        let (addrs, gone) = {
            let mut s = self.lock();
            let a = s.addrs(&me, id);
            s.input.drop_link(id);
            s.files.forget(id);
            (a, s.store.forget(id))
        };
        let Ok(Some(p)) = gone else { return };
        self.tell();
        // The other side forgets too, if it is there; if not, this side refuses it all the same.
        if let Some(print) = p.print().filter(|_| !addrs.is_empty()) {
            let svc = self.clone();
            tokio::spawn(async move {
                let Ok(c) = net::connect(&svc.endpoint, &svc.key, Want::Is(print), &addrs).await else { return };
                if let Ok((mut tx, mut rx)) = c.open_bi().await {
                    let _ = net::send(&mut tx, &Msg::Forget).await;
                    let _ = net::read_soon(&mut rx).await;
                }
                c.close(0u8.into(), b"");
            });
        }
    }

    fn order(self: &Arc<Self>, o: Order, screen: &mut bool) {
        match o {
            Order::Open => {
                if !std::mem::replace(screen, true) {
                    self.lock().screens += 1;
                }
                self.tell();
            }
            Order::Visibility { value } => {
                {
                    let mut s = self.lock();
                    let old = std::mem::replace(&mut s.store.saved.visibility, value);
                    if let Err(e) = s.store.save() {
                        eprintln!("glove-nearby: {e}");
                        s.store.saved.visibility = old;
                    }
                }
                self.tell();
            }
            Order::Pair { id } => self.pair(id),
            Order::Answer { yes } => {
                if let Some(p) = self.lock().pairing.as_mut().filter(|p| p.code.is_some() && !p.answered) {
                    p.answered = yes;
                    let _ = p.answer.try_send(yes);
                }
                self.tell();
            }
            // Before the code there is nobody to answer: the attempt just ends.
            Order::Cancel => {
                let turn = {
                    let mut s = self.lock();
                    let Some(p) = s.pairing.as_mut() else { return };
                    if p.code.is_some() && !p.answered {
                        let _ = p.answer.try_send(false);
                        return;
                    }
                    if p.code.is_none() {
                        let Some(t) = &p.task else { return };
                        t.abort();
                    }
                    // After a yes: the pairing sees that nobody waits for it any more, and tells
                    // the other side.
                    p.turn
                };
                self.end(turn, Err(End::Declined));
            }
            Order::Forget { id } => self.forget(&id),
            Order::Place { id, side } => {
                if let Err(e) = self.place(&id, side) {
                    eprintln!("glove-nearby: {e}");
                }
            }
            Order::Show { id, value } => self.set_peer(&id, |p| p.show = value),
            Order::View { id, value } => self.set_peer(&id, |p| p.view = value),
            Order::Lines { id, value } => self.set_peer(&id, |p| p.lines = Some(value)),
            Order::Edge { id, value } => self.set_peer(&id, |p| p.edge = value),
            // One shortcut goes to one computer: the last one that got it.
            Order::Keys { id, value } if value.len() <= 64 => self.set_all(|s| {
                if !s.paired.iter().any(|p| p.id == id) {
                    return;
                }
                for p in &mut s.paired {
                    if p.id == id {
                        p.keys = value.clone();
                    } else if p.keys.eq_ignore_ascii_case(&value) {
                        p.keys.clear();
                    }
                }
            }),
            Order::Keys { .. } => {}
            Order::Push { value } => self.set_all(|s| s.push = value.clamp(*store::PUSH.start(), *store::PUSH.end())),
            Order::Send { id, paths } => self.send_files(id, paths),
            Order::Accept { turn, yes } => self.accept(turn, yes),
            Order::Stop { turn } => self.stop(turn),
            Order::Clipboard { value } => {
                {
                    let mut s = self.lock();
                    s.store.saved.clipboard = value;
                    if let Err(e) = s.store.save() {
                        eprintln!("glove-nearby: {e}");
                        s.store.saved.clipboard = !value;
                    }
                }
                self.tell();
            }
            Order::Locked { value } => {
                {
                    let mut s = self.lock();
                    s.store.saved.locked = value;
                    if let Err(e) = s.store.save() {
                        eprintln!("glove-nearby: {e}");
                        s.store.saved.locked = !value;
                    }
                }
                self.tell();
            }
        }
    }

    fn set_all(&self, set: impl FnOnce(&mut store::Saved)) {
        {
            let mut s = self.lock();
            let old = s.store.saved.clone();
            set(&mut s.store.saved);
            if let Err(e) = s.store.save() {
                eprintln!("glove-nearby: {e}");
                s.store.saved = old;
            }
        }
        self.tell();
    }

    fn set_peer(&self, id: &str, set: impl FnOnce(&mut Peer)) {
        {
            let mut s = self.lock();
            let Some(p) = s.store.saved.paired.iter_mut().find(|p| p.id == id) else { return };
            let old = p.clone();
            set(p);
            if let Err(e) = s.store.save() {
                eprintln!("glove-nearby: {e}");
                if let Some(p) = s.store.saved.paired.iter_mut().find(|p| p.id == id) {
                    *p = old;
                }
            }
        }
        self.tell();
    }

    async fn client(self: Arc<Self>, c: UnixStream) {
        self.lock().clients += 1;
        let (r, mut w) = c.into_split();
        let mut lines = BufReader::new(r.take(1 << 20)).lines();
        let mut news = self.changed.subscribe();
        let mut screen = false;
        let mut sent = String::new();
        loop {
            news.borrow_and_update();
            let v = self.view();
            if v != sent {
                if w.write_all(v.as_bytes()).await.is_err() {
                    break;
                }
                sent = v;
            }
            tokio::select! {
                l = lines.next_line() => match l {
                    Ok(Some(l)) => match serde_json::from_str(&l) {
                        Ok(o) => self.order(o, &mut screen),
                        Err(e) => eprintln!("glove-nearby: a line not understood: {e}"),
                    },
                    _ => break,
                },
                _ = news.changed() => {}
            }
        }
        {
            let mut s = self.lock();
            s.clients -= 1;
            s.screens -= usize::from(screen);
        }
        self.tell();
    }

    /// The announcement follows the choice of the person, the open screen and the paired ones.
    async fn announcer(self: Arc<Self>, mdns: ServiceDaemon) {
        let mut news = self.changed.subscribe();
        let mut now: Option<(bool, Vec<Peer>)> = None;
        let mut full: Option<String> = None;
        loop {
            news.borrow_and_update();
            let (want, name, port) = {
                let s = self.lock();
                let paired = s.store.saved.paired.clone();
                let w = match s.store.saved.visibility {
                    Visibility::Nobody => None,
                    _ if s.everyone() => Some((true, Vec::new())),
                    _ if paired.is_empty() => None,
                    _ => Some((false, paired)),
                };
                (w, s.name.clone(), s.port)
            };
            if want != now {
                if let Some(f) = full.take()
                    && let Ok(r) = mdns.unregister(&f)
                {
                    let _ = tokio::time::timeout(Duration::from_secs(1), r.recv_async()).await;
                }
                if let Some((everyone, paired)) = &want {
                    // Another name each time: nobody follows it.
                    let label = hex(&random::<6>());
                    let rec = announce::record(&self.key.print, &name, *everyone, paired);
                    match ServiceInfo::new(announce::SERVICE, &label, &format!("glove-{label}.local."), "", port, &rec[..]).map(ServiceInfo::enable_addr_auto) {
                        Ok(i) => {
                            let f = i.get_fullname().to_string();
                            match mdns.register(i) {
                                Ok(()) => full = Some(f),
                                Err(e) => eprintln!("glove-nearby: {e}"),
                            }
                        }
                        Err(e) => eprintln!("glove-nearby: {e}"),
                    }
                }
                now = want;
            }
            if news.changed().await.is_err() {
                return;
            }
        }
    }

    async fn browser(self: Arc<Self>, found: mdns_sd::Receiver<ServiceEvent>) {
        while let Ok(e) = found.recv_async().await {
            match e {
                ServiceEvent::ServiceResolved(i) => {
                    let addrs = i
                        .addresses
                        .iter()
                        .map(|a| a.to_ip_addr())
                        // A link-local one needs the interface too; there is always another.
                        .filter(|a| !matches!(a, std::net::IpAddr::V6(v) if v.is_unicast_link_local()))
                        .take(8)
                        .map(|a| SocketAddr::new(a, i.port))
                        .collect();
                    let s = Seen { record: i.txt_properties.into_property_map_str(), addrs };
                    let mut st = self.lock();
                    // A network that floods does not fill the memory.
                    if st.seen.len() < 256 || st.seen.contains_key(&i.fullname) {
                        st.seen.insert(i.fullname, s);
                    }
                }
                ServiceEvent::ServiceRemoved(_, f) => {
                    self.lock().seen.remove(&f);
                }
                _ => continue,
            }
            self.tell();
        }
    }
}

/// Somebody asks to pair and no screen is open: it opens, with the code.
fn open_window() {
    let cmd = std::env::var("GLOVE_NEARBY_WINDOW").unwrap_or_else(|_| "glove-prefs".into());
    open(&format!("{cmd} --nearby-pair"));
}

pub fn open(cmd: &str) {
    match std::process::Command::new("/bin/sh").args(["-c", &format!("exec {cmd}")]).stdin(std::process::Stdio::null()).spawn() {
        Ok(mut c) => drop(std::thread::spawn(move || c.wait())),
        Err(e) => eprintln!("glove-nearby: {e}"),
    }
}

/// One service per person: the lock lives as long as the file is open.
fn only_one(dir: &std::path::Path) -> io::Result<Option<std::fs::File>> {
    use std::os::fd::AsRawFd;
    let f = std::fs::OpenOptions::new().create(true).truncate(false).write(true).open(dir.join("glove-nearby.lock"))?;
    // SAFETY: a file that is open.
    let r = unsafe { libc::flock(f.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) };
    Ok((r == 0).then_some(f))
}

pub fn run(session: bool) -> io::Result<()> {
    let dir = runtime()?;
    let Some(_lock) = only_one(&dir)? else { return Ok(()) };
    let store = Store::open(store::dir())?;
    let key = Key::load(&store.dir)?;
    let rt = tokio::runtime::Builder::new_current_thread().enable_all().build()?;
    let r = rt.block_on(serve(session, dir.join("glove-nearby.sock"), store, key));
    rt.shutdown_timeout(Duration::from_millis(200));
    r
}

async fn serve(session: bool, sock: PathBuf, store: Store, key: Key) -> io::Result<()> {
    let endpoint = net::endpoint(net::PORT)?;
    let gate = Arc::new(RwLock::new(Gate::default()));
    let server = net::server_config(&key, gate.clone())?;
    let port = endpoint.local_addr()?.port();
    let state = State { store, input: Input::default(), files: Files::default(), name: host_name(), port, screens: 0, clients: 0, seen: BTreeMap::new(), pairing: None, turn: 0, last: None, declined: HashMap::new(), asked: VecDeque::new() };
    if session && !state.needed() {
        return Ok(());
    }
    files::clean();
    let _ = std::fs::remove_file(&sock);
    let door = UnixListener::bind(&sock)?;
    std::fs::set_permissions(&sock, std::os::unix::fs::PermissionsExt::from_mode(0o600))?;
    let svc = Arc::new(Service { key, state: Mutex::new(state), changed: watch::channel(0).0, gate, endpoint, server });
    svc.tell();
    let mdns = ServiceDaemon::new().map_err(io::Error::other)?;
    tokio::spawn(svc.clone().browser(mdns.browse(announce::SERVICE).map_err(io::Error::other)?));
    tokio::spawn(svc.clone().announcer(mdns.clone()));
    tokio::spawn(svc.clone().linker());
    tokio::spawn(svc.clone().desk());
    let s = svc.clone();
    tokio::spawn(async move {
        while let Some(i) = s.endpoint.accept().await {
            let s = s.clone();
            tokio::spawn(async move {
                if let Ok(Ok(c)) = tokio::time::timeout(Duration::from_secs(8), async { i.await }).await {
                    s.incoming(c).await;
                }
            });
        }
    });
    let mut term = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())?;
    let mut news = svc.changed.subscribe();
    loop {
        news.borrow_and_update();
        let idle = {
            let s = svc.lock();
            s.clients == 0 && s.pairing.is_none() && !s.needed()
        };
        tokio::select! {
            c = door.accept() => if let Ok((c, _)) = c { tokio::spawn(svc.clone().client(c)); },
            _ = news.changed() => {}
            _ = term.recv() => break,
            _ = tokio::signal::ctrl_c() => break,
            // Nothing to do here: it comes back when the screen opens.
            _ = tokio::time::sleep(Duration::from_secs(10)), if idle => break,
        }
    }
    let _ = std::fs::remove_file(&sock);
    // Says goodbye, so that the others take it off their lists now.
    if let Ok(r) = mdns.shutdown() {
        let _ = tokio::time::timeout(Duration::from_secs(1), r.recv_async()).await;
    }
    svc.endpoint.close(0u8.into(), b"");
    Ok(())
}
