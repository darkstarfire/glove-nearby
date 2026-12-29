//! `glove-nearby-screen --measure`: what the video card of this computer can do, to know what to
//! promise. Pictures like a desk with text, that scrolls.

use glove_nearby::video::{Codec, Decoder, Encoder};
use std::time::{Duration, Instant};

/// Dark marks on white, as text is, `n` steps down.
pub fn page((w, h): (usize, usize), n: usize, out: &mut Vec<u8>) {
    out.clear();
    for y in 0..h {
        let line = (y + n * 12) / 18;
        let inside = (y + n * 12) % 18 < 11;
        out.extend((0..w).map(|x| {
            let mark = (x / 7).wrapping_mul(2_654_435_761).wrapping_add(line.wrapping_mul(40_503)) >> 5;
            if inside && mark % 5 != 0 && (x % 7 + mark % 3) % 3 != 0 { 40u8 } else { 235 }
        }));
    }
    out.resize(w * h * 3 / 2, 128);
}

fn say(what: &str, v: &mut [Duration]) {
    v.sort();
    let ms = |d: Duration| d.as_secs_f64() * 1000.0;
    if let (Some(m), Some(p), Some(x)) = (v.get(v.len() / 2), v.get(v.len() * 95 / 100), v.last()) {
        println!("    {what:<10} {:5.1} ms   95%: {:5.1}   worst: {:5.1}", ms(*m), ms(*p), ms(*x));
    }
}

fn one(size: (usize, usize), codec: Codec, rate: u64) -> Result<(), String> {
    const FRAMES: usize = 180;
    let mut e = Encoder::open(&[codec], size, 60, rate)?;
    let mut d = Decoder::open(codec, size);
    let pages: Vec<Vec<u8>> = (0..12).map(|n| { let mut p = Vec::new(); page(size, n, &mut p); p }).collect();
    let (mut enc, mut dec, mut bytes) = (Vec::new(), Vec::new(), 0);
    let start = Instant::now();
    for n in 0..FRAMES {
        std::thread::sleep((start + Duration::from_secs(1) * n as u32 / 60).saturating_duration_since(Instant::now()));
        let t = Instant::now();
        let Some(data) = e.frame(&pages[n % pages.len()], n == 0)? else { continue };
        let t = (t, Instant::now());
        bytes += data.len();
        if n >= 10 {
            enc.push(t.1 - t.0);
        }
        if let Ok(d) = &mut d {
            let shown = d.frame(data)?.is_some();
            if shown && n >= 10 {
                dec.push(t.1.elapsed());
            }
        }
    }
    println!("  {}x{} {}, {:.0} Mbit/s", size.0, size.1, e.name, bytes as f64 * 8.0 * 60.0 / FRAMES as f64 / 1e6);
    say("compress", &mut enc);
    match d {
        Ok(_) => say("show", &mut dec),
        Err(w) => println!("    show       no: {w}"),
    }
    Ok(())
}

pub fn run() -> bool {
    let mut any = false;
    for (size, mbit) in [((1920, 1080), 20), ((3840, 2160), 45)] {
        for codec in [Codec::Hevc, Codec::H264] {
            match one(size, codec, mbit * 1_000_000) {
                Ok(()) => any = true,
                Err(w) => println!("  {}x{} {codec:?}: no ({w})", size.0, size.1),
            }
        }
    }
    any
}
