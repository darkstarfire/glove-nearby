//! The computers with Glove near this one, on the local network: finding them, pairing with them
//! and (in the next versions) sharing the keyboard and the mouse, files and the clipboard.
//!
//! Only the engine, with no screen: the Preferences of Glove talk to it by a local socket
//! (`service`). One thread, asleep while nothing comes.

pub mod announce;
pub mod files;
pub mod input;
pub mod key;
pub mod net;
pub mod pair;
pub mod service;
pub mod screen;
pub mod store;
pub mod video;

pub fn hex(b: &[u8]) -> String {
    b.iter().map(|b| format!("{b:02x}")).collect()
}

pub fn unhex(s: &str) -> Option<Vec<u8>> {
    if !s.is_ascii() || s.len() % 2 != 0 {
        return None;
    }
    (0..s.len()).step_by(2).map(|i| u8::from_str_radix(&s[i..i + 2], 16).ok()).collect()
}

pub fn sha256(parts: &[&[u8]]) -> [u8; 32] {
    let mut c = ring::digest::Context::new(&ring::digest::SHA256);
    for p in parts {
        // The length first: no two lists of parts give the same bytes.
        c.update(&(p.len() as u64).to_be_bytes());
        c.update(p);
    }
    let mut out = [0; 32];
    out.copy_from_slice(c.finish().as_ref());
    out
}

pub fn random<const N: usize>() -> [u8; N] {
    use ring::rand::SecureRandom;
    let mut b = [0; N];
    // Without the random numbers of the system nothing here is safe.
    ring::rand::SystemRandom::new().fill(&mut b).expect("no random numbers from the system");
    b
}

/// A name that came from the network, to show on a screen: one short line.
pub fn clean_name(s: &str) -> String {
    let bad = |c: char| c.is_control() || matches!(c, '\u{200b}'..='\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2060}'..='\u{2069}' | '\u{feff}');
    let t: String = s.chars().filter(|c| !bad(*c)).take(40).collect();
    t.trim().to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hex_goes_and_comes_back() {
        assert_eq!(unhex(&hex(&[0, 255, 16])).unwrap(), [0, 255, 16]);
        assert!(unhex("abc").is_none() && unhex("zz").is_none() && unhex("éé").is_none());
    }

    #[test]
    fn a_name_is_one_clean_line() {
        assert_eq!(clean_name(" a\nb\u{202e}c "), "abc");
        assert_eq!(clean_name(&"x".repeat(99)).len(), 40);
    }

    #[test]
    fn the_parts_of_a_hash_do_not_mix() {
        assert_ne!(sha256(&[b"ab", b"c"]), sha256(&[b"a", b"bc"]));
    }
}
