//! Pairing: the two show the same 6 digits and the person says so on each.
//!
//! The digits come from the two keys and a number drawn by each side. The one who starts first
//! sends only the hash of its number (the commitment), and tells it after seeing the other's:
//! nobody, not even somebody in the middle with a key of their own for each side, can look for a
//! number that makes the digits match. (Digits taken from the keys alone could be forged in less
//! than a second: a million tries.) It is the numeric comparison of Bluetooth.

use crate::{key::Print, sha256};

pub type Nonce = [u8; 32];

/// The two keys, the one who started first.
#[derive(Clone, Copy, Debug)]
pub struct Keys {
    pub starter: Print,
    pub other: Print,
}

pub fn commitment(k: &Keys, na: &Nonce) -> [u8; 32] {
    sha256(&[b"glove-nearby commit 1", &k.starter, &k.other, na])
}

pub fn code(k: &Keys, na: &Nonce, nb: &Nonce) -> String {
    let h = sha256(&[b"glove-nearby code 1", &k.starter, &k.other, na, nb]);
    let n = u64::from_be_bytes([h[0], h[1], h[2], h[3], h[4], h[5], h[6], h[7]]);
    format!("{:06}", n % 1_000_000)
}

/// What only the two know, to find each other later. The numbers went only by the ciphered channel.
pub fn secret(k: &Keys, na: &Nonce, nb: &Nonce) -> [u8; 32] {
    sha256(&[b"glove-nearby secret 1", &k.starter, &k.other, na, nb])
}

#[cfg(test)]
mod tests {
    use super::*;

    const K: Keys = Keys { starter: [1; 32], other: [2; 32] };

    #[test]
    fn everything_changes_the_code() {
        let c = code(&K, &[3; 32], &[4; 32]);
        assert_eq!(c.len(), 6);
        assert_ne!(c, code(&K, &[4; 32], &[3; 32]));
        assert_ne!(c, code(&Keys { starter: [2; 32], other: [1; 32] }, &[3; 32], &[4; 32]));
        assert_ne!(c, code(&Keys { other: [9; 32], ..K }, &[3; 32], &[4; 32]));
        assert_ne!(commitment(&K, &[3; 32]), commitment(&K, &[4; 32]));
        assert_ne!(commitment(&K, &[3; 32]), commitment(&Keys { other: [9; 32], ..K }, &[3; 32]));
    }

    /// Somebody in the middle, with their own keys, gets different digits on the two screens
    /// (one chance in a million that they are the same).
    #[test]
    fn in_the_middle_the_codes_differ() {
        let same = (0..2000u32)
            .filter(|i| {
                let n = |t: u8| sha256(&[&[t], &i.to_be_bytes()]);
                let (a, b, m1, m2) = ([1; 32], [2; 32], [8; 32], [9; 32]);
                code(&Keys { starter: a, other: m1 }, &n(0), &n(1)) == code(&Keys { starter: m2, other: b }, &n(2), &n(3))
            })
            .count();
        assert!(same <= 1);
    }
}
