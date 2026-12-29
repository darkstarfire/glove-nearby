//! The two ends of the video. Each one speaks by its own input and output, that the service joins
//! through the link.
//!
//! Who shows says one byte at a time: `n`, ready for one more picture; `w`, the next has to be
//! whole; `h`, only H.264 from now on. Who sends makes a picture only when there is an `n` for it,
//! and always of the desk as it is then: in a slow network there are fewer pictures, and not late
//! ones. A picture is its length (4 bytes), the codec (1) and the video.

use crate::desk::{Desk, Wall};
use glove_nearby::video::{Codec, Decoder, Encoder};
use std::collections::VecDeque;
use std::io::{Read, Write};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

/// Pictures on their way at the same time.
const AHEAD: usize = 3;
/// The most of one picture.
const PICTURE_MAX: usize = 32 << 20;
const FPS: u32 = 60;

fn said(e: impl std::fmt::Display) -> String {
    e.to_string()
}

/// How much video a second, by how long the pictures take to be shown.
struct Pace {
    top: u64,
    rate: u64,
    late: u32,
    good: u32,
}

const SLOW: Duration = Duration::from_millis(140);
const FAST: Duration = Duration::from_millis(80);

impl Pace {
    fn new(w: usize, h: usize) -> Self {
        let top = (20e6 * ((w * h) as f64 / (1920.0 * 1080.0)).powf(0.6)) as u64;
        Self { top, rate: top, late: 0, good: 0 }
    }

    /// A picture was shown, `took` after it was sent. Some: the rate changes to that.
    fn shown(&mut self, took: Duration) -> Option<u64> {
        if took > SLOW {
            (self.late, self.good) = (self.late + 1, 0);
        } else if took < FAST {
            (self.late, self.good) = (self.late.saturating_sub(1), self.good + 1);
        }
        let new = if self.late >= 15 {
            (self.rate * 6 / 10).max(self.top / 10)
        } else if self.good >= 600 {
            (self.rate * 14 / 10).min(self.top)
        } else {
            return None;
        };
        (self.late, self.good) = (0, 0);
        (new != std::mem::replace(&mut self.rate, new)).then_some(new)
    }
}

/// What is said at the end, for who wants to know how it went.
#[derive(Default)]
struct Told {
    pictures: u32,
    bytes: usize,
    making: Duration,
    /// How many took each number of milliseconds, from being sent to being shown there.
    shown: Vec<u32>,
    first: Option<Instant>,
}

impl Told {
    fn took(&mut self, t: Duration) {
        let ms = (t.as_millis() as usize).min(999);
        self.shown.resize(1000, 0);
        self.shown[ms] += 1;
    }

    /// In how many milliseconds this part of them was shown.
    fn within(&self, part: f64) -> usize {
        let want = f64::from(self.shown.iter().sum::<u32>()) * part;
        let mut n = 0.0;
        self.shown.iter().position(|k| {
            n += f64::from(*k);
            n >= want
        }).unwrap_or(0)
    }

    fn say(&self) {
        let Some(first) = self.first.filter(|_| self.pictures > 0) else { return };
        let (n, s) = (f64::from(self.pictures), first.elapsed().as_secs_f64());
        eprintln!("glove-nearby-screen: {} pictures in {s:.1} s ({:.0} a second), {:.1} ms to make, shown there in {} ms (95%: {} ms), {:.1} Mbit/s", self.pictures, n / s, self.making.as_secs_f64() * 1000.0 / n, self.within(0.5), self.within(0.95), self.bytes as f64 * 8.0 / s / 1e6);
    }
}

#[derive(Default)]
struct Asked {
    ready: usize,
    whole: bool,
    h264: bool,
    /// When each picture that was not shown yet was sent.
    sent: VecDeque<Instant>,
    took: Vec<Duration>,
    all: Told,
}

/// `--send W H SCALE`: the desk of this computer.
pub fn send(w: usize, h: usize, scale: f64) -> Result<(), String> {
    let mut desk = Desk::open(w, h, scale).map_err(said)?;
    let asked = Arc::new((Mutex::new(Asked::default()), Condvar::new()));
    let a = asked.clone();
    std::thread::spawn(move || {
        let mut input = std::io::stdin().lock();
        let mut b = [0; 64];
        loop {
            // The end of the other side is the end of this one, that may be waiting for a change.
            let n = match input.read(&mut b) {
                Ok(n) if n > 0 => n,
                _ => {
                    a.0.lock().unwrap_or_else(|e| e.into_inner()).all.say();
                    std::process::exit(0)
                }
            };
            let mut s = a.0.lock().unwrap_or_else(|e| e.into_inner());
            for c in &b[..n] {
                match c {
                    b'n' => {
                        s.ready = (s.ready + 1).min(AHEAD);
                        if let Some(t) = s.sent.pop_front() {
                            let t = t.elapsed();
                            s.took.push(t);
                            s.all.took(t);
                        }
                    }
                    b'w' => s.whole = true,
                    b'h' => (s.h264, s.whole) = (true, true),
                    _ => std::process::exit(1),
                }
            }
            a.1.notify_one();
        }
    });
    let r = pictures(&mut desk, (w, h), &asked);
    asked.0.lock().unwrap_or_else(|e| e.into_inner()).all.say();
    r
}

/// Until one of the sides ends.
fn pictures(desk: &mut Desk, (w, h): (usize, usize), asked: &(Mutex<Asked>, Condvar)) -> Result<(), String> {
    let mut out = std::io::stdout().lock();
    let mut pace = Pace::new(w, h);
    let mut enc: Option<Encoder> = None;
    loop {
        let (whole, h264) = {
            let s = asked.0.lock().unwrap_or_else(|e| e.into_inner());
            let mut s = asked.1.wait_while(s, |s| s.ready == 0).unwrap_or_else(|e| e.into_inner());
            for t in std::mem::take(&mut s.took) {
                if pace.shown(t).is_some() {
                    enc = None;
                }
            }
            (std::mem::take(&mut s.whole), s.h264)
        };
        if h264 && enc.as_ref().is_some_and(|e| e.codec != Codec::H264) {
            enc = None;
        }
        let fresh = enc.is_none();
        let e = match &mut enc {
            Some(e) => e,
            none => none.insert(Encoder::open(if h264 { &[Codec::H264] } else { &[Codec::Hevc, Codec::H264] }, (w, h), FPS, pace.rate)?),
        };
        let codec = e.codec;
        let r = desk.next(|p| -> Result<(), String> {
            let start = Instant::now();
            let Some(data) = e.frame(p, whole || fresh)? else { return Ok(()) };
            {
                let mut s = asked.0.lock().unwrap_or_else(|e| e.into_inner());
                s.ready -= 1;
                s.sent.push_back(Instant::now());
                s.all.first.get_or_insert(start);
                s.all.pictures += 1;
                s.all.bytes += data.len();
                s.all.making += start.elapsed();
            }
            let mut head = [0; 5];
            head[..4].copy_from_slice(&(data.len() as u32).to_be_bytes());
            head[4] = u8::from(codec == Codec::H264);
            out.write_all(&head).and_then(|()| out.write_all(data)).and_then(|()| out.flush()).map_err(said)
        });
        match r {
            Ok(r) => r?,
            // The arrow went back, or what is there may not be seen now.
            Err(e) if e.kind() == std::io::ErrorKind::UnexpectedEof => return Ok(()),
            Err(e) => return Err(said(e)),
        }
    }
}

/// The head of a picture: its length and the codec.
fn head(b: [u8; 5]) -> Option<(usize, Codec)> {
    let n = u32::from_be_bytes([b[0], b[1], b[2], b[3]]) as usize;
    let codec = match b[4] {
        0 => Codec::Hevc,
        1 => Codec::H264,
        _ => return None,
    };
    (n > 0 && n <= PICTURE_MAX).then_some((n, codec))
}

/// `--view W H`: the desk of the other computer, on this monitor.
pub fn view(w: usize, h: usize) -> Result<(), String> {
    let mut wall = Wall::open(w, h).map_err(said)?;
    let (mut input, mut out) = (std::io::stdin().lock(), std::io::stdout().lock());
    let mut say = |b: &[u8]| out.write_all(b).and_then(|()| out.flush()).map_err(said);
    say(&[b'n'; AHEAD])?;
    let mut dec: Option<(Codec, Decoder)> = None;
    let (mut data, mut wrong) = (Vec::new(), 0);
    loop {
        let mut b = [0; 5];
        if input.read_exact(&mut b).is_err() {
            return Ok(());
        }
        let (n, codec) = head(b).ok_or("not a picture")?;
        data.clear();
        (&mut input).take(n as u64).read_to_end(&mut data).map_err(said)?;
        if data.len() != n {
            return Err("cut in the middle".into());
        }
        if dec.as_ref().is_none_or(|d| d.0 != codec) {
            dec = Decoder::open(codec, (w, h)).ok().map(|d| (codec, d));
        }
        let shown = match dec.as_mut().map(|d| d.1.frame(&data)) {
            Some(Ok(Some(p))) => {
                wall.show(&p).map_err(said)?;
                true
            }
            Some(Ok(None)) => true,
            _ => false,
        };
        if shown {
            wrong = 0;
        } else {
            // This card does not do it, or something was wrong: another start, and then H.264.
            wrong += 1;
            dec = None;
            match wrong {
                1..=AHEAD => say(b"w")?,
                n if n == AHEAD + 1 => say(b"h")?,
                n if n > 4 * AHEAD => return Err("this card does not show the video".into()),
                _ => {}
            }
        }
        say(b"n")?;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_slow_network_gets_less_and_then_more_again() {
        let mut p = Pace::new(1920, 1080);
        let (slow, fast) = (Duration::from_millis(300), Duration::from_millis(30));
        assert_eq!(p.top, 20_000_000);
        // One that is late now and then changes nothing.
        assert!((0..500).all(|i| p.shown(if i % 10 == 0 { slow } else { fast }).is_none()));
        let r: Vec<u64> = (0..200).filter_map(|_| p.shown(slow)).collect();
        assert_eq!((r[0], *r.last().unwrap()), (12_000_000, 2_000_000));
        let r: Vec<u64> = (0..10_000).filter_map(|_| p.shown(fast)).collect();
        assert_eq!(*r.last().unwrap(), 20_000_000);
    }

    #[test]
    fn only_pictures_of_a_possible_size() {
        assert_eq!(head([0, 0, 1, 0, 0]), Some((256, Codec::Hevc)));
        assert_eq!(head([0, 0, 1, 0, 1]), Some((256, Codec::H264)));
        for b in [[0, 0, 0, 0, 0], [255, 0, 0, 0, 0], [0, 0, 1, 0, 9]] {
            assert_eq!(head(b), None);
        }
    }
}
