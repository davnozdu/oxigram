//! Handing frames to `helper/xreal-fb`.
//!
//! The helper is a separate process on purpose: it is the only thing that talks
//! to the vendor display stack (`libdisplayservice`, the OSD video layer), and
//! keeping that in C — where the ABI was reverse-engineered once — lets the Rust
//! side be a plain static musl binary with no `dlopen` at all.
//!
//! The file is a tiny ring of one frame:
//!
//! ```text
//! 0  u32 magic "XTG1"
//! 4  u32 seq      odd while a frame is being written, even when complete
//! 8  u32 w, h     picture size in pixels (physical, already 2x)
//! 16 u32 stride   pixels per row
//! 20 u32 x, y     where the picture goes on the panel
//! 28 u32 panel_w, panel_h
//! 36 u32 reserved[7]  (64-byte header)
//! 64 RGB565 pixels, row-major, stride * h
//! ```
//!
//! The helper reads the header, and when `seq` is even and new it copies the
//! rows into the OSD buffer at (x, y). A torn frame is never shown: the odd
//! sequence marks "being written".

use std::cell::RefCell;
use std::fs::{File, OpenOptions};
use std::io;
use std::os::unix::fs::FileExt;

use slint::platform::software_renderer::Rgb565Pixel;

use super::{PANEL_H, PANEL_W};

pub const MAGIC: u32 = 0x3157_5447; // "GTW1" little-endian; see helper/xreal-fb.c
const HEADER: u64 = 64;

struct Sink {
    file: File,
    seq: u32,
    w: u32,
    h: u32,
    x: u32,
    y: u32,
    scale: f32,
}

thread_local! {
    static SINK: RefCell<Option<Sink>> = const { RefCell::new(None) };
}

/// Path of the frame file. `XREAL_TG_FB` overrides it (tests, a second build).
pub fn path() -> String {
    std::env::var("XREAL_TG_FB").unwrap_or_else(|_| "/tmp/xreal-tg.fb".to_owned())
}

/// Creates (or recreates) the frame file for a picture of `w` x `h` physical
/// pixels placed at `origin`.
pub fn init(w: u32, h: u32, origin: (u32, u32), scale: f32) {
    let path = path();
    let file = match OpenOptions::new()
        .create(true)
        .read(true)
        .write(true)
        .truncate(true)
        .open(&path)
    {
        Ok(file) => file,
        Err(error) => {
            eprintln!("xreal: cannot open {path}: {error}");
            return;
        }
    };
    if let Err(error) = file.set_len(HEADER + u64::from(w) * u64::from(h) * 2) {
        eprintln!("xreal: cannot size {path}: {error}");
        return;
    }
    let sink = Sink { file, seq: 0, w, h, x: origin.0, y: origin.1, scale };
    // An even sequence with the right geometry is what the helper needs to know
    // that a picture exists at all.
    let _ = write_header(&sink, 0);
    SINK.with(|s| *s.borrow_mut() = Some(sink));
}

fn header(sink: &Sink, seq: u32) -> [u8; HEADER as usize] {
    let mut header = [0u8; HEADER as usize];
    let fields = [
        MAGIC,
        seq,
        sink.w,
        sink.h,
        sink.w, // stride
        sink.x,
        sink.y,
        PANEL_W,
        PANEL_H,
        // reserved[0]: the helper converts its ring position from physical pixels
        // to the logical ones the pointer events are in.
        (sink.scale * 1000.0) as u32,
    ];
    for (index, value) in fields.iter().enumerate() {
        header[index * 4..index * 4 + 4].copy_from_slice(&value.to_le_bytes());
    }
    header
}

fn write_header(sink: &Sink, seq: u32) -> io::Result<()> {
    sink.file.write_all_at(&header(sink, seq), 0)
}

/// Publishes a finished frame. `w`/`h` are the physical size Slint rendered.
pub fn publish(buffer: &[Rgb565Pixel], w: u32, h: u32) {
    let current = SINK.with(|s| {
        let guard = s.borrow();
        guard.as_ref().map(|sink| (sink.w, sink.h, sink.x, sink.y, sink.scale))
    });
    let Some((cur_w, cur_h, x, y, scale)) = current else { return };
    if cur_w != w || cur_h != h {
        // The window was resized behind our back: re-create the file rather than
        // write rows the helper would place wrongly.
        init(w, h, (x, y), scale);
        return;
    }
    SINK.with(|s| {
        let mut guard = s.borrow_mut();
        let Some(sink) = guard.as_mut() else { return };
        let pixels = unsafe {
            // Rgb565Pixel is a wrapper around one u16 and is only ever read as
            // bytes here; the length is exact and the buffer outlives the call.
            std::slice::from_raw_parts(buffer.as_ptr().cast::<u8>(), buffer.len() * 2)
        };
        let bytes = (w as u64) * (h as u64) * 2;
        if pixels.len() as u64 != bytes {
            return;
        }
        // Odd: being written. Even: complete and safe to show.
        sink.seq = sink.seq.wrapping_add(1) | 1;
        if write_header(sink, sink.seq).is_err() {
            return;
        }
        if sink.file.write_all_at(pixels, HEADER).is_err() {
            return;
        }
        sink.seq = sink.seq.wrapping_add(1) & !1;
        let _ = write_header(sink, sink.seq);
    });
}
