//! The desk of another computer on this monitor: its video, apart from the service. What reads
//! video that comes from the network has no key and no socket of the service.
//!
//! The service starts it, on both sides (src/screen.rs).

mod desk;
mod measure;
mod talk;

use std::process::ExitCode;

fn main() -> ExitCode {
    match std::env::args().nth(1).as_deref() {
        Some("--measure") => {
            println!("glove-nearby-screen {}: the video card of this computer", env!("CARGO_PKG_VERSION"));
            if measure::run() { ExitCode::SUCCESS } else { ExitCode::FAILURE }
        }
        Some(a @ ("--check" | "--send" | "--view")) => match if a == "--check" { check() } else { talk(a == "--send") } {
            Ok(()) => ExitCode::SUCCESS,
            // The service went first.
            Err(e) if e.starts_with("Broken pipe") => ExitCode::SUCCESS,
            Err(e) => {
                eprintln!("glove-nearby-screen: {e}");
                ExitCode::FAILURE
            }
        },
        Some("--version") => {
            println!("glove-nearby-screen {}", env!("CARGO_PKG_VERSION"));
            ExitCode::SUCCESS
        }
        _ => {
            eprintln!("usage: glove-nearby-screen --measure");
            ExitCode::from(2)
        }
    }
}

fn talk(send: bool) -> Result<(), String> {
    let n: Vec<f64> = std::env::args().skip(2).filter_map(|a| a.parse().ok()).collect();
    match n[..] {
        [w, h, scale] if send => talk::send(w as usize, h as usize, scale),
        [w, h] if !send => talk::view(w as usize, h as usize),
        _ => Err("--send W H SCALE, --view W H".into()),
    }
}

/// `--check W H SCALE SECONDS FILE`, for the tests: the desk goes through the video and back, and
/// the last picture (only the light) is written to FILE.
fn check() -> Result<(), String> {
    use glove_nearby::video::{Codec, Decoder, Encoder};
    use std::time::{Duration, Instant};
    let a: Vec<String> = std::env::args().skip(2).collect();
    let [w, h, scale, secs, file] = &a[..] else { return Err("W H SCALE SECONDS FILE".into()) };
    let n = |s: &String| s.parse::<f64>().map_err(|e| e.to_string());
    let (w, h, scale, secs) = (n(w)? as usize, n(h)? as usize, n(scale)?, n(secs)?);
    let mut d = desk::Desk::open(w, h, scale).map_err(|e| e.to_string())?;
    let mut e = Encoder::open(&[Codec::Hevc, Codec::H264], d.size, 60, 30_000_000)?;
    let mut back = Decoder::open(e.codec, d.size)?;
    let (start, mut frames, mut bytes, mut busy) = (Instant::now(), 0u32, 0, Duration::ZERO);
    let mut last = Vec::new();
    while start.elapsed().as_secs_f64() < secs {
        let r: Result<(), String> = d
            .next(|p| {
                let t = Instant::now();
                let Some(data) = e.frame(p, frames == 0)? else { return Ok(()) };
                busy += t.elapsed();
                bytes += data.len();
                if let Some(s) = back.frame(data)? {
                    last.clear();
                    (0..s.size.1).for_each(|y| last.extend_from_slice(&s.y[y * s.lines.0..][..s.size.0]));
                }
                Ok(())
            })
            .map_err(|e| e.to_string())?;
        r?;
        frames += 1;
    }
    let took = start.elapsed().as_secs_f64();
    println!("{} {w}x{h}: {frames} pictures in {took:.1} s ({:.0} a second), {:.1} ms to compress each, {:.1} Mbit/s", e.name, f64::from(frames) / took, busy.as_secs_f64() * 1000.0 / f64::from(frames.max(1)), bytes as f64 * 8.0 / took / 1e6);
    std::fs::write(file, [format!("P5 {w} {h} 255\n").as_bytes(), &last].concat()).map_err(|e| e.to_string())
}

#[cfg(test)]
mod tests {
    use glove_nearby::video::{Codec, Decoder, Encoder};

    /// Where there is no card for it (the CI), there is nothing to see.
    #[test]
    fn a_picture_comes_back_as_it_went() {
        let size = (640, 360);
        for codec in [Codec::Hevc, Codec::H264] {
            let Ok(mut e) = Encoder::open(&[codec], size, 60, 20_000_000) else { continue };
            let Ok(mut d) = Decoder::open(codec, size) else { continue };
            let mut p = Vec::new();
            for n in 0..8 {
                crate::measure::page(size, n, &mut p);
                // One in, one out: nothing waits for the next.
                let data = e.frame(&p, n == 0).unwrap().expect("the data of this picture").to_vec();
                let s = d.frame(&data).unwrap().expect("this picture");
                assert_eq!(s.size, size, "{codec:?}");
                let off: u64 = (0..size.1).map(|y| (0..size.0).map(|x| u64::from(s.y[y * s.lines.0 + x].abs_diff(p[y * size.0 + x]))).sum::<u64>()).sum();
                assert!(off / ((size.0 * size.1) as u64) < 12, "{codec:?} {n}: {off}");
            }
            // Rubbish from the network is an error, and nothing worse.
            assert!(!matches!(d.frame(&[0x55; 900]), Ok(Some(_))));
            assert!(d.frame(&[]).is_err());
        }
        assert!(Encoder::open(&[Codec::H264], (641, 360), 60, 1_000_000).is_err());
    }
}
