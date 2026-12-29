//! The key of this computer: an Ed25519 pair and a certificate signed with it, made the first
//! time. The others know the computer by the SHA-256 of the certificate.

use crate::store;
use std::io;
use std::path::Path;

pub type Print = [u8; 32];

pub struct Key {
    pub cert: Vec<u8>,
    pub key: Vec<u8>,
    pub print: Print,
}

pub fn print_of(cert: &[u8]) -> Print {
    let mut p = [0; 32];
    p.copy_from_slice(ring::digest::digest(&ring::digest::SHA256, cert).as_ref());
    p
}

impl Key {
    pub fn new() -> io::Result<Self> {
        let e = |e: rcgen::Error| io::Error::other(e.to_string());
        let pair = rcgen::KeyPair::generate_for(&rcgen::PKCS_ED25519).map_err(e)?;
        let mut p = rcgen::CertificateParams::new(vec!["glove-nearby".into()]).map_err(e)?;
        // Nothing of the person or the computer in it.
        p.distinguished_name = rcgen::DistinguishedName::new();
        let cert = p.self_signed(&pair).map_err(e)?.der().to_vec();
        Ok(Self { print: print_of(&cert), cert, key: pair.serialize_der() })
    }

    /// The one kept in `dir`, or a new one. A broken one is an error: a new key in silence would
    /// undo every pairing.
    pub fn load(dir: &Path) -> io::Result<Self> {
        let (kf, cf) = (dir.join("key.der"), dir.join("cert.der"));
        match (std::fs::read(&kf), std::fs::read(&cf)) {
            (Ok(key), Ok(cert)) if !key.is_empty() && !cert.is_empty() => Ok(Self { print: print_of(&cert), cert, key }),
            (Err(a), _) if a.kind() == io::ErrorKind::NotFound => {
                let k = Self::new()?;
                store::write(&cf, &k.cert)?;
                // The key last: while there is none, the next start makes both again.
                store::write(&kf, &k.key)?;
                Ok(k)
            }
            (Err(e), _) | (_, Err(e)) => Err(e),
            _ => Err(io::Error::new(io::ErrorKind::InvalidData, "empty key")),
        }
    }
}
