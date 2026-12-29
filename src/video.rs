//! Video by the card, one frame at a time (video.c).

use std::ffi::{c_char, c_int, CStr, CString};
use std::path::PathBuf;
use std::ptr::NonNull;

#[repr(C)]
struct Enc {
    _p: [u8; 0],
}
#[repr(C)]
struct Dec {
    _p: [u8; 0],
}
#[repr(C)]
struct Shown {
    y: *const u8,
    uv: *const u8,
    y_line: c_int,
    uv_line: c_int,
    w: c_int,
    h: c_int,
}

unsafe extern "C" {
    fn gv_quiet();
    fn gv_enc_open(name: *const c_char, node: *const c_char, w: c_int, h: c_int, fps: c_int, rate: i64, why: *mut c_int) -> *mut Enc;
    fn gv_enc_frame(e: *mut Enc, y: *const u8, uv: *const u8, whole: c_int, data: *mut *const u8, len: *mut usize) -> c_int;
    fn gv_enc_close(e: *mut Enc);
    fn gv_dec_open(hevc: c_int, cuda: c_int, node: *const c_char, why: *mut c_int) -> *mut Dec;
    fn gv_dec_frame(d: *mut Dec, data: *const u8, len: usize, s: *mut Shown) -> c_int;
    fn gv_dec_close(d: *mut Dec);
    fn gv_why(r: c_int, out: *mut c_char, len: usize);
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Codec {
    Hevc,
    H264,
}

fn why(r: c_int) -> String {
    let mut b = [0 as c_char; 128];
    // Safety: it writes at most its length, with the zero.
    unsafe {
        gv_why(r, b.as_mut_ptr(), b.len());
        CStr::from_ptr(b.as_ptr()).to_string_lossy().into_owned()
    }
}

/// Where the work can be done: the cards, by what drives them. NVIDIA first, which is the one
/// that draws when there are two.
fn places() -> Vec<(bool, CString)> {
    let mut out = Vec::new();
    if std::path::Path::new("/dev/nvidiactl").exists() {
        out.push((true, CString::default()));
    }
    let mut nodes: Vec<PathBuf> = std::fs::read_dir("/dev/dri").into_iter().flatten().flatten().map(|e| e.path()).filter(|p| p.file_name().is_some_and(|n| n.to_string_lossy().starts_with("renderD"))).collect();
    nodes.sort();
    out.extend(nodes.into_iter().filter_map(|p| Some((false, CString::new(p.into_os_string().into_encoded_bytes()).ok()?))));
    // Safety: it only sets how much the library writes to the terminal.
    unsafe { gv_quiet() };
    out
}

pub struct Encoder {
    e: NonNull<Enc>,
    size: (usize, usize),
    pub codec: Codec,
    pub name: &'static str,
}

impl Encoder {
    /// The first card that can, in the first of `codecs` that it can.
    pub fn open(codecs: &[Codec], (w, h): (usize, usize), fps: u32, rate: u64) -> Result<Self, String> {
        if w < 128 || h < 128 || w > 8192 || h > 8192 || w % 2 != 0 || h % 2 != 0 {
            return Err(format!("{w}x{h}: not a size for video"));
        }
        let mut said = vec!["no video card".to_string()];
        for (nvidia, node) in places() {
            for codec in codecs {
                let name = match (codec, nvidia) {
                    (Codec::Hevc, true) => c"hevc_nvenc",
                    (Codec::Hevc, false) => c"hevc_vaapi",
                    (Codec::H264, true) => c"h264_nvenc",
                    (Codec::H264, false) => c"h264_vaapi",
                };
                let mut r = 0;
                // Safety: the texts live through the call; the result is checked.
                let e = unsafe { gv_enc_open(name.as_ptr(), node.as_ptr(), w as c_int, h as c_int, fps as c_int, rate as i64, &mut r) };
                let name = name.to_str().unwrap_or("");
                match NonNull::new(e) {
                    Some(e) => return Ok(Self { e, size: (w, h), codec: *codec, name }),
                    None => said.push(format!("{name}: {}", why(r))),
                }
            }
        }
        Err(said.split_off(usize::from(said.len() > 1)).join("; "))
    }

    /// `nv12`: the light and then the colours, with no room between the lines. `whole`: one that
    /// does not need those before it.
    pub fn frame(&mut self, nv12: &[u8], whole: bool) -> Result<Option<&[u8]>, String> {
        let light = self.size.0 * self.size.1;
        if nv12.len() != light * 3 / 2 {
            return Err("a picture of another size".into());
        }
        let (mut data, mut len) = (std::ptr::null(), 0);
        // Safety: the size was checked; what comes back lives until the next call, that needs
        // `&mut self` as this one.
        unsafe {
            match gv_enc_frame(self.e.as_ptr(), nv12.as_ptr(), nv12.as_ptr().add(light), whole.into(), &mut data, &mut len) {
                0 => Ok(None),
                r if r < 0 => Err(why(r)),
                _ => Ok(Some(std::slice::from_raw_parts(data, len))),
            }
        }
    }
}

impl Drop for Encoder {
    fn drop(&mut self) {
        // Safety: opened by `open`, closed once.
        unsafe { gv_enc_close(self.e.as_ptr()) };
    }
}

pub struct Picture<'a> {
    pub y: &'a [u8],
    pub uv: &'a [u8],
    /// Bytes from a line to the next.
    pub lines: (usize, usize),
    pub size: (usize, usize),
}

pub struct Decoder {
    d: NonNull<Dec>,
    size: (usize, usize),
}

impl Decoder {
    /// `size`: the one of what is shown. Some cards (HEVC on AMD) make whole blocks, and give
    /// lines too many at the end.
    pub fn open(codec: Codec, size: (usize, usize)) -> Result<Self, String> {
        let mut said = "no video card".to_string();
        for (nvidia, node) in places() {
            let mut r = 0;
            // Safety: as in `Encoder::open`.
            let d = unsafe { gv_dec_open((codec == Codec::Hevc).into(), nvidia.into(), node.as_ptr(), &mut r) };
            match NonNull::new(d) {
                Some(d) => return Ok(Self { d, size }),
                None => said = why(r),
            }
        }
        Err(said)
    }

    pub fn frame(&mut self, data: &[u8]) -> Result<Option<Picture<'_>>, String> {
        let mut s = Shown { y: std::ptr::null(), uv: std::ptr::null(), y_line: 0, uv_line: 0, w: 0, h: 0 };
        // Safety: `s` is only read when it says there is a picture.
        match unsafe { gv_dec_frame(self.d.as_ptr(), data.as_ptr(), data.len(), &mut s) } {
            0 => return Ok(None),
            r if r < 0 => return Err(why(r)),
            _ => {}
        }
        let u = |v: c_int| usize::try_from(v).unwrap_or(0);
        let (w, h, a, b) = (u(s.w), u(s.h), u(s.y_line), u(s.uv_line));
        if w < self.size.0 || h < self.size.1 || w > self.size.0 + 64 || h > self.size.1 + 64 {
            return Err(format!("a picture of another size: {w}x{h}"));
        }
        let (w, h) = self.size;
        if s.y.is_null() || s.uv.is_null() || w == 0 || h == 0 || a < w || b < w.next_multiple_of(2) {
            return Err("a picture without its parts".into());
        }
        // Safety: NV12 of that size, with those lines; good until the next call, that needs
        // `&mut self` as this one.
        unsafe {
            let y = std::slice::from_raw_parts(s.y, a * (h - 1) + w);
            let uv = std::slice::from_raw_parts(s.uv, b * (h.div_ceil(2) - 1) + w);
            Ok(Some(Picture { y, uv, lines: (a, b), size: (w, h) }))
        }
    }
}

impl Drop for Decoder {
    fn drop(&mut self) {
        // Safety: opened by `open`, closed once.
        unsafe { gv_dec_close(self.d.as_ptr()) };
    }
}
