//! What each computer tells the network (mDNS and DNS-SD, `_glove._udp`), and who is behind what
//! the others tell.
//!
//! For everyone: its name and the start of its key. Only for the paired ones: neither, so that
//! nobody follows the computer from network to network; a number drawn now and, for each paired
//! one, a mark that only it can check.

use crate::{clean_name, hex, key::Print, random, store::Peer, unhex};

pub const SERVICE: &str = "_glove._udp.local.";
pub const VERSION: &str = "1";
const MARK: usize = 6;

fn mark(secret: &[u8], salt: &[u8], who: &Print) -> [u8; MARK] {
    let k = ring::hmac::Key::new(ring::hmac::HMAC_SHA256, secret);
    let mut c = ring::hmac::Context::with_key(&k);
    c.update(b"glove-nearby mark 1");
    c.update(salt);
    c.update(who);
    let mut m = [0; MARK];
    m.copy_from_slice(&c.sign().as_ref()[..MARK]);
    m
}

/// The TXT record.
pub fn record(me: &Print, name: &str, everyone: bool, paired: &[Peer]) -> Vec<(String, String)> {
    let mut r = vec![("v".to_string(), VERSION.to_string())];
    if everyone {
        r.push(("n".into(), clean_name(name)));
        r.push(("k".into(), hex(&me[..8])));
        return r;
    }
    let salt: [u8; 8] = random();
    r.push(("s".into(), hex(&salt)));
    let marks: Vec<String> = paired.iter().map(|p| hex(&mark(&p.secret(), &salt, me))).collect();
    // A string of the record has at most 255 bytes.
    for (i, m) in marks.chunks(18).enumerate() {
        r.push((format!("m{i}"), m.concat()));
    }
    r
}

#[derive(Clone, Debug, PartialEq)]
pub enum Who {
    /// One of the paired (its id).
    Paired(String),
    /// Somebody else: the start of its key and its name.
    Other { key: [u8; 8], name: String },
}

/// Who announces it. `get` reads the TXT record. None: nobody that concerns this computer.
pub fn who<'a>(me: &Print, paired: &[Peer], get: impl Fn(&str) -> Option<&'a str>) -> Option<Who> {
    if get("v") != Some(VERSION) {
        return None;
    }
    if let Some(k) = get("k") {
        let key: [u8; 8] = unhex(k)?.try_into().ok()?;
        if key == me[..8] {
            return None;
        }
        if let Some(p) = paired.iter().find(|p| p.print().is_some_and(|f| f[..8] == key)) {
            return Some(Who::Paired(p.id.clone()));
        }
        let name = clean_name(get("n")?);
        return (!name.is_empty()).then_some(Who::Other { key, name });
    }
    let salt = unhex(get("s")?).filter(|s| s.len() == 8)?;
    let marks: Vec<Vec<u8>> = (0..32).map_while(|i| get(&format!("m{i}"))).filter_map(unhex).collect();
    paired
        .iter()
        .find(|p| p.print().is_some_and(|f| {
            let want = mark(&p.secret(), &salt, &f);
            marks.iter().any(|m| m.chunks(MARK).any(|c| c == want))
        }))
        .map(|p| Who::Paired(p.id.clone()))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn read<'a>(r: &'a [(String, String)]) -> impl Fn(&str) -> Option<&'a str> {
        move |k| r.iter().find(|x| x.0 == k).map(|x| x.1.as_str())
    }

    #[test]
    fn everyone_sees_the_name_and_only_the_paired_know_a_hidden_one() {
        let (a, b) = ([1u8; 32], [2u8; 32]);
        let secret = hex(&[5; 32]);
        let of = |p: &Print, n: &str| Peer { id: hex(p), name: n.into(), secret: secret.clone(), side: None, stamp: 0, show: false, view: true, lines: None, fluid: false, edge: true, keys: String::new() };
        let r = record(&a, "Sala", true, &[]);
        assert_eq!(who(&b, &[], read(&r)), Some(Who::Other { key: [1; 8], name: "Sala".into() }));
        assert_eq!(who(&a, &[], read(&r)), None);
        assert_eq!(who(&b, &[of(&a, "x")], read(&r)), Some(Who::Paired(hex(&a))));
        // Hidden, with 40 paired: the name and the key do not show, and each record is another.
        let mut many: Vec<Peer> = (10..49u8).map(|i| Peer { id: hex(&[i; 32]), name: String::new(), secret: hex(&[i; 32]), side: None, stamp: 0, show: false, view: true, lines: None, fluid: false, edge: true, keys: String::new() }).collect();
        many.push(of(&b, "y"));
        let r = record(&a, "Sala", false, &many);
        assert!(r.iter().all(|(k, v)| k.len() + v.len() < 255 && !v.contains("Sala") && !v.contains(&hex(&a[..8]))));
        assert_ne!(r, record(&a, "Sala", false, &many));
        assert_eq!(who(&b, &[of(&a, "x")], read(&r)), Some(Who::Paired(hex(&a))));
        assert_eq!(who(&b, &[], read(&r)), None);
        assert_eq!(who(&[3; 32], &[Peer { secret: hex(&[6; 32]), ..of(&a, "x") }], read(&r)), None);
    }
}
