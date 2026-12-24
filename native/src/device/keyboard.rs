//! The shared on-screen keyboard.
//!
//! The glasses have no keyboard at all, and the one everybody uses lives in the
//! `xreal-kbd` submodule: `kbd.c` is compiled straight into `helper/xreal-fb`,
//! the program that already owns the OSD layer and `/dev/input/event0` (temple
//! buttons and AirMouse). This module is the client's end of that:
//!
//! ```text
//! /tmp/xreal-fb.ctl     "keyboard TITLE"   -> the helper draws it
//! /tmp/xreal-tg.kb      one line           <- the text, or empty when cancelled
//! ```
//!
//! The helper blocks inside `kbd_run_ex` until the user confirms or cancels, so
//! the answer is polled here with a generous deadline rather than waited on.

use std::io::Write;
use std::time::{Duration, Instant};

fn env(name: &str, fallback: &str) -> String {
    std::env::var(name).unwrap_or_else(|_| fallback.to_owned())
}

fn answer_path() -> String {
    env("XREAL_KB_ANSWER", "/tmp/xreal-tg.kb")
}

fn ctl_path() -> String {
    env("XREAL_FB_CTL", "/tmp/xreal-fb.ctl")
}

/// How long the keyboard may stay on screen before we give up. The keyboard
/// itself has no timeout: it waits for a button.
const PATIENCE: Duration = Duration::from_secs(30 * 60);

/// Brings the keyboard up and returns what was typed. `None` when the user
/// cancelled, or when the helper is not running.
pub fn request(title: &str) -> Option<String> {
    let answer = answer_path();
    let _ = std::fs::remove_file(&answer);
    if !helper(&format!("keyboard {title}")) {
        eprintln!("xreal: no display helper, keyboard unavailable");
        return None;
    }

    let started = Instant::now();
    let mut text = None;
    while started.elapsed() < PATIENCE {
        if let Ok(raw) = std::fs::read_to_string(&answer) {
            let trimmed = raw.trim_end_matches(['\n', '\r']);
            text = (!trimmed.is_empty()).then(|| trimmed.to_owned());
            break;
        }
        std::thread::sleep(Duration::from_millis(120));
    }
    let _ = std::fs::remove_file(&answer);
    text
}

/// Writes one command into the helper's control FIFO; false when it is not
/// there. O_NONBLOCK matters: opening a FIFO for writing blocks while nobody
/// reads, and a dead helper must not hang the caller.
pub(super) fn send_ctl(command: &str) -> bool {
    let path = ctl_path();
    #[cfg(target_os = "linux")]
    let file = {
        use std::os::unix::fs::OpenOptionsExt;
        std::fs::OpenOptions::new()
            .write(true)
            .custom_flags(libc::O_NONBLOCK)
            .open(&path)
    };
    #[cfg(not(target_os = "linux"))]
    let file = std::fs::OpenOptions::new().write(true).open(&path);
    match file {
        Ok(mut file) => file.write_all(format!("{command}\n").as_bytes()).is_ok(),
        Err(_) => false,
    }
}

fn helper(command: &str) -> bool {
    send_ctl(command)
}
