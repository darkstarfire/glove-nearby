//! The desk of the other computer on this monitor. The video is made and shown by another
//! program, `glove-nearby-screen`, that has no key: here its two ends are only joined, by a stream
//! of the link (what they say to each other: src/bin/glove-nearby-screen/talk.rs).
//!
//! It lasts as long as the arrow is on the other side, and only starts if the person allowed it
//! there. The compositor checks both too, before it gives any picture.

use crate::net::{self, Msg};
use crate::service::Service;
use quinn::{RecvStream, SendStream};
use serde_json::{Value, json};
use std::process::Stdio;
use std::sync::Arc;
use std::time::Duration;
use tokio::io::{BufReader, copy_buf};
use tokio::process::{Child, Command};

/// How often it sees whether it still may go on.
const LOOK: Duration = Duration::from_millis(100);

/// A monitor that can be asked for: pixels as the video wants them, and a scale that exists.
fn sane((w, h, scale): (u32, u32, f64)) -> bool {
    (640..=4096).contains(&w) && (480..=4096).contains(&h) && w % 4 == 0 && h % 2 == 0 && (0.5..=4.0).contains(&scale)
}

/// The monitor asked for when the person chose a resolution of `lines` (0: the one it has), never
/// more than it has. The desk keeps the same room while its text can still be read (a scale of 1);
/// from there on there is less room, and all is larger.
fn chosen((w, h, scale): (u32, u32, f64), lines: u32) -> (u32, u32, f64) {
    let short = w.min(h);
    if lines == 0 || lines >= short {
        return (w, h, scale);
    }
    let k = f64::from(lines) / f64::from(short);
    let to = |v: u32, step: u32| (f64::from(v) * k / f64::from(step)).round() as u32 * step;
    let less = (to(w, 4), to(h, 2), (scale * k).max(scale.min(1.0)));
    if sane(less) { less } else { (w, h, scale) }
}

/// The program beside this one.
fn program(args: &[String]) -> std::io::Result<Child> {
    let exe = std::env::current_exe()?;
    // An update puts another file under a program that is running.
    let exe = exe.to_string_lossy();
    let path = std::path::Path::new(exe.strip_suffix(" (deleted)").unwrap_or(&exe)).with_file_name("glove-nearby-screen");
    Command::new(path).args(args).stdin(Stdio::piped()).stdout(Stdio::piped()).kill_on_drop(true).spawn()
}

/// Joins the program to the stream until one of them ends, or it may not go on.
async fn join(mut child: Child, mut tx: SendStream, rx: RecvStream, may: impl Fn() -> bool) {
    let (Some(mut to), Some(from)) = (child.stdin.take(), child.stdout.take()) else { return };
    let (mut from, mut rx) = (BufReader::with_capacity(1 << 16, from), BufReader::with_capacity(1 << 16, rx));
    let watch = async {
        while may() {
            tokio::time::sleep(LOOK).await;
        }
    };
    tokio::select! {
        biased;
        _ = watch => {}
        _ = copy_buf(&mut from, &mut tx) => {}
        _ = copy_buf(&mut rx, &mut to) => {}
    }
    // It ends by itself when nobody speaks to it.
    drop(to);
    if tokio::time::timeout(Duration::from_millis(300), child.wait()).await.is_err() {
        let _ = child.kill().await;
    }
    // What was not sent yet is of no use any more.
    let _ = tx.reset(0u8.into());
}

impl Service {
    /// The computer whose arrow is here asks to see this desk.
    pub(crate) async fn show_screen(self: &Arc<Self>, who: &str, turn: u32, size: (u32, u32, f64), arrow: bool, mut tx: SendStream, rx: RecvStream) {
        let allowed = || self.lock().store.saved.paired.iter().any(|p| p.id == who && p.show);
        if !allowed() || !sane(size) {
            let _ = net::send(&mut tx, &Msg::Refused { id: 0 }).await;
            let _ = tx.finish();
            return;
        }
        // The arrow comes by another stream, and may still be on its way.
        for _ in 0..20 {
            if self.lock().input.is_guest(who, turn) {
                break;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        let may = || allowed() && self.lock().input.is_guest(who, turn);
        if !may() {
            return;
        }
        // The keys, the clicks and the files go first.
        let _ = tx.set_priority(-1);
        if net::send(&mut tx, &Msg::Shown).await.is_err() {
            return;
        }
        // The arrow is drawn there, without waiting for the video.
        if arrow {
            self.lock().input.desk(json!({"do": "drawn"}));
        }
        let (w, h, scale) = size;
        match program(&["--send".into(), w.to_string(), h.to_string(), scale.to_string()]) {
            Ok(c) => join(c, tx, rx, may).await,
            Err(e) => eprintln!("glove-nearby: glove-nearby-screen: {e}"),
        }
    }

    /// The arrow crossed to `peer`: its desk comes to the monitor that `v` tells, if the person
    /// wants it here and allowed it there.
    pub(crate) fn view_screen(self: &Arc<Self>, peer: String, turn: u32, v: &Value) {
        let n = |k: &str| v[k].as_u64().and_then(|n| u32::try_from(n).ok()).unwrap_or(0);
        let size = (n("w"), n("h"), v["scale"].as_f64().unwrap_or(0.0));
        // One from before this shows only pictures with all the pixels, and draws no arrow.
        let arrow = v["arrow"].as_bool().unwrap_or(false);
        let svc = self.clone();
        if !sane(size) {
            return;
        }
        tokio::spawn(async move {
            let may = || {
                let s = svc.lock();
                s.input.is_away(&peer, turn) && s.store.saved.paired.iter().any(|p| p.id == peer && p.view)
            };
            while may() {
                let (c, lines) = {
                    let s = svc.lock();
                    (s.input.conn(&peer), if arrow { s.store.saved.paired.iter().find(|p| p.id == peer).map_or(0, |p| p.lines()) } else { 0 })
                };
                let Some(c) = c else { return };
                let size = chosen(size, lines);
                // The arrow is drawn here, over a desk that may have another size.
                svc.lock().input.desk(json!({"do": "room", "w": f64::from(size.0) / size.2, "h": f64::from(size.1) / size.2}));
                let Ok((mut tx, mut rx)) = c.open_bi().await else { return };
                if net::send(&mut tx, &Msg::Screen { turn, w: size.0, h: size.1, scale: size.2, arrow }).await.is_err() {
                    return;
                }
                match net::read_soon(&mut rx).await {
                    Ok(Msg::Shown) => {}
                    Ok(Msg::Refused { .. }) => {
                        svc.lock().input.desk(json!({"do": "unseen"}));
                        return;
                    }
                    // One from before this, that does not know what was asked.
                    _ => return,
                }
                match program(&["--view".into(), size.0.to_string(), size.1.to_string()]) {
                    Ok(p) => join(p, tx, rx, may).await,
                    Err(e) => {
                        eprintln!("glove-nearby: glove-nearby-screen: {e}");
                        return;
                    }
                }
                // It stops there for a while when a password is asked: it comes back after.
                tokio::time::sleep(Duration::from_secs(1)).await;
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_monitors_that_exist() {
        assert!(sane((1920, 1080, 1.0)) && sane((3840, 2160, 2.0)));
        for s in [(1922, 1080, 1.0), (1920, 1081, 1.0), (0, 0, 1.0), (99_996, 1080, 1.0), (1920, 1080, 0.0), (1920, 1080, f64::NAN)] {
            assert!(!sane(s), "{s:?}");
        }
    }

    #[test]
    fn the_resolution_that_was_chosen() {
        let k4 = (3840, 2160, 1.5);
        assert_eq!([0, 2160, 1440, 1080, 720].map(|l| chosen(k4, l)), [k4, k4, (2560, 1440, 1.0), (1920, 1080, 1.0), (1280, 720, 1.0)]);
        // The same room, while it can be.
        assert_eq!(chosen((3840, 2160, 2.0), 1080), (1920, 1080, 1.0));
        // Never more than the monitor has; and the shape of the monitor stays.
        assert_eq!(chosen((1920, 1080, 1.0), 1440), (1920, 1080, 1.0));
        assert_eq!(chosen((3440, 1440, 1.0), 1080), (2580, 1080, 1.0));
        assert_eq!(chosen((2160, 3840, 1.5), 1080), (1080, 1920, 1.0));
        for s in [(1366, 768, 1.0), (1920, 1200, 1.25), (2256, 1504, 1.5), (3000, 2000, 2.0)] {
            assert!([1440, 1080, 720, 1].iter().all(|l| { let c = chosen(s, *l); sane(c) || c == s }));
        }
    }
}
