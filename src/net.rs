//! The connection: QUIC (always TLS 1.3), where each side shows its certificate and the other
//! decides by the key, never by the name or the address.

use crate::files::{Entry, Piece};
use crate::input::{Side, Walk};
use crate::key::{Key, Print, print_of};
use crate::pair::{self, Keys};
use crate::random;
use quinn::crypto::rustls::{QuicClientConfig, QuicServerConfig};
use quinn::{Connection, Endpoint, RecvStream, SendStream};
use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
use rustls::pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer, ServerName, UnixTime};
use rustls::server::danger::{ClientCertVerified, ClientCertVerifier};
use rustls::{CertificateError, DigitallySignedStruct, DistinguishedName, Error, SignatureScheme};
use serde::{Deserialize, Serialize};
use std::io;
use std::net::{IpAddr, Ipv6Addr, SocketAddr};
use std::sync::{Arc, RwLock};
use std::time::Duration;
use tokio::sync::mpsc;

const ALPN: &[u8] = b"glove-nearby/1";
/// The port to open in a firewall. Taken by another program: any other (the announcement says it).
pub const PORT: u16 = 53327;
/// The person has this long to compare the codes.
const PATIENCE: Duration = Duration::from_secs(90);
/// The other computer has this long for each step without a person.
const STEP: Duration = Duration::from_secs(8);

/// Who may come in.
#[derive(Default)]
pub struct Gate {
    /// Anybody, to pair.
    pub open: bool,
    pub known: Vec<Print>,
}

/// Which key the other side has to have.
#[derive(Clone, Copy, Debug)]
pub enum Want {
    /// The start of it, as announced (the person compares the rest, by the code).
    Starts([u8; 8]),
    Is(Print),
}

// Deprecated for having no post-quantum key exchange; the other provider needs a C compiler and
// CMake, and what goes here is worth little to who would keep it for decades.
#[allow(deprecated)]
fn provider() -> Arc<rustls::crypto::CryptoProvider> {
    Arc::new(rustls::crypto::ring::default_provider())
}

fn refused() -> Error {
    Error::InvalidCertificate(CertificateError::ApplicationVerificationFailure)
}

macro_rules! signatures {
    () => {
        fn verify_tls12_signature(&self, _: &[u8], _: &CertificateDer<'_>, _: &DigitallySignedStruct) -> Result<HandshakeSignatureValid, Error> {
            Err(refused())
        }
        /// That the other side has the private key of the certificate it shows.
        fn verify_tls13_signature(&self, m: &[u8], c: &CertificateDer<'_>, d: &DigitallySignedStruct) -> Result<HandshakeSignatureValid, Error> {
            rustls::crypto::verify_tls13_signature(m, c, d, &provider().signature_verification_algorithms)
        }
        fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
            vec![SignatureScheme::ED25519]
        }
    };
}

struct GateKeeper(Arc<RwLock<Gate>>);

impl std::fmt::Debug for GateKeeper {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("GateKeeper")
    }
}

impl ClientCertVerifier for GateKeeper {
    fn root_hint_subjects(&self) -> &[DistinguishedName] {
        &[]
    }
    fn verify_client_cert(&self, cert: &CertificateDer<'_>, _: &[CertificateDer<'_>], _: UnixTime) -> Result<ClientCertVerified, Error> {
        let g = self.0.read().unwrap_or_else(|e| e.into_inner());
        if g.open || g.known.contains(&print_of(cert)) { Ok(ClientCertVerified::assertion()) } else { Err(refused()) }
    }
    signatures!();
}

#[derive(Debug)]
struct Wanted(Want);

impl ServerCertVerifier for Wanted {
    fn verify_server_cert(&self, cert: &CertificateDer<'_>, _: &[CertificateDer<'_>], _: &ServerName<'_>, _: &[u8], _: UnixTime) -> Result<ServerCertVerified, Error> {
        let p = print_of(cert);
        let ok = match self.0 {
            Want::Starts(s) => p[..8] == s,
            Want::Is(w) => p == w,
        };
        if ok { Ok(ServerCertVerified::assertion()) } else { Err(refused()) }
    }
    signatures!();
}

fn chain(k: &Key) -> (Vec<CertificateDer<'static>>, PrivateKeyDer<'static>) {
    (vec![CertificateDer::from(k.cert.clone())], PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(k.key.clone())))
}

fn transport() -> Arc<quinn::TransportConfig> {
    let mut t = quinn::TransportConfig::default();
    t.max_concurrent_bidi_streams(16u8.into()).max_concurrent_uni_streams(0u8.into());
    t.max_idle_timeout(Some(quinn::VarInt::from_u32(10_000).into())).keep_alive_interval(Some(Duration::from_secs(3)));
    Arc::new(t)
}

pub fn server_config(k: &Key, gate: Arc<RwLock<Gate>>) -> io::Result<quinn::ServerConfig> {
    let (c, p) = chain(k);
    let mut t = rustls::ServerConfig::builder_with_provider(provider())
        .with_protocol_versions(&[&rustls::version::TLS13])
        .map_err(io::Error::other)?
        .with_client_cert_verifier(Arc::new(GateKeeper(gate)))
        .with_single_cert(c, p)
        .map_err(io::Error::other)?;
    t.alpn_protocols = vec![ALPN.to_vec()];
    // Every connection shows its key again: one that was forgotten does not come back.
    t.session_storage = Arc::new(rustls::server::NoServerSessionStorage {});
    t.send_tls13_tickets = 0;
    let mut s = quinn::ServerConfig::with_crypto(Arc::new(QuicServerConfig::try_from(t).map_err(io::Error::other)?));
    s.transport_config(transport()).max_incoming(16);
    Ok(s)
}

fn client_config(k: &Key, want: Want) -> io::Result<quinn::ClientConfig> {
    let (c, p) = chain(k);
    let mut t = rustls::ClientConfig::builder_with_provider(provider())
        .with_protocol_versions(&[&rustls::version::TLS13])
        .map_err(io::Error::other)?
        .dangerous()
        .with_custom_certificate_verifier(Arc::new(Wanted(want)))
        .with_client_auth_cert(c, p)
        .map_err(io::Error::other)?;
    t.alpn_protocols = vec![ALPN.to_vec()];
    t.resumption = rustls::client::Resumption::disabled();
    let mut c = quinn::ClientConfig::new(Arc::new(QuicClientConfig::try_from(t).map_err(io::Error::other)?));
    c.transport_config(transport());
    Ok(c)
}

/// IPv6 and IPv4 in one door; only IPv4 where there is no IPv6.
pub fn endpoint(port: u16) -> io::Result<Endpoint> {
    use socket2::{Domain, Protocol, Socket, Type};
    let bind = |d: Domain, ip: IpAddr, port: u16| -> io::Result<std::net::UdpSocket> {
        let s = Socket::new(d, Type::DGRAM, Some(Protocol::UDP))?;
        if d == Domain::IPV6 {
            s.set_only_v6(false)?;
        }
        s.bind(&SocketAddr::new(ip, port).into())?;
        Ok(s.into())
    };
    let any = |port| bind(Domain::IPV6, Ipv6Addr::UNSPECIFIED.into(), port).or_else(|_| bind(Domain::IPV4, IpAddr::from([0, 0, 0, 0]), port));
    let s = any(port).or_else(|_| any(0))?;
    Endpoint::new(quinn::EndpointConfig::default(), None, s, Arc::new(quinn::TokioRuntime))
}

pub fn print(c: &Connection) -> Option<Print> {
    let id = c.peer_identity()?.downcast::<Vec<CertificateDer<'static>>>().ok()?;
    Some(print_of(id.first()?))
}

/// The first of the addresses that answers with the key that is wanted.
pub async fn connect(e: &Endpoint, k: &Key, want: Want, to: &[SocketAddr]) -> io::Result<Connection> {
    let cfg = client_config(k, want)?;
    let six = e.local_addr()?.is_ipv6();
    let mut last = io::Error::from(io::ErrorKind::NotFound);
    for a in to {
        let a = match a.ip() {
            IpAddr::V4(v) if six => SocketAddr::new(v.to_ipv6_mapped().into(), a.port()),
            IpAddr::V6(_) if !six => continue,
            _ => *a,
        };
        let c = match e.connect_with(cfg.clone(), a, "glove-nearby") {
            Ok(c) => c,
            Err(e) => {
                last = io::Error::other(e);
                continue;
            }
        };
        match tokio::time::timeout(Duration::from_secs(4), c).await {
            Ok(Ok(c)) => return Ok(c),
            Ok(Err(e)) => last = io::Error::other(e),
            Err(_) => last = io::ErrorKind::TimedOut.into(),
        }
    }
    Err(last)
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(tag = "do", rename_all = "lowercase")]
pub enum Msg {
    /// Starts to pair, with the hash of its number.
    Pair { name: String, commit: [u8; 32] },
    Number { name: String, n: [u8; 32] },
    Reveal { n: [u8; 32] },
    /// What the person said of the code.
    Answer { yes: bool },
    /// Kept on this side: the connection may end.
    Kept,
    /// Pairing with another, or refused a moment ago.
    Busy,
    /// The person forgot this pairing.
    Forget,
    /// The first of a link that stays (input.rs): where the other is beside who says it, and which
    /// change of that this is.
    Link { side: Option<Side>, stamp: u64 },
    Place { side: Option<Side>, stamp: u64 },
    /// The arrow crosses, at this part of the edge. `turn`: the number of the crossing.
    Enter { turn: u32, at: f64 },
    /// A key, a button or the wheel, as the compositor says it.
    Act { turn: u32, walk: Walk, what: serde_json::Value },
    /// Who crossed took the arrow back.
    Leave { turn: u32 },
    /// The arrow goes back to who it belongs to.
    Home { turn: u32, at: Option<f64>, why: Option<String> },
    Beat { turn: u32, walk: Option<Walk> },
    /// What was copied there (files.rs): the bytes come after it, or `files` can be fetched.
    Clip { id: u64, data: Vec<Piece>, files: u64, names: Vec<String> },
    /// The person there wants to send files.
    Offer { id: u64, files: u64, bytes: u64, names: Vec<String> },
    /// The answer is no, or who sends gave up.
    Refused { id: u64 },
    Fetch { id: u64 },
    Total { files: u64, bytes: u64 },
    /// Asks for the desk of the other side, for a monitor like this one, while the arrow of
    /// `turn` is there (screen.rs). `Refused`: the person there does not allow it.
    /// `arrow`: who asks draws the arrow by itself, and takes `Arrow`.
    Screen {
        turn: u32,
        w: u32,
        h: u32,
        scale: f64,
        #[serde(default)]
        arrow: bool,
    },
    /// It comes after this.
    Shown,
    /// How and where the arrow of `turn` is, as the compositor there says it. Only to who asked.
    Arrow { turn: u32, what: serde_json::Value },
    /// Its bytes come after it.
    Entry(Entry),
    Done,
}

pub const MSG_MAX: usize = 16 * 1024;

pub async fn send(s: &mut SendStream, m: &Msg) -> io::Result<()> {
    let b = serde_json::to_vec(m)?;
    let mut out = (b.len() as u32).to_be_bytes().to_vec();
    out.extend(b);
    s.write_all(&out).await.map_err(io::Error::other)
}

pub async fn read(r: &mut RecvStream) -> io::Result<Msg> {
    let mut n = [0; 4];
    r.read_exact(&mut n).await.map_err(io::Error::other)?;
    let n = u32::from_be_bytes(n) as usize;
    if n > MSG_MAX {
        return Err(io::ErrorKind::InvalidData.into());
    }
    let mut b = vec![0; n];
    r.read_exact(&mut b).await.map_err(io::Error::other)?;
    Ok(serde_json::from_slice(&b)?)
}

pub async fn read_soon(r: &mut RecvStream) -> io::Result<Msg> {
    tokio::time::timeout(STEP, read(r)).await.map_err(|_| io::Error::from(io::ErrorKind::TimedOut))?
}

/// How a pairing ended without a pair.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum End {
    /// Not there, or the connection fell.
    Unreachable,
    Busy,
    /// The person here said no.
    Declined,
    /// The other side said no.
    Refused,
    Timeout,
    /// It did not follow the rules: somebody in the middle, or another version.
    Broken,
}

impl From<io::Error> for End {
    fn from(e: io::Error) -> Self {
        match e.kind() {
            io::ErrorKind::TimedOut => Self::Timeout,
            io::ErrorKind::InvalidData => Self::Broken,
            _ => Self::Unreachable,
        }
    }
}

/// What the pairing tells the screen: the name of the other and the code.
pub struct Shown {
    pub name: String,
    pub code: String,
}

pub struct Paired {
    pub print: Print,
    pub name: String,
    pub secret: [u8; 32],
}

/// The side of who asked. `show` puts the code on the screen, `answer` brings what the person said
/// and `keep` keeps the pair.
pub async fn ask(c: &Connection, me: &Print, name: &str, show: impl FnOnce(Shown), answer: mpsc::Receiver<bool>, keep: impl FnOnce(Paired) -> io::Result<()>) -> Result<(), End> {
    let other = print(c).ok_or(End::Broken)?;
    let k = Keys { starter: *me, other };
    let (mut tx, mut rx) = c.open_bi().await.map_err(|_| End::Unreachable)?;
    let na = random();
    send(&mut tx, &Msg::Pair { name: name.into(), commit: pair::commitment(&k, &na) }).await?;
    let (their, nb) = match read_soon(&mut rx).await? {
        Msg::Number { name, n } => (name, n),
        Msg::Busy => return Err(End::Busy),
        _ => return Err(End::Broken),
    };
    send(&mut tx, &Msg::Reveal { n: na }).await?;
    finish(tx, rx, &k, other, their, &na, &nb, show, answer, keep).await
}

/// The side of who was asked, after its `Pair`.
#[allow(clippy::too_many_arguments)]
pub async fn asked(c: &Connection, (mut tx, mut rx): (SendStream, RecvStream), me: &Print, name: &str, their: String, commit: [u8; 32], show: impl FnOnce(Shown), answer: mpsc::Receiver<bool>, keep: impl FnOnce(Paired) -> io::Result<()>) -> Result<(), End> {
    let other = print(c).ok_or(End::Broken)?;
    let k = Keys { starter: other, other: *me };
    let nb = random();
    send(&mut tx, &Msg::Number { name: name.into(), n: nb }).await?;
    let Msg::Reveal { n: na } = read_soon(&mut rx).await? else { return Err(End::Broken) };
    if pair::commitment(&k, &na) != commit {
        return Err(End::Broken);
    }
    finish(tx, rx, &k, other, their, &na, &nb, show, answer, keep).await
}

#[allow(clippy::too_many_arguments)]
async fn finish(mut tx: SendStream, mut rx: RecvStream, k: &Keys, other: Print, name: String, na: &[u8; 32], nb: &[u8; 32], show: impl FnOnce(Shown), mut answer: mpsc::Receiver<bool>, keep: impl FnOnce(Paired) -> io::Result<()>) -> Result<(), End> {
    let name = crate::clean_name(&name);
    if name.is_empty() {
        return Err(End::Broken);
    }
    show(Shown { name: name.clone(), code: pair::code(k, na, nb) });
    // Read apart: half a message is not lost when the person answers in the middle of it.
    let (said, mut hear) = mpsc::channel(4);
    let reader = tokio::spawn(async move {
        loop {
            let m = read(&mut rx).await;
            let end = m.is_err();
            if said.send(m).await.is_err() || end {
                return;
            }
        }
    });
    let r = async {
        let (mut mine, mut theirs) = (false, false);
        while !(mine && theirs) {
            tokio::select! {
                // None: given up on the screen, also after a yes.
                a = answer.recv() => {
                    let yes = a.unwrap_or(false);
                    send(&mut tx, &Msg::Answer { yes }).await?;
                    if !yes {
                        let _ = tx.finish();
                        let _ = tokio::time::timeout(Duration::from_secs(1), tx.stopped()).await;
                        return Err(End::Declined);
                    }
                    mine = true;
                }
                m = hear.recv() => match m {
                    Some(Ok(Msg::Answer { yes: true })) => theirs = true,
                    Some(Ok(Msg::Answer { yes: false })) => return Err(End::Refused),
                    Some(Ok(_)) => return Err(End::Broken),
                    Some(Err(_)) | None => return Err(End::Unreachable),
                }
            }
        }
        Ok(())
    };
    let r = tokio::time::timeout(PATIENCE, r).await.unwrap_or(Err(End::Timeout));
    if r.is_ok() {
        keep(Paired { print: other, name, secret: pair::secret(k, na, nb) })?;
        let _ = send(&mut tx, &Msg::Kept).await;
        // Until the other side has it too, so that closing does not cut its last message.
        let _ = tokio::time::timeout(Duration::from_secs(3), hear.recv()).await;
    }
    reader.abort();
    r
}
