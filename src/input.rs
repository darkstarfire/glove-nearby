//! One keyboard and one mouse for the computers around: the link that stays between two paired
//! computers that have a place beside each other, and the input that goes through it.
//!
//! The compositor has a socket (`$XDG_RUNTIME_DIR/glove-input-$WAYLAND_DISPLAY`) where it tells
//! what the person does while the arrow is away, and takes what comes from another computer. It
//! speaks lines of JSON (crates/compositor/src/nearby.rs of Glove).
//!
//! The motion goes in datagrams, each with all that the mouse walked since it crossed, so that a
//! lost one is covered by the next. The keys, the buttons and the wheel go in the stream, with the
//! place of the arrow at that moment; and a datagram says how many of those came before it, so
//! that a click never lands where the mouse went later.

use crate::key::Print;
use crate::net::{self, Msg, Want};
use crate::service::Service;
use crate::store::Visibility;
use crate::{hex, random};
use quinn::{Connection, RecvStream, SendStream};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::{HashMap, HashSet};
use std::io;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::UnixStream;
use tokio::sync::mpsc;

const BEAT: Duration = Duration::from_millis(250);
/// Without a word from the other side for this long, each one takes its own input back.
const SILENCE: Duration = Duration::from_millis(900);

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Side {
    Left,
    Right,
    Top,
    Bottom,
}

impl Side {
    pub fn opposite(self) -> Self {
        match self {
            Self::Left => Self::Right,
            Self::Right => Self::Left,
            Self::Top => Self::Bottom,
            Self::Bottom => Self::Top,
        }
    }
}

/// All that the mouse walked since it crossed, and the number of that step.
#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Walk {
    pub n: u32,
    pub x: f64,
    pub y: f64,
}

impl Walk {
    fn add(&mut self, x: f64, y: f64) {
        self.n = self.n.wrapping_add(1);
        self.x += x;
        self.y += y;
    }

    /// Goes to `to`; how much that is. None: it is older than what came already.
    fn reach(&mut self, to: Walk) -> Option<(f64, f64)> {
        if to.n <= self.n || !(to.x.is_finite() && to.y.is_finite()) {
            return None;
        }
        let d = (to.x - self.x, to.y - self.y);
        *self = to;
        Some(d)
    }
}

/// A datagram: the crossing, how many keys, buttons and turns of the wheel were sent before it,
/// and the walk.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Step {
    turn: u32,
    after: u32,
    walk: Walk,
}

impl Step {
    fn bytes(self) -> Vec<u8> {
        let mut b = Vec::with_capacity(28);
        for v in [self.turn, self.after, self.walk.n] {
            b.extend(v.to_be_bytes());
        }
        b.extend(self.walk.x.to_be_bytes());
        b.extend(self.walk.y.to_be_bytes());
        b
    }

    fn read(b: &[u8]) -> Option<Self> {
        let b: &[u8; 28] = b.try_into().ok()?;
        let u = |i: usize| u32::from_be_bytes([b[i], b[i + 1], b[i + 2], b[i + 3]]);
        let f = |i: usize| f64::from_be_bytes(b[i..i + 8].try_into().unwrap_or_default());
        Some(Self { turn: u(0), after: u(4), walk: Walk { n: u(8), x: f(12), y: f(20) } })
    }
}

/// Where the input is now.
#[derive(Default)]
enum Control {
    #[default]
    Own,
    /// The arrow of this computer is on that one.
    Away { peer: String, turn: u32, walk: Walk, sent: u32, heard: Instant },
    /// The arrow of that one is here.
    Guest { peer: String, turn: u32, walk: Walk, got: u32, early: Option<Step>, heard: Instant },
}

pub struct Link {
    conn: Connection,
    out: mpsc::UnboundedSender<Msg>,
    /// This side called.
    mine: bool,
    serial: u64,
}

/// What of the input lives in the state of the service.
#[derive(Default)]
pub struct Input {
    pub links: HashMap<String, Link>,
    control: Control,
    desk: Option<mpsc::UnboundedSender<Value>>,
    /// The last place given from the other side, for a compositor that is not connected yet.
    news: Option<Value>,
    calling: HashSet<String>,
    serial: u64,
}

impl Input {
    pub fn has_desk(&self) -> bool {
        self.desk.is_some()
    }

    pub fn conn(&self, peer: &str) -> Option<Connection> {
        self.links.get(peer).map(|l| l.conn.clone())
    }

    /// The arrow of this computer is on `peer`, since the crossing `turn`.
    pub fn is_away(&self, who: &str, t: u32) -> bool {
        matches!(&self.control, Control::Away { peer, turn, .. } if peer == who && *turn == t)
    }

    /// The arrow of `peer` is here, since the crossing `turn`.
    pub fn is_guest(&self, who: &str, t: u32) -> bool {
        matches!(&self.control, Control::Guest { peer, turn, .. } if peer == who && *turn == t)
    }

    pub fn desk(&self, v: Value) {
        if let Some(d) = &self.desk {
            let _ = d.send(v);
        }
    }

    pub fn link(&self, peer: &str, m: Msg) {
        if let Some(l) = self.links.get(peer) {
            let _ = l.out.send(m);
        }
    }

    /// Everything goes back to its own computer. `why`: said to the person whose arrow comes back.
    fn stop(&mut self, why: &str) {
        if !matches!(self.control, Control::Own) {
            eprintln!("glove-nearby: the arrow went back by itself: {why}");
        }
        match std::mem::take(&mut self.control) {
            Control::Own => {}
            Control::Away { peer, turn, .. } => {
                self.link(&peer, Msg::Leave { turn });
                self.desk(json!({"do": "home", "why": why}));
            }
            Control::Guest { peer, turn, .. } => {
                self.link(&peer, Msg::Home { turn, at: None, why: Some(why.into()) });
                self.desk(json!({"do": "leave"}));
            }
        }
    }

    fn stop_with(&mut self, who: &str) {
        if matches!(&self.control, Control::Away { peer, .. } | Control::Guest { peer, .. } if peer == who) {
            self.stop("lost");
        }
    }

    /// Ends the link; what waits in it still goes.
    pub fn drop_link(&mut self, peer: &str) {
        self.stop_with(peer);
        self.links.remove(peer);
    }

    fn step(&mut self, s: Step) {
        let Control::Guest { turn, walk, got, early, heard, .. } = &mut self.control else { return };
        if s.turn != *turn {
            return;
        }
        *heard = Instant::now();
        if s.after > *got {
            // A key or a click that was before this is still on its way.
            if early.is_none_or(|e| e.walk.n < s.walk.n) {
                *early = Some(s);
            }
        } else if let Some((x, y)) = walk.reach(s.walk) {
            self.desk(json!({"do": "motion", "x": x, "y": y}));
        }
    }

    /// A key, a button or the wheel, with the arrow where it was then.
    fn act(&mut self, from: &str, t: u32, at: Walk, what: Value) {
        let Control::Guest { peer, turn, walk, got, early, heard } = &mut self.control else { return };
        if peer != from || t != *turn {
            return;
        }
        *heard = Instant::now();
        *got = got.wrapping_add(1);
        let (moved, next) = (walk.reach(at), early.take());
        if let Some((x, y)) = moved {
            self.desk(json!({"do": "motion", "x": x, "y": y}));
        }
        self.desk(what);
        if let Some(s) = next {
            self.step(s);
        }
    }
}

/// What the compositor knows of the computers around: who answers now (`linked`) and, of all that
/// have a place, by what edges the arrow does not pass and the shortcuts.
fn edges(saved: &crate::store::Saved, linked: impl Fn(&str) -> bool) -> Value {
    let mut v = json!({"do": "edges", "locked": saved.locked, "push": saved.push, "still": [], "keys": []});
    for p in &saved.paired {
        let Some(side) = p.side else { continue };
        let side = json!(side);
        if !p.edge {
            v["still"].as_array_mut().unwrap().push(side.clone());
        }
        if !p.keys.is_empty() {
            v["keys"].as_array_mut().unwrap().push(json!({"side": side, "keys": p.keys, "name": p.name}));
        }
        if linked(&p.id) {
            v[side.as_str().unwrap_or_default()] = json!(p.name);
        }
    }
    v
}

/// Only what is a key, a button or the wheel goes to the compositor.
fn action(v: &Value) -> bool {
    matches!(v["do"].as_str(), Some("key" | "button" | "scroll"))
}

impl Service {
    /// The place of a paired computer beside this one, chosen here. Who was there leaves it.
    pub fn place(&self, id: &str, side: Option<Side>) -> io::Result<()> {
        {
            let mut s = self.lock();
            let Some(p) = s.store.saved.paired.iter_mut().find(|p| p.id == id) else { return Ok(()) };
            if p.side == side {
                return Ok(());
            }
            (p.side, p.stamp) = (side, p.stamp.saturating_add(1));
            let mut changed = vec![id.to_string()];
            changed.extend(s.store.make_room(id));
            s.store.save()?;
            for c in &changed {
                s.input.stop_with(c);
                let m = s.store.place_of(c);
                s.input.link(c, m);
            }
        }
        self.tell();
        Ok(())
    }

    /// The other side says where this computer is beside it: the last choice is worth, whoever
    /// made it. Returns what to answer.
    fn placed(&self, who: &str, side: Option<Side>, stamp: u64) -> io::Result<Option<Msg>> {
        let mut s = self.lock();
        let me = hex(&self.key.print);
        let Some(p) = s.store.saved.paired.iter_mut().find(|p| p.id == who) else { return Ok(None) };
        let mine = side.map(Side::opposite);
        if (stamp, mine) == (p.stamp, p.side) {
            return Ok(None);
        }
        if (stamp, who) > (p.stamp, me.as_str()) {
            let name = p.name.clone();
            let new = p.side != mine;
            (p.side, p.stamp) = (mine, stamp);
            let moved = s.store.make_room(who);
            s.store.save()?;
            for c in &moved {
                s.input.stop_with(c);
                let m = s.store.place_of(c);
                s.input.link(c, m);
            }
            if new {
                s.input.stop_with(who);
                if let Some(side) = mine {
                    let v = json!({"do": "placed", "name": name, "side": side});
                    if s.input.desk.is_some() { s.input.desk(v) } else { s.input.news = Some(v) }
                }
            }
        }
        Ok(Some(s.store.place_of(who)))
    }

    /// Calls the paired computers that have a place beside this one, while they are near.
    pub async fn linker(self: Arc<Self>) {
        let mut news = self.changed.subscribe();
        // When to call each one, and how long to wait after that.
        let mut next: HashMap<String, (Instant, Duration)> = HashMap::new();
        loop {
            news.borrow_and_update();
            let now = Instant::now();
            let me = self.key.print;
            let mut calls = Vec::new();
            {
                let mut s = self.lock();
                let hidden = s.store.saved.visibility == Visibility::Nobody;
                if hidden {
                    for id in s.input.links.keys().cloned().collect::<Vec<_>>() {
                        s.input.drop_link(&id);
                    }
                }
                let todo: Vec<(String, Print)> = s.store.saved.paired.iter().filter(|p| !hidden && (p.side.is_some() || s.files.needs(&p.id)) && !s.input.links.contains_key(&p.id)).filter_map(|p| Some((p.id.clone(), p.print()?))).collect();
                let todo: Vec<_> = todo.into_iter().map(|(id, k)| (s.addrs(&me, &id), id, k)).filter(|t| !t.0.is_empty()).collect();
                next.retain(|id, _| todo.iter().any(|t| t.1 == *id));
                for (addrs, id, k) in todo {
                    // One of the two calls first; the other only if the first cannot (a firewall).
                    let wait = if me < k { Duration::ZERO } else { Duration::from_secs(2) };
                    let e = next.entry(id.clone()).or_insert((now + wait, Duration::from_secs(2)));
                    if e.0 <= now {
                        *e = (now + e.1, (e.1 * 2).min(Duration::from_secs(60)));
                        if s.input.calling.insert(id.clone()) {
                            calls.push((addrs, id, k));
                        }
                    }
                }
            }
            for (addrs, id, k) in calls {
                let svc = self.clone();
                tokio::spawn(async move {
                    if let Ok(c) = net::connect(&svc.endpoint, &svc.key, Want::Is(k), &addrs).await
                        && let Ok((tx, rx)) = c.open_bi().await
                    {
                        svc.lock().input.calling.remove(&id);
                        svc.link(c, tx, rx, id, true, None).await;
                    } else {
                        svc.lock().input.calling.remove(&id);
                    }
                });
            }
            let due = next.values().map(|e| e.0).min();
            tokio::select! {
                r = news.changed() => if r.is_err() { return },
                _ = tokio::time::sleep_until(due.unwrap_or(now).into()), if due.is_some() => {}
            }
        }
    }

    /// A link, from its first message to its end. `first`: what the caller said.
    pub async fn link(self: &Arc<Self>, c: Connection, mut tx: SendStream, mut rx: RecvStream, who: String, mine: bool, first: Option<(Option<Side>, u64)>) {
        let hello = {
            let s = self.lock();
            let Msg::Place { side, stamp } = s.store.place_of(&who) else { return };
            Msg::Link { side, stamp }
        };
        if net::send(&mut tx, &hello).await.is_err() {
            return;
        }
        let (mut theirs, stamp) = match first {
            Some(f) => f,
            None => match net::read_soon(&mut rx).await {
                Ok(Msg::Link { side, stamp }) => (side, stamp),
                _ => return,
            },
        };
        let (out, mut send) = mpsc::unbounded_channel();
        let serial = {
            let mut s = self.lock();
            let first_is_me = hex(&self.key.print) < who;
            // Both called at the same time: the call of the smaller key stays.
            if s.input.links.get(&who).is_some_and(|old| old.mine == first_is_me && mine != first_is_me) {
                c.close(0u8.into(), b"");
                return;
            }
            s.input.stop_with(&who);
            s.input.serial += 1;
            let serial = s.input.serial;
            if let Some(old) = s.input.links.insert(who.clone(), Link { conn: c.clone(), out: out.clone(), mine, serial }) {
                old.conn.close(0u8.into(), b"");
            }
            serial
        };
        if let Ok(Some(m)) = self.placed(&who, theirs, stamp) {
            let _ = out.send(m);
        }
        drop(out);
        self.tell();
        let (said, mut hear) = mpsc::channel(256);
        let reader = tokio::spawn(async move {
            while let Ok(m) = net::read(&mut rx).await {
                if said.send(m).await.is_err() {
                    return;
                }
            }
        });
        let streams = tokio::spawn(self.clone().streams(c.clone(), who.clone()));
        loop {
            // Neither has the other beside it any more: it is only for files.
            let loose = theirs.is_none() && matches!(self.lock().store.place_of(&who), Msg::Place { side: None, .. });
            tokio::select! {
                biased;
                m = send.recv() => match m {
                    Some(m) => if net::send(&mut tx, &m).await.is_err() { break },
                    None => break,
                },
                m = hear.recv() => match m {
                    Some(Msg::Place { side, stamp }) => {
                        theirs = side;
                        if let Ok(Some(m)) = self.placed(&who, side, stamp) && net::send(&mut tx, &m).await.is_err() {
                            break;
                        }
                        self.tell();
                    }
                    Some(m) => self.heard(&who, m),
                    None => break,
                },
                d = c.read_datagram() => match d {
                    Ok(d) => if let Some(s) = Step::read(&d) {
                        let mut st = self.lock();
                        if matches!(&st.input.control, Control::Guest { peer, .. } if *peer == who) {
                            st.input.step(s);
                        }
                    },
                    Err(_) => break,
                },
                _ = tokio::time::sleep(Duration::from_secs(1)), if loose => {
                    if !self.lock().files.needs(&who) && send.is_empty() {
                        break;
                    }
                }
            }
        }
        reader.abort();
        streams.abort();
        let _ = tx.finish();
        let _ = tokio::time::timeout(Duration::from_millis(500), tx.stopped()).await;
        c.close(0u8.into(), b"");
        {
            let mut s = self.lock();
            if s.input.links.get(&who).is_some_and(|l| l.serial == serial) {
                s.input.drop_link(&who);
                s.files.unlinked(&who);
            }
        }
        self.tell();
    }

    /// A message of the input from a linked computer.
    fn heard(self: &Arc<Self>, who: &str, m: Msg) {
        match m {
            Msg::Offer { id, files, bytes, names } => return self.offered(who, id, files, bytes, names),
            Msg::Refused { id } => return self.turned_down(who, id),
            _ => {}
        }
        let mut s = self.lock();
        match m {
            Msg::Enter { turn, at } => {
                let (side, show) = s.store.saved.paired.iter().find(|p| p.id == who).map_or((None, false), |p| (p.side, p.show));
                let busy = match &s.input.control {
                    Control::Own => false,
                    Control::Guest { peer, .. } => peer != who,
                    Control::Away { .. } => true,
                };
                let (Some(side), false, true) = (side, busy, s.input.desk.is_some()) else {
                    s.input.link(who, Msg::Home { turn, at: None, why: Some("busy".into()) });
                    return;
                };
                s.input.control = Control::Guest { peer: who.into(), turn, walk: Walk::default(), got: 0, early: None, heard: Instant::now() };
                s.input.desk(json!({"do": "enter", "side": side, "at": at, "show": show}));
                drop(s);
                self.pulse(turn);
            }
            Msg::Act { turn, walk, what } if action(&what) => s.input.act(who, turn, walk, what),
            Msg::Leave { turn } => {
                if matches!(&s.input.control, Control::Guest { peer, turn: t, .. } if peer == who && *t == turn) {
                    s.input.control = Control::Own;
                    s.input.desk(json!({"do": "leave"}));
                }
            }
            Msg::Home { turn, at, why } => {
                if matches!(&s.input.control, Control::Away { peer, turn: t, .. } if peer == who && *t == turn) {
                    s.input.control = Control::Own;
                    let why = why.filter(|w| ["lost", "locked", "busy"].contains(&w.as_str()));
                    s.input.desk(json!({"do": "home", "at": at, "why": why}));
                }
            }
            Msg::Arrow { turn, what } => {
                if what["do"] == "arrow" && s.input.is_away(who, turn) {
                    s.input.desk(what);
                }
            }
            Msg::Beat { turn, walk } => {
                match &mut s.input.control {
                    Control::Away { peer, turn: t, heard, .. } | Control::Guest { peer, turn: t, heard, .. } if peer == who && *t == turn => *heard = Instant::now(),
                    _ => return,
                }
                // It covers the last datagram, that no other comes after.
                if let (Some(walk), Control::Guest { got, .. }) = (walk, &s.input.control) {
                    let after = *got;
                    s.input.step(Step { turn, after, walk });
                }
            }
            _ => {}
        }
    }

    /// While the arrow is on the other side: says and sees, four times a second, that all is well.
    fn pulse(self: &Arc<Self>, turn: u32) {
        let svc = self.clone();
        tokio::spawn(async move {
            let mut t = tokio::time::interval(BEAT);
            t.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
            loop {
                t.tick().await;
                let mut s = svc.lock();
                let (peer, now, heard, walk) = match &s.input.control {
                    Control::Own => return,
                    Control::Away { peer, turn, heard, walk, .. } => (peer.clone(), *turn, *heard, Some(*walk)),
                    Control::Guest { peer, turn, heard, .. } => (peer.clone(), *turn, *heard, None),
                };
                if now != turn {
                    return;
                }
                if heard.elapsed() > SILENCE - BEAT / 2 {
                    s.input.stop("lost");
                    return;
                }
                s.input.link(&peer, Msg::Beat { turn, walk });
                s.input.desk(json!({"do": "beat"}));
            }
        });
    }

    /// What the compositor tells the person did. `more`: another line is already here.
    fn did(self: &Arc<Self>, v: Value, more: bool, unsent: &mut bool) {
        match v["do"].as_str() {
            Some("clip") => return self.copied(&v),
            Some("fetch") => return self.paste(&v),
            _ => {}
        }
        let mut s = self.lock();
        match v["do"].as_str().unwrap_or("") {
            "cross" => {
                let side: Option<Side> = serde_json::from_value(v["side"].clone()).ok();
                let peer = s.store.saved.paired.iter().find(|p| p.side == side && side.is_some()).map(|p| p.id.clone());
                let Some(peer) = peer.filter(|p| s.input.links.contains_key(p)) else {
                    s.input.desk(json!({"do": "home", "why": "lost"}));
                    return;
                };
                s.input.stop("busy");
                let turn = u32::from_be_bytes(random());
                s.input.control = Control::Away { peer: peer.clone(), turn, walk: Walk::default(), sent: 0, heard: Instant::now() };
                s.input.link(&peer, Msg::Enter { turn, at: v["at"].as_f64().unwrap_or(0.5) });
                *unsent = false;
                drop(s);
                self.pulse(turn);
                self.view_screen(peer, turn, &v);
                return;
            }
            "motion" => {
                if let Control::Away { walk, .. } = &mut s.input.control {
                    walk.add(v["x"].as_f64().unwrap_or(0.0), v["y"].as_f64().unwrap_or(0.0));
                    *unsent = true;
                }
            }
            "key" | "button" | "scroll" => {
                if let Control::Away { peer, turn, walk, sent, .. } = &mut s.input.control {
                    *sent = sent.wrapping_add(1);
                    let (peer, m) = (peer.clone(), Msg::Act { turn: *turn, walk: *walk, what: v });
                    s.input.link(&peer, m);
                    *unsent = false;
                }
            }
            "arrow" => {
                if let Control::Guest { peer, turn, .. } = &s.input.control {
                    let (peer, turn) = (peer.clone(), *turn);
                    s.input.link(&peer, Msg::Arrow { turn, what: v });
                }
            }
            // The compositor already has the arrow back.
            "home" => {
                if let Control::Away { peer, turn, .. } = &s.input.control {
                    let (peer, turn) = (peer.clone(), *turn);
                    s.input.link(&peer, Msg::Leave { turn });
                    s.input.control = Control::Own;
                }
            }
            k @ ("out" | "refuse") => {
                if let Control::Guest { peer, turn, .. } = &s.input.control {
                    let (peer, turn) = (peer.clone(), *turn);
                    let why = (k == "refuse").then(|| v["why"].as_str().unwrap_or("busy").to_string());
                    s.input.link(&peer, Msg::Home { turn, at: v["at"].as_f64(), why });
                    s.input.control = Control::Own;
                }
            }
            _ => {}
        }
        if more || !*unsent {
            return;
        }
        // Everything that the mouse walked in this batch, in one datagram.
        *unsent = false;
        if let Control::Away { peer, turn, walk, sent, .. } = &s.input.control
            && let Some(l) = s.input.links.get(peer)
        {
            let _ = l.conn.send_datagram(Step { turn: *turn, after: *sent, walk: *walk }.bytes().into());
        }
    }

    fn edges(&self) -> Value {
        let s = self.lock();
        edges(&s.store.saved, |id| s.input.links.contains_key(id))
    }

    /// The compositor of this session, while some computer has a place beside this one.
    pub async fn desk(self: Arc<Self>) {
        let (Some(dir), Some(name)) = (std::env::var_os("XDG_RUNTIME_DIR"), std::env::var("WAYLAND_DISPLAY").ok()) else { return };
        let path = PathBuf::from(dir).join(format!("glove-input-{name}"));
        let mut news = self.changed.subscribe();
        loop {
            news.borrow_and_update();
            let wanted = self.lock().store.saved.paired.iter().any(|p| p.side.is_some());
            if wanted && let Ok(c) = UnixStream::connect(&path).await {
                self.desk_talk(c).await;
                let mut s = self.lock();
                s.input.desk = None;
                s.input.stop("lost");
            }
            tokio::select! {
                r = news.changed() => if r.is_err() { return },
                _ = tokio::time::sleep(Duration::from_secs(5)), if wanted => {}
            }
        }
    }

    async fn desk_talk(self: &Arc<Self>, c: UnixStream) {
        let (r, mut w) = c.into_split();
        let (tx, mut out) = mpsc::unbounded_channel();
        {
            let mut s = self.lock();
            s.input.desk = Some(tx);
            if let Some(v) = s.input.news.take() {
                s.input.desk(v);
            }
        }
        let svc = self.clone();
        let reader = async move {
            let mut r = BufReader::new(r);
            let (mut line, mut unsent) = (Vec::new(), false);
            loop {
                line.clear();
                match r.read_until(b'\n', &mut line).await {
                    Ok(n) if n > 0 => {}
                    _ => return,
                }
                let more = r.buffer().contains(&b'\n');
                match serde_json::from_slice(&line) {
                    Ok(v) => svc.did(v, more, &mut unsent),
                    Err(e) => eprintln!("glove-nearby: a line of the compositor not understood: {e}"),
                }
            }
        };
        let writer = async {
            let mut news = self.changed.subscribe();
            let mut sent = Value::Null;
            loop {
                news.borrow_and_update();
                let e = self.edges();
                let mut text = String::new();
                if e != sent {
                    text = format!("{e}\n");
                    sent = e;
                }
                if !text.is_empty() && w.write_all(text.as_bytes()).await.is_err() {
                    return;
                }
                tokio::select! {
                    v = out.recv() => {
                        let Some(v) = v else { return };
                        let mut text = format!("{v}\n");
                        while let Ok(v) = out.try_recv() {
                            text += &format!("{v}\n");
                        }
                        if w.write_all(text.as_bytes()).await.is_err() {
                            return;
                        }
                    }
                    r = news.changed() => if r.is_err() { return },
                }
            }
        };
        tokio::select! { _ = reader => {}, _ = writer => {} }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn guest() -> (Input, mpsc::UnboundedReceiver<Value>) {
        let (tx, rx) = mpsc::unbounded_channel();
        let control = Control::Guest { peer: "a".into(), turn: 7, walk: Walk::default(), got: 0, early: None, heard: Instant::now() };
        (Input { desk: Some(tx), control, ..Input::default() }, rx)
    }

    fn all(rx: &mut mpsc::UnboundedReceiver<Value>) -> Vec<Value> {
        std::iter::from_fn(|| rx.try_recv().ok()).collect()
    }

    #[test]
    fn a_lost_or_late_step_leaves_the_arrow_in_the_right_place() {
        let (mut i, mut rx) = guest();
        let s = |n, x| Step { turn: 7, after: 0, walk: Walk { n, x, y: 1.0 } };
        i.step(s(1, 5.0));
        // 2 is lost, 3 comes, and then an old one.
        i.step(s(3, 20.0));
        i.step(s(1, 5.0));
        i.step(Step { turn: 6, ..s(9, 99.0) });
        i.step(s(10, f64::NAN));
        let x: f64 = all(&mut rx).iter().map(|v| v["x"].as_f64().unwrap()).sum();
        assert_eq!(x, 20.0);
    }

    #[test]
    fn a_click_lands_where_it_was_given() {
        let (mut i, mut rx) = guest();
        // The mouse went on after the click, and that arrived first.
        i.step(Step { turn: 7, after: 1, walk: Walk { n: 5, x: 50.0, y: 0.0 } });
        assert!(all(&mut rx).is_empty());
        i.act("other", 7, Walk::default(), json!({"do": "button"}));
        i.act("a", 6, Walk::default(), json!({"do": "button"}));
        assert!(all(&mut rx).is_empty());
        i.act("a", 7, Walk { n: 4, x: 30.0, y: 0.0 }, json!({"do": "button"}));
        let got: Vec<_> = all(&mut rx).iter().map(|v| (v["do"].as_str().unwrap().to_string(), v["x"].as_f64())).collect();
        assert_eq!(got, [("motion".into(), Some(30.0)), ("button".into(), None), ("motion".into(), Some(20.0))]);
    }

    #[test]
    fn the_compositor_knows_the_edges_and_the_shortcuts() {
        let p = |id: &str, side, edge, keys: &str| crate::store::Peer { id: id.into(), name: id.to_uppercase(), secret: String::new(), side, stamp: 0, show: false, view: true, lines: None, fluid: false, edge, keys: keys.into() };
        let saved = crate::store::Saved { paired: vec![p("a", Some(Side::Left), false, "Super+F1"), p("b", Some(Side::Right), true, ""), p("c", None, false, "Super+F2")], ..Default::default() };
        let v = edges(&saved, |id| id != "a");
        assert_eq!(v, json!({"do": "edges", "locked": false, "push": 60, "still": ["left"], "keys": [{"side": "left", "keys": "Super+F1", "name": "A"}], "right": "B"}));
    }

    #[test]
    fn the_datagram_comes_out_as_it_went_in() {
        let s = Step { turn: 1, after: 2, walk: Walk { n: 3, x: -4.25, y: 1e6 } };
        assert_eq!(Step::read(&s.bytes()), Some(s));
        assert_eq!(Step::read(&[0; 27]), None);
        assert!(action(&json!({"do": "key"})) && !action(&json!({"do": "edges"})) && !action(&json!([])));
    }
}
