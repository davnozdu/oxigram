//! Device input.
//!
//! The glasses' keys and the air-mouse do not arrive as X11/Wayland events —
//! there is no display server. `helper/xreal-fb` reads them from the launcher's
//! menu plumbing and writes one command per line into a FIFO that this thread
//! turns into Slint events:
//!
//! ```text
//! key <utf8>        type one character
//! enter | tab | esc | backspace
//! up | down | left | right
//! scroll <dx> <dy>  wheel/touch scroll, logical pixels
//! move <x> <y>      pointer move, logical pixels
//! click <x> <y>     press and release at a logical position
//! ```
//!
//! Gestures (swipes for the feed) are deliberately not here yet: they need the
//! air-mouse reports first. Everything below already speaks the FIFO format, so
//! adding them is a matter of writing lines.

use std::io::{BufRead, BufReader};
use std::path::Path;

use slint::ComponentHandle;
use slint::platform::WindowEvent;

/// Where the helper writes input commands.
pub fn path() -> String {
    std::env::var("XREAL_TG_IN").unwrap_or_else(|_| "/tmp/xreal-tg.keys".to_owned())
}

pub fn start(_app: slint::Weak<crate::AppWindow>) {
    let path = path();
    // A stale FIFO from a previous run is fine; only a missing one has to be
    // created. Anything that is not a FIFO is replaced.
    if !Path::new(&path).exists() {
        #[cfg(target_os = "linux")]
        {
            let name = std::ffi::CString::new(path.clone()).expect("path");
            unsafe {
                libc::mkfifo(name.as_ptr(), 0o600);
            }
        }
    }
    let _ = std::thread::Builder::new()
        .name("keys".into())
        .stack_size(128 * 1024)
        .spawn(move || {
            // Opening a FIFO for reading blocks until the writer appears; that
            // is exactly right — the thread then sleeps in read().
            let Ok(file) = std::fs::File::open(&path) else {
                eprintln!("xreal: cannot open input {path}");
                return;
            };
            for line in BufReader::new(file).lines() {
                let Ok(line) = line else { break };
                dispatch(&line);
            }
        });
}

fn dispatch(line: &str) {
    let line = line.trim_end_matches(['\r', '\n']);
    if line.is_empty() {
        return;
    }
    let (command, rest) = match line.split_once(' ') {
        Some((command, rest)) => (command, rest),
        None => (line, ""),
    };
    match command {
        "key" => {
            if let Some(text) = rest.chars().next() {
                let text = slint::SharedString::from(text.to_string());
                send(WindowEvent::KeyPressed { text: text.clone() });
                send(WindowEvent::KeyReleased { text });
            }
        }
        "enter" => {
            let text = slint::SharedString::from("\n");
            send(WindowEvent::KeyPressed { text: text.clone() });
            send(WindowEvent::KeyReleased { text });
        }
        "backspace" => {
            let text = slint::SharedString::from("\u{8}");
            send(WindowEvent::KeyPressed { text: text.clone() });
            send(WindowEvent::KeyReleased { text });
        }
        "tab" => {
            let text = slint::SharedString::from("\t");
            send(WindowEvent::KeyPressed { text: text.clone() });
            send(WindowEvent::KeyReleased { text });
        }
        "esc" => {
            let text = slint::SharedString::from("\u{1b}");
            send(WindowEvent::KeyPressed { text: text.clone() });
            send(WindowEvent::KeyReleased { text });
        }
        "up" | "down" | "left" | "right" => {
            // Slint's text-based key events cannot say "this is an arrow", so
            // the UI's own shortcuts are what these map onto; the list is
            // scrolled by "scroll" anyway.
            let text = slint::SharedString::from(match command {
                "up" => "\u{2191}",
                "down" => "\u{2193}",
                "left" => "\u{2190}",
                _ => "\u{2192}",
            });
            send(WindowEvent::KeyPressed { text: text.clone() });
            send(WindowEvent::KeyReleased { text });
        }
        // Asks the shell for its keyboard without a focus change: used by the
        // temple-button path and by tests.
        "kb" => {
            let initial = rest.to_owned();
            let _ = std::thread::Builder::new()
                .name("keyboard".into())
                .stack_size(64 * 1024)
                .spawn(move || {
                    if let Some(text) = super::keyboard::request("TEXT", &initial) {
                        inject_text(&text);
                    }
                });
        }
        "scroll" => {
            let mut parts = rest.split_whitespace();
            let dx: f32 = parts.next().unwrap_or("0").parse().unwrap_or(0.0);
            let dy: f32 = parts.next().unwrap_or("0").parse().unwrap_or(0.0);
            send(WindowEvent::PointerScrolled {
                position: slint::LogicalPosition::new(0.0, 0.0),
                delta_x: dx,
                delta_y: dy,
            });
        }
        "move" | "click" => {
            let mut parts = rest.split_whitespace();
            let x: f32 = parts.next().unwrap_or("0").parse().unwrap_or(0.0);
            let y: f32 = parts.next().unwrap_or("0").parse().unwrap_or(0.0);
            let position = slint::LogicalPosition::new(x, y);
            if command == "click" {
                send(WindowEvent::PointerPressed {
                    position,
                    button: slint::platform::PointerEventButton::Left,
                });
                send(WindowEvent::PointerReleased {
                    position,
                    button: slint::platform::PointerEventButton::Left,
                });
            } else {
                send(WindowEvent::PointerMoved { position });
            }
        }
        _ => {}
    }
}

/// Types text into whatever field has focus: the shell's keyboard produces a
/// finished string, and Slint turns key events into input exactly as a physical
/// keyboard would.
pub(super) fn inject_text(text: &str) {
    for character in text.chars() {
        let text = slint::SharedString::from(character.to_string());
        send(WindowEvent::KeyPressed { text: text.clone() });
        send(WindowEvent::KeyReleased { text });
    }
}

fn send(event: WindowEvent) {
    let _ = slint::invoke_from_event_loop(move || {
        if let Some(ui) = crate::ui() {
            ui.window().dispatch_event(event);
        }
    });
}
