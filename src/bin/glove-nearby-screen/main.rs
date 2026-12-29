//! The desk of another computer on this monitor: its video, apart from the service. What reads
//! video that comes from the network has no key and no socket of the service.
//!
//! For now only the engine and its measure; the screen itself comes next.

mod measure;

use std::process::ExitCode;

fn main() -> ExitCode {
    match std::env::args().nth(1).as_deref() {
        Some("--measure") => {
            println!("glove-nearby-screen {}: the video card of this computer", env!("CARGO_PKG_VERSION"));
            if measure::run() { ExitCode::SUCCESS } else { ExitCode::FAILURE }
        }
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
