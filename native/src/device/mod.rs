//! The XREAL One Pro backend.
//!
//! There is no display server and no GPU on the glasses: the panel belongs to
//! `media_service` and the only way to draw on it is the OSD video layer of the
//! vendor stack. So this module replaces winit with a hand-written platform:
//!
//! * Slint still runs its software renderer, into an RGB565 buffer of our own;
//! * every repaint is published to `helper/xreal-fb` through a small file in
//!   `/tmp` (see `screen`), and that helper blits it into the OSD layer;
//! * the device's keys and the later gestures arrive through a FIFO and are
//!   turned into Slint events (see `input`).
//!
//! Why 2x: the panel is 1080 pixels tall but fills the field of view, so a
//! glyph rasterised at 15 px is unreadable and its thin strokes fringe into
//! colour ("радуга"). Scaling the finished picture up would only blur it, so
//! the whole layout is laid out at 2x: Slint's scale factor is 2 and the
//! glyphs are rasterised at 30 px. `Mode` then decides how much of the panel
//! the 2x picture covers.

mod input;
mod keyboard;
pub(crate) mod nav;
mod screen;
mod stream;

use std::cell::RefCell;
use std::path::Path;
use std::rc::Rc;
use std::sync::mpsc::{Receiver, Sender, TryRecvError};
use std::time::{Duration, Instant};

use slint::platform::software_renderer::{MinimalSoftwareWindow, RepaintBufferType, Rgb565Pixel};
use slint::platform::{Platform, PlatformError, WindowAdapter, WindowEvent};
use slint::{ComponentHandle, LogicalSize, WindowSize};

use crate::AppWindow;

/// The panel, per eye.
pub const PANEL_W: u32 = 1920;
pub const PANEL_H: u32 = 1080;

/// Everything is drawn at 2x (see the module comment).
const SCALE: f32 = 2.0;

/// Repaint rate cap; the software renderer only draws what is dirty, so this is
/// a poll rate rather than a frame rate.
const FRAME: Duration = Duration::from_millis(16);

/// The longest sleep with nothing on screen moving.
const IDLE: Duration = Duration::from_millis(250);

thread_local! {
    static WINDOW: RefCell<Option<Rc<MinimalSoftwareWindow>>> = const { RefCell::new(None) };
    static RECEIVER: RefCell<Option<Receiver<Job>>> = const { RefCell::new(None) };
}

type Job = Box<dyn FnOnce() + Send>;

/// How much of the panel the interface covers.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Mode {
    /// The default: a third of the panel around the centre of the view, so a line
    /// is read without moving the eyes to the blurred edges of the lens.
    Medium,
    /// Smaller still, for those who want it like a phone in the hand.
    Compact,
    /// Most of the panel (1600x960), single pane.
    Glasses,
    /// The whole panel: chat list and conversation side by side.
    Full,
    /// A phone-width column in the middle.
    Column,
    /// A smaller window still, out of the way of whatever else is on screen.
    Small,
}

impl Mode {
    /// Logical (layout) size. Physical = logical * 2.
    fn logical(self) -> (u32, u32) {
        match self {
            Mode::Medium => (560, 420),
            Mode::Compact => (480, 360),
            Mode::Glasses => (800, 480),
            Mode::Full => (PANEL_W / 2, PANEL_H / 2),
            Mode::Column => (720, 540),
            Mode::Small => (640, 405),
        }
    }

    /// The next size offered by the side menu.
    fn next(self) -> Self {
        match self {
            Mode::Compact => Mode::Medium,
            Mode::Medium => Mode::Glasses,
            _ => Mode::Compact,
        }
    }

    /// The name of the size in the side menu.
    fn label(self) -> &'static str {
        match self {
            Mode::Compact => "маленькое",
            Mode::Medium => "среднее",
            Mode::Glasses => "большое",
            _ => "особое",
        }
    }

    fn from_name(name: &str) -> Option<Self> {
        match name {
            "medium" => Some(Mode::Medium),
            "compact" => Some(Mode::Compact),
            "glasses" | "очки" => Some(Mode::Glasses),
            "full" | "полный" => Some(Mode::Full),
            "small" | "маленькое" => Some(Mode::Small),
            "column" | "колонка" => Some(Mode::Column),
            _ => None,
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            Mode::Medium => "medium",
            Mode::Compact => "compact",
            Mode::Glasses => "glasses",
            Mode::Full => "full",
            Mode::Column => "column",
            Mode::Small => "small",
        }
    }
}

/// `XREAL_TG_MODE=medium|compact|glasses|column|full|small` forces a layout;
/// otherwise the size picked in the side menu, `medium` until one is picked.
fn mode() -> Mode {
    let forced = std::env::var("XREAL_TG_MODE").ok().and_then(|name| Mode::from_name(&name));
    forced.unwrap_or_else(|| selected(Some(&crate::settings::Settings::load().device_window)))
}

thread_local! {
    static MODE: std::cell::Cell<Mode> = const { std::cell::Cell::new(Mode::Medium) };
}

/// The most room a channel picture gets, in logical pixels: the window without
/// the margins, the chat header, the hint bar and a few lines of its text.
pub fn picture_box() -> (f32, f32) {
    let (w, h) = MODE.with(|m| m.get()).logical();
    (w as f32 - 40.0, h as f32 - 170.0)
}

/// "Размер окна" in the side menu: applied at once and remembered.
pub fn cycle_window(ui: &AppWindow) {
    let next = MODE.with(|m| m.get()).next();
    crate::with_app(|app| {
        app.settings.device_window = next.name().to_owned();
        app.settings.save();
    });
    apply_mode(ui, next);
}

/// Resizes the window to the mode; the picture is always centred on the panel.
fn apply_mode(ui: &AppWindow, mode: Mode) -> (f32, u32, u32) {
    MODE.with(|m| m.set(mode));
    // Full covers the panel, so its logical size follows from the scale; the
    // other modes keep their fixed 2x layout and ignore the zoom.
    let (scale, w, h) = match mode {
        Mode::Full => {
            let scale = SCALE * zoom();
            (scale, (PANEL_W as f32 / scale) as u32, (PANEL_H as f32 / scale) as u32)
        }
        _ => {
            let (w, h) = mode.logical();
            (SCALE, w, h)
        }
    };
    if let Some(window) = WINDOW.with(|w| w.borrow().clone()) {
        // The scale factor is what makes the glyphs 2x; it has to be set before
        // the size, because the size is converted to physical pixels with it.
        window
            .window()
            .dispatch_event(WindowEvent::ScaleFactorChanged { scale_factor: scale });
        window.set_size(WindowSize::Logical(LogicalSize::new(w as f32, h as f32)));
    }
    ui.global::<crate::Theme>().set_picture_height(picture_box().1);
    ui.set_window_size_label(mode.label().into());
    // One pane at a time everywhere but on the whole panel.
    ui.set_narrow(mode != Mode::Full);
    repaint_all();
    (scale, (w as f32 * scale) as u32, (h as f32 * scale) as u32)
}

/// Extra text scale on top of the 2x layout: `XREAL_TG_TEXT`, default 1.15.
pub fn text_boost() -> f32 {
    std::env::var("XREAL_TG_TEXT")
        .ok()
        .and_then(|value| value.trim().parse::<f32>().ok())
        .filter(|value| (0.5..=3.0).contains(value))
        .unwrap_or(1.15)
}

/// `XREAL_TG_ZOOM` enlarges everything on the full panel: the layout is divided
/// by it while the scale factor grows to match, so the same widgets end up with
/// more pixels and the text reads from further away. 1.0 keeps the phone layout.
pub fn zoom() -> f32 {
    std::env::var("XREAL_TG_ZOOM")
        .ok()
        .and_then(|value| value.trim().parse::<f32>().ok())
        .filter(|value| (1.0..=2.0).contains(value))
        .unwrap_or(1.0)
}

/// Hands a local video/media file off to `helper/xreal-fb` -> `xreal_miniplay`.
pub fn play_media(path: &Path) -> bool {
    keyboard::send_ctl(&format!("play {}", path.display()))
}

/// Streams a Telegram video/GIF/round note directly into `xreal_miniplay`
/// over local HTTP Range without downloading the whole file first.
pub fn stream_video(peer_id: i64, message_id: i32) {
    stream::start_video(peer_id, message_id);
}

fn selected(name: Option<&str>) -> Mode {
    name.and_then(Mode::from_name).unwrap_or(Mode::Medium)
}

struct Device {
    /// The window is created once, in `install`, and handed to Slint.
    window: Rc<MinimalSoftwareWindow>,
    sender: Sender<Job>,
}

impl Platform for Device {
    fn create_window_adapter(&self) -> Result<Rc<dyn WindowAdapter>, PlatformError> {
        Ok(self.window.clone())
    }

    fn new_event_loop_proxy(&self) -> Option<Box<dyn slint::platform::EventLoopProxy>> {
        Some(Box::new(Proxy { sender: self.sender.clone() }))
    }

    fn run_event_loop(&self) -> Result<(), PlatformError> {
        run()
    }
}

thread_local! {
    static REPAINT: std::cell::Cell<bool> = const { std::cell::Cell::new(true) };
    static QUIT: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    static BUFFER: RefCell<Vec<Rgb565Pixel>> = const { RefCell::new(Vec::new()) };
}

struct Proxy {
    sender: Sender<Job>,
}

impl slint::platform::EventLoopProxy for Proxy {
    fn quit_event_loop(&self) -> Result<(), slint::EventLoopError> {
        QUIT.with(|q| q.set(true));
        let _ = self.sender.send(Box::new(|| {}));
        Ok(())
    }

    fn invoke_from_event_loop(&self, event: Job) -> Result<(), slint::EventLoopError> {
        let _ = self.sender.send(event);
        Ok(())
    }
}

/// Installs the platform. Must run before the first window is created.
pub fn install() {
    let (sender, receiver) = std::sync::mpsc::channel();
    let window = MinimalSoftwareWindow::new(RepaintBufferType::ReusedBuffer);
    WINDOW.with(|w| *w.borrow_mut() = Some(window.clone()));
    RECEIVER.with(|r| *r.borrow_mut() = Some(receiver));
    slint::platform::set_platform(Box::new(Device { window, sender }))
        .expect("device platform");
}

/// Applies the layout to the window that was just created and starts the input
/// reader. Called from `main` after `AppWindow::new`.
pub fn attach(ui: &AppWindow) {
    let mode = mode();
    let (scale, w, h) = apply_mode(ui, mode);
    screen::init(w, h, scale);
    input::start(ui.as_weak());
    // The keyboard is a request, not a focus effect: it draws into the OSD layer
    // and grabs event0, so a field that merely takes focus must not summon it.
    // It comes up on a double tap of the right temple button (`input`, "kb"),
    // which the helper watches for, and it is gone as soon as it is confirmed.
    ui.global::<crate::DeviceKeyboard>().on_want(|| {});
    // One pane at a time in glasses/column/small mode; enable glasses UI & remote hints.
    ui.set_device_mode(true);
    ui.global::<crate::Theme>().set_device(true);
    ui.set_focus_zone(nav::ZONE_CHATS);
    ui.set_focus_top_idx(0);
    ui.set_focus_chat_idx(0);
    ui.set_focus_msg_idx(-1);
    nav::update_hint(ui);
    eprintln!("xreal: mode {} - {w}x{h} physical, scale {scale}", mode.name());
}

fn run() -> Result<(), PlatformError> {
    let receiver = RECEIVER.with(|r| r.borrow_mut().take());
    let Some(receiver) = receiver else {
        return Err(PlatformError::Other("no event loop receiver".into()));
    };
    loop {
        let started = Instant::now();
        // Jobs posted from other threads (downloads, input) run here, on the
        // UI thread, before anything is drawn.
        loop {
            match receiver.try_recv() {
                Ok(job) => job(),
                Err(TryRecvError::Empty) => break,
                Err(TryRecvError::Disconnected) => return Ok(()),
            }
        }
        slint::platform::update_timers_and_animations();
        while let Ok(job) = receiver.try_recv() {
            job();
        }
        if QUIT.with(|q| q.get()) {
            return Ok(());
        }

        // The hint follows whatever changed: keys, downloads, the player.
        if let Some(ui) = crate::ui() {
            nav::update_hint(&ui);
        }
        let mut animating = false;
        if let Some(window) = WINDOW.with(|w| w.borrow().clone()) {
            draw(&window);
            animating = window.has_active_animations();
        }

        // Frame pace while something moves; otherwise sleep until the next Slint
        // timer. Jobs (network, keys) wake the channel at once either way.
        let next = if animating {
            FRAME
        } else {
            slint::platform::duration_until_next_timer_update().unwrap_or(IDLE).clamp(FRAME, IDLE)
        };
        let wait = next.saturating_sub(started.elapsed());
        match receiver.recv_timeout(wait) {
            Ok(job) => job(),
            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {}
            Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => return Ok(()),
        }
    }
}

/// The next frame is drawn whole: the screen changes completely anyway, and
/// nothing of the previous one can stay behind.
pub fn repaint_all() {
    REPAINT.with(|r| r.set(true));
}

/// Renders whatever is dirty into the persistent buffer and publishes it.
fn draw(window: &MinimalSoftwareWindow) -> bool {
    let size = window.size();
    let (w, h) = (size.width, size.height);
    if w == 0 || h == 0 {
        return false;
    }
    BUFFER.with(|buffer| {
        let mut buffer = buffer.borrow_mut();
        let need = (w * h) as usize;
        if buffer.len() != need {
            buffer.resize(need, Rgb565Pixel(0));
        }
        let full = REPAINT.with(|r| r.replace(false));
        if full {
            window.request_redraw();
        }
        let mut rows = (0, h);
        let redrawn = window.draw_if_needed(|renderer| {
            if full {
                renderer.set_repaint_buffer_type(RepaintBufferType::NewBuffer);
            }
            let region = renderer.render(&mut buffer, w as usize);
            if !full {
                let top = region.bounding_box_origin().y.max(0) as u32;
                rows = (top.min(h), (top + region.bounding_box_size().height).min(h));
            }
            if full {
                renderer.set_repaint_buffer_type(RepaintBufferType::ReusedBuffer);
            }
        });
        if redrawn {
            screen::publish(&buffer, w, h, rows);
        }
        redrawn
    })
}
