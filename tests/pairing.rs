//! The connection with false computers: who is not known, who breaks the rules and who stays in
//! the middle.

use glove_nearby::key::Key;
use glove_nearby::net::{self, End, Gate, Msg, Paired, Shown, Want};
use glove_nearby::{pair, random};
use quinn::{Connection, Endpoint};
use std::net::SocketAddr;
use std::sync::{Arc, Mutex, RwLock};
use tokio::sync::mpsc;

struct Pc {
    key: Arc<Key>,
    end: Endpoint,
    gate: Arc<RwLock<Gate>>,
    at: SocketAddr,
}

fn pc(open: bool) -> Pc {
    let key = Arc::new(Key::new().unwrap());
    let gate = Arc::new(RwLock::new(Gate { open, known: vec![] }));
    let end = net::endpoint(0).unwrap();
    end.set_server_config(Some(net::server_config(&key, gate.clone()).unwrap()));
    let at = SocketAddr::from(([127, 0, 0, 1], end.local_addr().unwrap().port()));
    Pc { key, end, gate, at }
}

impl Pc {
    async fn call(&self, to: &Pc, want: Want) -> std::io::Result<Connection> {
        let c = net::connect(&self.end, &self.key, want, &[to.at]).await?;
        // With TLS 1.3 the refusal of the key of who calls comes just after.
        tokio::time::sleep(std::time::Duration::from_millis(80)).await;
        c.close_reason().map_or(Ok(c.clone()), |e| Err(std::io::Error::other(e)))
    }
    fn is(&self) -> Want {
        Want::Is(self.key.print)
    }
}

type Told = Arc<Mutex<(Option<String>, Option<Paired>)>>;

/// One side of a pairing, whose person always answers `yes`.
macro_rules! side {
    ($yes:expr) => {{
        let told: Told = Default::default();
        let (tx, rx) = mpsc::channel(1);
        let (a, b) = (told.clone(), told.clone());
        let show = move |s: Shown| {
            a.lock().unwrap().0 = Some(s.code);
            tx.try_send($yes).unwrap();
            // The screen stays open.
            std::mem::forget(tx);
        };
        let keep = move |p: Paired| {
            b.lock().unwrap().1 = Some(p);
            Ok(())
        };
        (told, show, rx, keep)
    }};
}

async fn answer(b: &Pc, yes: bool) -> (Told, Result<(), End>) {
    let c = b.end.accept().await.unwrap().await.unwrap();
    let (tx, mut rx) = c.accept_bi().await.unwrap();
    let Msg::Pair { name, commit } = net::read(&mut rx).await.unwrap() else { panic!() };
    let (told, show, ans, keep) = side!(yes);
    let r = net::asked(&c, (tx, rx), &b.key.print, "B", name, commit, show, ans, keep).await;
    (told, r)
}

async fn ask(a: &Pc, b: &Pc, yes: bool) -> (Told, Result<(), End>) {
    let (told, show, ans, keep) = side!(yes);
    let c = a.call(b, b.is()).await.unwrap();
    (told.clone(), net::ask(&c, &a.key.print, "A", show, ans, keep).await)
}

#[tokio::test]
async fn two_that_agree() {
    let (a, b) = (pc(true), pc(true));
    let ((ta, ra), (tb, rb)) = tokio::join!(ask(&a, &b, true), answer(&b, true));
    assert_eq!((ra, rb), (Ok(()), Ok(())));
    let (ta, tb) = (ta.lock().unwrap(), tb.lock().unwrap());
    assert_eq!(ta.0, tb.0);
    let (pa, pb) = (ta.1.as_ref().unwrap(), tb.1.as_ref().unwrap());
    assert_eq!(pa.secret, pb.secret);
    assert_eq!((pa.print, pb.print), (b.key.print, a.key.print));
    assert_eq!((pa.name.as_str(), pb.name.as_str()), ("B", "A"));
}

#[tokio::test]
async fn one_no_and_nothing_is_kept() {
    for (ya, yb) in [(true, false), (false, true)] {
        let (a, b) = (pc(true), pc(true));
        let ((ta, ra), (tb, rb)) = tokio::join!(ask(&a, &b, ya), answer(&b, yb));
        assert_eq!(ra, Err(if ya { End::Refused } else { End::Declined }));
        assert_eq!(rb, Err(if yb { End::Refused } else { End::Declined }));
        assert!(ta.lock().unwrap().1.is_none() && tb.lock().unwrap().1.is_none());
    }
}

#[tokio::test]
async fn only_known_keys_come_in() {
    let (a, b, c) = (pc(false), pc(false), pc(false));
    let e = b.end.clone();
    tokio::spawn(async move {
        while let Some(i) = e.accept().await {
            tokio::spawn(async move { if let Ok(c) = i.await { c.closed().await; } });
        }
    });
    assert!(a.call(&b, b.is()).await.is_err());
    b.gate.write().unwrap().known.push(a.key.print);
    assert!(a.call(&b, b.is()).await.is_ok());
    // Another one with a key of its own, and one that is not who was looked for.
    assert!(c.call(&b, b.is()).await.is_err());
    assert!(a.call(&b, Want::Is(c.key.print)).await.is_err());
    assert!(a.call(&b, Want::Starts(c.key.print[..8].try_into().unwrap())).await.is_err());
    // Forgotten: it does not come back, not even with what it had from before.
    b.gate.write().unwrap().known.clear();
    assert!(a.call(&b, b.is()).await.is_err());
}

/// The certificate of another without its private key.
#[tokio::test]
async fn a_copied_certificate_does_not_serve() {
    let (a, b) = (pc(false), pc(false));
    b.gate.write().unwrap().known.push(a.key.print);
    let own = Key::new().unwrap();
    let thief = Key { cert: a.key.cert.clone(), key: own.key, print: a.key.print };
    let e = b.end.clone();
    let got = tokio::spawn(async move { e.accept().await.unwrap().await.is_ok() });
    let r = net::connect(&a.end, &thief, b.is(), &[b.at]).await;
    if r.is_ok() {
        assert!(!got.await.unwrap());
    }
}

/// Tells another number than the one of the commitment, as who looked for matching digits would.
#[tokio::test]
async fn another_number_than_promised() {
    let (a, b) = (pc(true), pc(true));
    let bad = async {
        let c = a.call(&b, b.is()).await.unwrap();
        let (mut tx, mut rx) = c.open_bi().await.unwrap();
        let k = pair::Keys { starter: a.key.print, other: b.key.print };
        net::send(&mut tx, &Msg::Pair { name: "A".into(), commit: pair::commitment(&k, &random()) }).await.unwrap();
        assert!(matches!(net::read(&mut rx).await, Ok(Msg::Number { .. })));
        net::send(&mut tx, &Msg::Reveal { n: random() }).await.unwrap();
        c.closed().await;
    };
    let (_, (told, r)) = tokio::join!(tokio::time::timeout(std::time::Duration::from_secs(2), bad), answer(&b, true));
    assert_eq!(r, Err(End::Broken));
    assert!(told.lock().unwrap().0.is_none());
}

/// Somebody in the middle pairs with each one in the name of the other: the screens differ.
#[tokio::test]
async fn in_the_middle() {
    let (a, b, m) = (pc(true), pc(true), pc(true));
    let ((ta, _), _, _, (tb, _)) = tokio::join!(ask(&a, &m, false), answer(&m, true), ask(&m, &b, true), answer(&b, false));
    let (ca, cb) = (ta.lock().unwrap().0.clone().unwrap(), tb.lock().unwrap().0.clone().unwrap());
    assert_ne!(ca, cb);
}
