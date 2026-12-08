//! The shell's on-screen keyboard.
//!
//! The glasses have no keyboard of their own: the launcher draws one with the
//! temple buttons (`keyboard.c` upstream of us) and offers it to any process
//! through a request file:
//!
//! ```text
//! /usrdata/opt/var/kb.req   "TITLE|initial|/path/to/answer"
//! ```
//!
//! The launcher reads the file, draws the keyboard, and writes the typed text
//! (or an empty line when cancelled) into the answer file. Two things have to
//! happen around that, and both are this module's job:
//!
//! * the launcher must be free to run — it serves requests from its own loop, so
//!   `start.sh` launches the client detached instead of as a child it waits for;
//! * our display helper must let go of the OSD layers, because the keyboard is
//!   drawn on the same ones. `pause`/`resume` go through its control FIFO.

use std::io::Write;
use std::time::{Duration, Instant};

fn env(name: &str, fallback: &str) -> String {
    std::env::var(name).unwrap_or_else(|_| fallback.to_owned())
}

fn request_path() -> String {
    env("XREAL_KB_REQ", "/usrdata/opt/var/kb.req")
}

fn answer_path() -> String {
    env("XREAL_KB_ANSWER", "/tmp/xreal-tg.kb")
}

fn ctl_path() -> String {
    env("XREAL_FB_CTL", "/tmp/xreal-fb.ctl")
}

/// How long the keyboard may stay on screen before we give up waiting. The
/// launcher itself has no timeout: it waits for a decision.
const PATIENCE: Duration = Duration::from_secs(180);

/// Asks the launcher for the keyboard and returns what was typed, `None` when
/// the user cancelled or the launcher never answered.
pub fn request(title: &str, initial: &str) -> Option<String> {
    let answer = answer_path();
    let _ = std::fs::remove_file(&answer);

    helper("pause");

    let line = format!("{title}|{initial}|{answer}\n");
    let request = request_path();
    let temporary = format!("{request}.tmp");
    let written = std::fs::File::create(&temporary)
        .and_then(|mut file| file.write_all(line.as_bytes()))
        .and_then(|()| std::fs::rename(&temporary, &request));
    if written.is_err() {
        helper("resume");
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
    let _ = std::fs::remove_file(&request);

    helper("resume");
    if text.is_none() {
        eprintln!("xreal: keyboard gave no text");
    }
    text
}

/// Writes one command into the helper's control FIFO. A missing helper is not an
/// error: the frames simply keep coming.
fn helper(command: &str) {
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
    if let Ok(mut file) = file {
        let _ = file.write_all(format!("{command}\n").as_bytes());
    }
}
