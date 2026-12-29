//! The compositor of this computer (screencast.rs of Glove), with pictures in NV12, in shared
//! memory: the desk to be sent (`DESK`), when something changes; and the wall where the one of
//! the other computer is shown (`VIEW`).

use glove_nearby::video::Picture;
use std::io::{Error, ErrorKind, Read, Result, Write};
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd};
use std::os::unix::net::UnixStream;
use std::path::PathBuf;

/// The most descriptors that come (one for each picture).
const MOST: usize = 8;

pub struct Desk {
    stream: UnixStream,
    buf: Vec<u8>,
    pictures: Vec<Shared>,
    pub size: (usize, usize),
}

fn invalid(what: &str) -> Error {
    Error::new(ErrorKind::InvalidData, what)
}

/// The number of `FRAME <n>` or `FREE <n>`.
fn number(line: &[u8], what: &str) -> Option<usize> {
    std::str::from_utf8(line).ok()?.strip_prefix(what)?.parse().ok()
}

/// `READY <width> <height> …`.
fn ready(line: &str) -> Option<(usize, usize)> {
    let mut f = line.strip_prefix("READY\t")?.split('\t').map(|v| v.parse::<usize>().ok());
    let (w, h) = (f.next()??, f.next()??);
    ((128..=8192).contains(&w) && (128..=8192).contains(&h) && w % 4 == 0 && h % 2 == 0).then_some((w, h))
}

/// Asks the compositor for pictures of this size. It closes if it may not be.
fn ask(what: &str, (w, h): (usize, usize)) -> Result<(UnixStream, Vec<u8>, Vec<Shared>)> {
    let dir = std::env::var_os("XDG_RUNTIME_DIR").ok_or_else(|| invalid("no XDG_RUNTIME_DIR"))?;
    let name = std::env::var("WAYLAND_DISPLAY").map_err(|_| invalid("no WAYLAND_DISPLAY"))?;
    let mut stream = UnixStream::connect(PathBuf::from(dir).join(format!("glove-screencast-{name}")))?;
    stream.write_all(what.as_bytes())?;
    let (text, fds) = receive(&stream)?;
    let end = text.iter().position(|b| *b == b'\n').ok_or_else(|| invalid("not an answer"))?;
    std::str::from_utf8(&text[..end]).ok().and_then(ready).filter(|s| *s == (w, h)).ok_or_else(|| invalid("a desk of another size"))?;
    let pictures = fds.into_iter().map(|f| Shared::map(f, w * h * 3 / 2)).collect::<Result<Vec<_>>>()?;
    if pictures.is_empty() {
        return Err(invalid("no pictures"));
    }
    Ok((stream, text[end + 1..].to_vec(), pictures))
}

/// Where the desk of the other computer is shown.
pub struct Wall {
    stream: UnixStream,
    buf: Vec<u8>,
    pictures: Vec<Shared>,
    free: Vec<usize>,
}

impl Wall {
    pub fn open(w: usize, h: usize) -> Result<Self> {
        let (stream, buf, pictures) = ask(&format!("VIEW\t{w}\t{h}\n"), (w, h))?;
        let free = (0..pictures.len()).collect();
        Ok(Self { stream, buf, pictures, free })
    }

    /// Waits for the compositor to be done with an older one, if it has them all.
    pub fn show(&mut self, p: &Picture) -> Result<()> {
        let n = loop {
            if let Some(n) = self.free.pop() {
                break n;
            }
            let mut b = [0; 512];
            match self.stream.read(&mut b)? {
                0 => return Err(ErrorKind::UnexpectedEof.into()),
                n => self.buf.extend_from_slice(&b[..n]),
            }
            while let Some(end) = self.buf.iter().position(|b| *b == b'\n') {
                let line: Vec<u8> = self.buf.drain(..=end).collect();
                let n = number(&line[..end], "FREE\t").filter(|n| *n < self.pictures.len() && !self.free.contains(n)).ok_or_else(|| invalid("not a picture"))?;
                self.free.push(n);
            }
        };
        let (w, h) = p.size;
        let out = self.pictures[n].bytes_mut();
        if out.len() != w * h * 3 / 2 {
            return Err(invalid("a picture of another size"));
        }
        let (y, uv) = out.split_at_mut(w * h);
        for (to, from) in y.chunks_exact_mut(w).zip(p.y.chunks(p.lines.0)) {
            to.copy_from_slice(&from[..w]);
        }
        for (to, from) in uv.chunks_exact_mut(w).zip(p.uv.chunks(p.lines.1)) {
            to.copy_from_slice(&from[..w]);
        }
        self.stream.write_all(format!("FRAME\t{n}\n").as_bytes())
    }
}

impl Desk {
    /// Asks for the desk drawn for a monitor like this one. The compositor refuses (closes) if
    /// the other computer may not see it.
    pub fn open(w: usize, h: usize, scale: f64) -> Result<Self> {
        let (stream, buf, pictures) = ask(&format!("DESK\t{w}\t{h}\t{scale}\n"), (w, h))?;
        Ok(Self { stream, buf, pictures, size: (w, h) })
    }

    /// Waits for the next picture and gives it to `use_it`; with more than one waiting, only the
    /// newest is of use.
    pub fn next<T>(&mut self, use_it: impl FnOnce(&[u8]) -> T) -> Result<T> {
        let mut newest: Option<usize> = None;
        while newest.is_none() {
            while let Some(end) = self.buf.iter().position(|b| *b == b'\n') {
                let line: Vec<u8> = self.buf.drain(..=end).collect();
                let n = number(&line[..end], "FRAME\t").filter(|n| *n < self.pictures.len()).ok_or_else(|| invalid("not a picture"))?;
                if let Some(old) = newest.replace(n) {
                    self.free(old)?;
                }
            }
            if newest.is_none() {
                let mut b = [0; 512];
                match self.stream.read(&mut b)? {
                    0 => return Err(ErrorKind::UnexpectedEof.into()),
                    n => self.buf.extend_from_slice(&b[..n]),
                }
            }
        }
        let n = newest.unwrap_or(0);
        let r = use_it(self.pictures[n].bytes());
        self.free(n)?;
        Ok(r)
    }

    fn free(&mut self, n: usize) -> Result<()> {
        self.stream.write_all(format!("FREE\t{n}\n").as_bytes())
    }
}

/// The memory of a picture.
struct Shared {
    at: *mut libc::c_void,
    len: usize,
}

impl Shared {
    fn map(fd: OwnedFd, len: usize) -> Result<Self> {
        let file = std::fs::File::from(fd);
        if file.metadata()?.len() < len as u64 {
            return Err(invalid("a picture too small"));
        }
        // Safety: the size was checked, and the compositor sealed it; checked below.
        let at = unsafe { libc::mmap(std::ptr::null_mut(), len, libc::PROT_READ | libc::PROT_WRITE, libc::MAP_SHARED, file.as_raw_fd(), 0) };
        if at == libc::MAP_FAILED {
            return Err(Error::last_os_error());
        }
        Ok(Self { at, len })
    }

    fn bytes(&self) -> &[u8] {
        // Safety: mapped by `map` with this size; the compositor does not write to a picture
        // between its FRAME and our FREE.
        unsafe { std::slice::from_raw_parts(self.at.cast(), self.len) }
    }
}

impl Shared {
    fn bytes_mut(&mut self) -> &mut [u8] {
        // Safety: as in `bytes`; the compositor does not read it between its FREE and our FRAME.
        unsafe { std::slice::from_raw_parts_mut(self.at.cast(), self.len) }
    }
}

impl Drop for Shared {
    fn drop(&mut self) {
        // Safety: mapped by `map`, once.
        unsafe { libc::munmap(self.at, self.len) };
    }
}

/// One read, with the descriptors that came along.
fn receive(from: &UnixStream) -> Result<(Vec<u8>, Vec<OwnedFd>)> {
    let mut text = vec![0u8; 512];
    // In u64: the header of the message has to be aligned.
    let mut control = [0u64; 16];
    let mut fds = Vec::new();
    // Safety: the message points to `text` and `control`, with their sizes; the kernel says
    // how much it filled, and each descriptor that arrives is new and only ours.
    unsafe {
        assert!(libc::CMSG_SPACE((MOST * size_of::<RawFd>()) as u32) as usize <= size_of_val(&control));
        let mut iov = libc::iovec { iov_base: text.as_mut_ptr().cast(), iov_len: text.len() };
        let mut msg: libc::msghdr = std::mem::zeroed();
        msg.msg_iov = &mut iov;
        msg.msg_iovlen = 1;
        msg.msg_control = control.as_mut_ptr().cast();
        msg.msg_controllen = size_of_val(&control) as _;
        let n = loop {
            let n = libc::recvmsg(from.as_raw_fd(), &mut msg, libc::MSG_CMSG_CLOEXEC);
            if n >= 0 {
                break n as usize;
            }
            let e = Error::last_os_error();
            if e.kind() != ErrorKind::Interrupted {
                return Err(e);
            }
        };
        text.truncate(n);
        let mut head = libc::CMSG_FIRSTHDR(&msg);
        while !head.is_null() {
            if (*head).cmsg_level == libc::SOL_SOCKET && (*head).cmsg_type == libc::SCM_RIGHTS {
                let count = ((*head).cmsg_len as usize - libc::CMSG_LEN(0) as usize) / size_of::<RawFd>();
                for i in 0..count {
                    fds.push(OwnedFd::from_raw_fd(libc::CMSG_DATA(head).cast::<RawFd>().add(i).read_unaligned()));
                }
            }
            head = libc::CMSG_NXTHDR(&msg, head);
        }
    }
    if text.is_empty() {
        return Err(Error::new(ErrorKind::PermissionDenied, "the desk may not be shown now"));
    }
    Ok((text, fds))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn what_the_compositor_says() {
        assert_eq!(ready("READY\t1920\t1080\t0\t0\t1920\t1080"), Some((1920, 1080)));
        for l in ["READY\t1922\t1080\t0", "READY\t99999\t1080", "READY\t0\t0", "READY\t1920", "FRAME\t1"] {
            assert_eq!(ready(l), None, "{l}");
        }
        assert_eq!((number(b"FRAME\t2", "FRAME\t"), number(b"FRAME\t-1", "FRAME\t"), number(b"x", "FREE\t")), (Some(2), None, None));
    }
}
