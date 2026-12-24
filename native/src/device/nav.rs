//! Remote control (D-pad + OK + Back + Menu) navigation for XREAL One Pro.
//!
//! Screens and what the keys do:
//!   - Chat list, 3 vertical zones (`focus_zone`): top bar (menu, search),
//!     folder tabs, chats. OK / right opens a chat, left opens the side menu,
//!     Next switches the folder, Back clears a search, then quits on a second
//!     press.
//!   - Open chat: up / down read. A post taller than the screen is scrolled
//!     through first, and only then the focus moves to the next one. OK opens
//!     the photo or plays the video / voice of the post (plain text: reads on),
//!     right writes a message (in a channel: next unread chat), Next goes to
//!     the next unread chat, left / Back returns to the list, long OK opens the
//!     message menu.
//!   - Photo viewer: left / right (or up / down) page, OK plays a video or
//!     closes, Back closes.
//!
//! Where the keys come from — the remote or the temple buttons — is the
//! helper's business (`helper/xreal-fb.c`).

use std::cell::Cell;
use std::time::{Duration, Instant};

use slint::{ComponentHandle, Model, SharedString};

use crate::{AppWindow, Player};

pub const ZONE_TOP: i32 = 0;
pub const ZONE_FOLDERS: i32 = 1;
pub const ZONE_CHATS: i32 = 2;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Action {
    Up,
    Down,
    Left,
    Right,
    Ok,
    OkLong,
    Back,
    Menu,
    /// Next unread chat (in the list: next folder).
    Next,
}

impl Action {
    pub fn parse(s: &str) -> Option<Self> {
        match s.trim() {
            "up" => Some(Self::Up),
            "down" => Some(Self::Down),
            "left" => Some(Self::Left),
            "right" => Some(Self::Right),
            "ok" => Some(Self::Ok),
            "ok_long" => Some(Self::OkLong),
            "back" => Some(Self::Back),
            "menu" => Some(Self::Menu),
            "next" => Some(Self::Next),
            _ => None,
        }
    }
}

thread_local! {
    /// The remote has been used: from here on the list's focus sticks to a chat.
    static TOUCHED: Cell<bool> = const { Cell::new(false) };
    /// The user moved inside the open chat, so a reload must keep their place.
    static READING: Cell<i32> = const { Cell::new(-1) };
    /// When Back last asked "press again to quit".
    static QUIT_ASKED: Cell<Option<Instant>> = const { Cell::new(None) };
}

/// How long the second Back press may take.
const QUIT_WINDOW: Duration = Duration::from_millis(2500);

/// Where the focused row belongs after the chat list changed.
fn refocused(before: &[i64], after: &[i64], focus: i32, touched: bool) -> i32 {
    if after.is_empty() {
        return 0;
    }
    let last = after.len() as i32 - 1;
    if !touched {
        return 0;
    }
    let peer = usize::try_from(focus).ok().and_then(|i| before.get(i));
    peer.and_then(|peer| after.iter().position(|id| id == peer))
        .map_or(focus.clamp(0, last), |i| i as i32)
}

/// The chat list was rebuilt (a new message moves its chat to the top).
pub fn dialogs_changed(ui: &AppWindow, before: &[i64], after: &[i64]) {
    let focus = ui.get_focus_chat_idx();
    let next = refocused(before, after, focus, TOUCHED.with(Cell::get));
    if next != focus {
        ui.set_focus_chat_idx(next);
        ui.invoke_scroll_dialog_into_view(next);
    }
}

/// The open chat was reloaded. True when the user was already reading and the
/// place was kept, so the caller must not scroll.
pub fn keep_reading(ui: &AppWindow, find: impl Fn(i32) -> Option<usize>) -> bool {
    let id = READING.with(Cell::get);
    if id >= 0
        && let Some(index) = find(id)
    {
        ui.set_focus_msg_idx(index as i32);
        ui.invoke_focus_message_row(index as i32, id);
        return true;
    }
    ui.set_focus_msg_idx(-1);
    false
}

/// Older messages were put above the loaded ones.
pub fn rows_prepended(ui: &AppWindow, count: i32) {
    let focus = ui.get_focus_msg_idx();
    if focus >= 0 {
        ui.set_focus_msg_idx(focus + count);
    }
}

/// Messages were deleted from the open chat.
pub fn rows_removed(ui: &AppWindow, find: impl Fn(i32) -> Option<usize>) {
    let id = READING.with(Cell::get);
    let index = if id >= 0 { find(id).map_or(-1, |i| i as i32) } else { -1 };
    ui.set_focus_msg_idx(index);
}

/// The chat opened at its first unread message, or a page of newer ones came.
pub fn focus_at(ui: &AppWindow, index: i32, id: i32) {
    ui.set_focus_msg_idx(index);
    READING.with(|r| r.set(id));
}

/// Dispatches a remote navigation action on the UI thread.
pub fn handle(action: Action) {
    let Some(ui) = crate::ui() else { return };
    TOUCHED.with(|t| t.set(true));

    // 1. Overlays with highest priority first.
    if ui.get_confirm_open() {
        handle_confirm(&ui, action);
        update_hint(&ui);
        return;
    }
    if ui.get_viewer_open() {
        handle_viewer(&ui, action);
        update_hint(&ui);
        return;
    }
    if ui.get_menu_open() {
        handle_menu(&ui, action);
        update_hint(&ui);
        return;
    }
    if ui.get_drawer_open() {
        handle_drawer(&ui, action);
        update_hint(&ui);
        return;
    }
    if ui.get_settings_open()
        || ui.get_contacts_open()
        || ui.get_info_open()
        || ui.get_forward_open()
        || ui.get_proxy_open()
        || ui.get_saver_open()
    {
        if matches!(action, Action::Back | Action::Left) {
            ui.set_saver_open(false);
            ui.set_settings_open(false);
            ui.set_contacts_open(false);
            ui.set_info_open(false);
            ui.set_forward_open(false);
            ui.set_proxy_open(false);
        }
        update_hint(&ui);
        return;
    }

    // 2. Login / sign-in stages.
    let stage = ui.get_stage();
    if stage != "ready" {
        handle_login(&ui, stage.as_str(), action);
        update_hint(&ui);
        return;
    }

    // 3. Ready state: either open chat or chat list.
    if ui.get_chat_open() {
        handle_chat(&ui, action);
    } else {
        handle_dialogs(&ui, action);
    }
    update_hint(&ui);
}

/// Refreshes the bottom remote-control hint bar for the current screen & zone.
pub fn update_hint(ui: &AppWindow) {
    let text = if ui.get_confirm_open() {
        "OK Подтвердить  •  Назад Отмена"
    } else if ui.get_viewer_open() {
        if crate::pictures::viewer_video().is_some() {
            "OK Смотреть видео  •  ◄► Листать  •  Назад Закрыть"
        } else {
            "◄► Листать  •  OK / Назад Закрыть"
        }
    } else if ui.get_menu_open() {
        "▲▼ Выбор  •  OK Применить  •  Назад Закрыть"
    } else if ui.get_drawer_open() {
        "▲▼ Выбор  •  OK Открыть  •  Назад Закрыть"
    } else if ui.get_stage() != "ready" {
        match ui.get_stage().as_str() {
            "phone" => "OK Ввести номер  •  ► Вход по QR  •  Назад Выход",
            "code" => "OK Ввести код  •  ► Вход по QR  •  Назад Другой номер",
            "password" => "OK Ввести пароль  •  Назад Другой номер",
            "qr" => "Отсканируйте код телефоном  •  Назад Вход по номеру",
            _ => "Назад Выход",
        }
    } else if ui.get_chat_open() {
        if ui.global::<Player>().get_state() == 2 {
            "▲▼ Читать  •  ◄► Перемотка  •  OK Пауза  •  Назад К чатам"
        } else if ui.get_chat_can_post() {
            "▲▼ Читать  •  OK Открыть  •  ► Написать  •  Назад К чатам"
        } else {
            "▲▼ Читать  •  OK Фото, видео  •  ► Дальше  •  Назад К чатам"
        }
    } else {
        match ui.get_focus_zone() {
            ZONE_TOP if ui.get_focus_top_idx() == 0 => "OK Меню  •  ► Поиск  •  ▼ К чатам",
            ZONE_TOP => "OK Найти чат  •  ◄ Меню  •  ▼ К чатам",
            ZONE_FOLDERS => "◄► Папка  •  ▲ Поиск  •  ▼ К чатам",
            _ if !ui.get_device_filter().is_empty() => "▲▼ Чаты  •  OK Открыть  •  Назад Сбросить поиск",
            _ => "▲▼ Чаты  •  OK Открыть  •  ◄ Меню  •  Назад Выход",
        }
    };
    if ui.get_device_hint() != text {
        ui.set_device_hint(SharedString::from(text));
    }
}

fn handle_confirm(ui: &AppWindow, action: Action) {
    match action {
        Action::Ok => ui.invoke_confirm_done(true),
        Action::Back | Action::Left => ui.invoke_confirm_done(false),
        _ => {}
    }
}

fn handle_viewer(ui: &AppWindow, action: Action) {
    match action {
        Action::Left | Action::Up => ui.invoke_viewer_prev(),
        Action::Right | Action::Down | Action::Next => ui.invoke_viewer_next(),
        Action::Ok => match crate::pictures::viewer_video() {
            Some(id) => crate::pictures::open_item(id),
            None => ui.invoke_viewer_close(),
        },
        Action::Back => ui.invoke_viewer_close(),
        _ => {}
    }
}

fn handle_menu(ui: &AppWindow, action: Action) {
    let items = ui.get_menu_items();
    let count = items.row_count() as i32;
    if count <= 0 {
        ui.set_menu_open(false);
        return;
    }
    let step = |start: i32, dir: i32| -> i32 {
        let mut i = start;
        loop {
            let next = i + dir;
            if next < 0 || next >= count {
                return start;
            }
            i = next;
            if items.row_data(i as usize).is_some_and(|e| e.id != "-") {
                return i;
            }
        }
    };
    let cur = ui.get_focus_menu_idx().clamp(0, count - 1);
    match action {
        Action::Up => ui.set_focus_menu_idx(step(cur, -1)),
        Action::Down => ui.set_focus_menu_idx(step(cur, 1)),
        Action::Ok => {
            if let Some(entry) = items.row_data(cur as usize) {
                if entry.id != "-" {
                    let id = entry.id;
                    ui.set_menu_open(false);
                    ui.invoke_menu_pick(id);
                }
            }
        }
        Action::Back | Action::Left | Action::Menu => {
            ui.set_menu_open(false);
        }
        _ => {}
    }
}

fn handle_drawer(ui: &AppWindow, action: Action) {
    // The device's DrawerItem rows in app.slint, top to bottom:
    // 0 Saved Messages, 1 Archive, 2 Refresh chats, 3 Text size,
    // 4 window size, 5 Quit.
    const ITEMS: i32 = 6;
    let cur = ui.get_focus_drawer_idx().clamp(0, ITEMS - 1);
    match action {
        Action::Up => ui.set_focus_drawer_idx((cur - 1).max(0)),
        Action::Down => ui.set_focus_drawer_idx((cur + 1).min(ITEMS - 1)),
        // Stays open: the size is judged by looking at it.
        Action::Ok if cur == 3 => ui.invoke_cycle_text_size(),
        Action::Ok if cur == 4 => super::cycle_window(ui),
        Action::Ok => {
            ui.set_drawer_open(false);
            match cur {
                0 => ui.invoke_open_saved(),
                1 => {
                    ui.invoke_toggle_archive();
                    ui.set_focus_zone(ZONE_CHATS);
                    ui.set_focus_chat_idx(0);
                }
                2 => ui.invoke_reload_dialogs(),
                _ => {
                    let _ = slint::quit_event_loop();
                }
            }
        }
        Action::Back | Action::Right | Action::Left | Action::Menu => ui.set_drawer_open(false),
        Action::OkLong | Action::Next => {}
    }
}

fn handle_login(ui: &AppWindow, stage: &str, action: Action) {
    match action {
        Action::Ok => match stage {
            "phone" => ask_keyboard("PHONE", |text| {
                if let Some(ui) = crate::ui() {
                    ui.invoke_request_code(SharedString::from(text));
                }
            }),
            "code" => ask_keyboard("CODE", |text| {
                if let Some(ui) = crate::ui() {
                    ui.invoke_submit_code(SharedString::from(text));
                }
            }),
            "password" => ask_keyboard("PASSWORD", |text| {
                if let Some(ui) = crate::ui() {
                    ui.invoke_submit_password(SharedString::from(text));
                }
            }),
            _ => {}
        },
        Action::Right => {
            if stage == "phone" || stage == "code" {
                ui.invoke_qr_start();
            }
        }
        Action::Back => {
            if stage == "code" || stage == "password" || stage == "qr" {
                ui.invoke_back_to_phone();
            } else {
                let _ = slint::quit_event_loop();
            }
        }
        _ => {}
    }
}

fn has_folders(ui: &AppWindow) -> bool {
    ui.get_folder_tabs().row_count() > 1 && !ui.get_show_archive()
}

fn handle_dialogs(ui: &AppWindow, action: Action) {
    let zone = ui.get_focus_zone();
    match zone {
        ZONE_TOP => handle_top_bar(ui, action),
        ZONE_FOLDERS => handle_folders(ui, action),
        _ => handle_chat_list(ui, action),
    }
}

fn handle_top_bar(ui: &AppWindow, action: Action) {
    let top_idx = ui.get_focus_top_idx().clamp(0, 1);
    match action {
        Action::Left => ui.set_focus_top_idx(0),
        Action::Right => ui.set_focus_top_idx(1),
        Action::Down => {
            if has_folders(ui) {
                ui.set_focus_zone(ZONE_FOLDERS);
            } else {
                ui.set_focus_zone(ZONE_CHATS);
                ui.set_focus_chat_idx(0);
                ui.invoke_scroll_dialog_into_view(0);
            }
        }
        Action::Ok => {
            if top_idx == 0 {
                if ui.get_show_archive() {
                    ui.invoke_toggle_archive();
                    ui.set_focus_zone(ZONE_CHATS);
                    ui.set_focus_chat_idx(0);
                } else {
                    ui.set_focus_drawer_idx(0);
                    ui.set_drawer_open(true);
                }
            } else {
                ask_keyboard("SEARCH", |text| {
                    if let Some(ui) = crate::ui() {
                        set_filter(&ui, &text);
                    }
                });
            }
        }
        Action::Menu => {
            ui.set_focus_drawer_idx(0);
            ui.set_drawer_open(true);
        }
        Action::Back => {
            ui.set_focus_zone(ZONE_CHATS);
        }
        _ => {}
    }
}

/// Shows only the chats whose name holds `text`; empty shows all again.
fn set_filter(ui: &AppWindow, text: &str) {
    ui.set_device_filter(SharedString::from(text));
    ui.invoke_filter_dialogs(SharedString::from(text));
    ui.set_focus_zone(ZONE_CHATS);
    ui.set_focus_chat_idx(0);
    ui.invoke_scroll_dialogs_top();
    update_hint(ui);
}

fn handle_folders(ui: &AppWindow, action: Action) {
    if !has_folders(ui) {
        ui.set_focus_zone(ZONE_CHATS);
        handle_chat_list(ui, action);
        return;
    }
    match action {
        Action::Up => {
            ui.set_focus_zone(ZONE_TOP);
            ui.set_focus_top_idx(0);
        }
        Action::Down => {
            ui.set_focus_zone(ZONE_CHATS);
            ui.set_focus_chat_idx(0);
            ui.invoke_scroll_dialog_into_view(0);
        }
        Action::Left => {
            cycle_folder(ui, -1);
        }
        Action::Ok | Action::Right | Action::Next => {
            cycle_folder(ui, 1);
        }
        Action::Menu => {
            ui.set_focus_drawer_idx(0);
            ui.set_drawer_open(true);
        }
        Action::Back => {
            ui.set_focus_zone(ZONE_CHATS);
        }
        _ => {}
    }
}

fn handle_chat_list(ui: &AppWindow, action: Action) {
    let dialogs = ui.get_dialogs();
    let count = dialogs.row_count() as i32;
    let cur = if count > 0 {
        ui.get_focus_chat_idx().clamp(0, count - 1)
    } else {
        0
    };

    match action {
        Action::Up => {
            if cur > 0 {
                let next = cur - 1;
                ui.set_focus_chat_idx(next);
                ui.invoke_scroll_dialog_into_view(next);
            } else if has_folders(ui) {
                ui.set_focus_zone(ZONE_FOLDERS);
            } else {
                ui.set_focus_zone(ZONE_TOP);
                ui.set_focus_top_idx(0);
            }
        }
        Action::Down => {
            if count > 0 {
                let next = (cur + 1).min(count - 1);
                ui.set_focus_chat_idx(next);
                ui.invoke_scroll_dialog_into_view(next);
                if next >= count - 5 {
                    ui.invoke_load_more_dialogs();
                }
            }
        }
        Action::Left => {
            // Left from chat list opens the left sidebar drawer immediately (or exits archive).
            if ui.get_show_archive() {
                ui.invoke_toggle_archive();
                ui.set_focus_chat_idx(0);
                ui.invoke_scroll_dialogs_top();
            } else {
                ui.set_focus_drawer_idx(0);
                ui.set_drawer_open(true);
            }
        }
        Action::Right | Action::Ok => {
            if count > 0 {
                open_focused_chat(ui, cur);
            }
        }
        Action::OkLong => {
            if count > 0 {
                ui.set_focus_menu_idx(0);
                ui.invoke_dialog_menu(cur, 40.0, 90.0);
            }
        }
        Action::Menu => {
            ui.set_focus_drawer_idx(0);
            ui.set_drawer_open(true);
        }
        Action::Next => {
            if has_folders(ui) {
                cycle_folder(ui, 1);
            }
        }
        Action::Back => {
            if !ui.get_device_filter().is_empty() {
                set_filter(ui, "");
            } else if ui.get_show_archive() {
                ui.invoke_toggle_archive();
                ui.set_focus_chat_idx(0);
                ui.invoke_scroll_dialogs_top();
            } else if QUIT_ASKED.with(|q| q.replace(Some(Instant::now()))).is_some_and(|at| at.elapsed() < QUIT_WINDOW) {
                let _ = slint::quit_event_loop();
            } else {
                crate::menus::toast("Ещё раз «Назад» — выход");
            }
        }
    }
}

fn cycle_folder(ui: &AppWindow, delta: i32) -> bool {
    let tabs = ui.get_folder_tabs();
    let count = tabs.row_count() as i32;
    if count <= 1 {
        return false;
    }
    let mut active = 0i32;
    for i in 0..count {
        if let Some(tab) = tabs.row_data(i as usize) {
            if tab.on {
                active = i;
                break;
            }
        }
    }
    let next = (active + delta).rem_euclid(count);
    ui.invoke_pick_folder(next);
    ui.set_focus_chat_idx(0);
    true
}

fn open_focused_chat(ui: &AppWindow, idx: i32) {
    leave_place(ui);
    super::repaint_all();
    ui.invoke_open_chat(idx);
}

fn leave_place(ui: &AppWindow) {
    ui.set_focus_msg_idx(-1);
    READING.with(|r| r.set(-1));
}

/// The first chat with unread messages at or after `from`, wrapping around.
fn next_unread(unread: &[bool], from: usize) -> Option<usize> {
    let n = unread.len();
    (0..n).map(|step| (from + step) % n).find(|&i| unread[i])
}

/// Goes from the open chat straight to the next one of this folder that has
/// something new: the way to read all the news without the list in between.
fn open_next_unread(ui: &AppWindow) {
    let found = crate::with_app(|app| {
        let current = app.chat;
        let unread: Vec<bool> = app
            .shown
            .iter()
            .map(|&peer| Some(peer) != current && app.dialog(peer).is_some_and(|d| d.unread > 0))
            .collect();
        next_unread(&unread, ui.get_focus_chat_idx().max(0) as usize)
    })
    .flatten();
    match found {
        Some(index) => {
            ui.set_focus_chat_idx(index as i32);
            open_focused_chat(ui, index as i32);
        }
        None => crate::menus::toast("Непрочитанных больше нет"),
    }
}

/// How far one press moves inside a tall post, as a share of the screen: a few
/// lines stay visible so the eye does not lose the place.
const READ_STEP: f32 = 0.7;
/// Post edges closer than this to the screen's count as seen.
const READ_SLACK: f32 = 6.0;

/// How far to scroll inside the focused post, or None when its edge in that
/// direction is already on screen and the focus should move on. `top` is where
/// the post starts relative to the top of the view.
fn read_scroll(down: bool, top: f32, height: f32, view: f32) -> Option<f32> {
    let hidden = if down { top + height - view } else { -top };
    (view > 0.0 && hidden > READ_SLACK).then(|| hidden.min(view * READ_STEP))
}

/// Scrolls inside the focused post; false when there is nothing left to see.
fn scroll_focused(ui: &AppWindow, down: bool) -> bool {
    let focused = current_msg(ui).map(|(_, m)| m.id);
    if focused != Some(ui.get_focus_row_id()) {
        return false;
    }
    // Count the scrolling still in progress, or quick presses would overshoot.
    let top = ui.get_focus_row_top() + ui.get_scroll_left();
    match read_scroll(down, top, ui.get_focus_row_height(), ui.get_history_view_height()) {
        Some(distance) => {
            ui.invoke_scroll_history(if down { -distance } else { distance });
            true
        }
        None => false,
    }
}

fn find_visible_msg(ui: &AppWindow, start: i32, dir: i32) -> Option<(i32, crate::MessageItem)> {
    let msgs = ui.get_messages();
    let count = msgs.row_count() as i32;
    if count <= 0 {
        return None;
    }
    let mut i = start.clamp(0, count - 1);
    loop {
        if let Some(m) = msgs.row_data(i as usize) {
            if !m.hidden {
                return Some((i, m));
            }
        }
        let next = i + dir;
        if next < 0 || next >= count {
            return None;
        }
        i = next;
    }
}

fn current_msg(ui: &AppWindow) -> Option<(i32, crate::MessageItem)> {
    let msgs = ui.get_messages();
    let count = msgs.row_count() as i32;
    if count <= 0 {
        return None;
    }
    let idx = ui.get_focus_msg_idx();
    if idx < 0 || idx >= count {
        let found = find_visible_msg(ui, count - 1, -1)?;
        ui.set_focus_msg_idx(found.0);
        return Some(found);
    }
    find_visible_msg(ui, idx, -1).or_else(|| find_visible_msg(ui, idx, 1))
}

fn handle_chat(ui: &AppWindow, action: Action) {
    let msgs = ui.get_messages();
    let count = msgs.row_count() as i32;
    let player = ui.global::<Player>();
    let audio_playing = player.get_state() == 2;

    match action {
        Action::Up => {
            if count <= 0 || scroll_focused(ui, false) {
                return;
            }
            let cur = ui.get_focus_msg_idx();
            let target = if cur < 0 || cur >= count {
                count - 1
            } else {
                (cur - 1).max(0)
            };
            if let Some((idx, m)) = find_visible_msg(ui, target, -1) {
                focus_at(ui, idx, m.id);
                ui.invoke_focus_message_row(idx, m.id);
                if idx <= 4 {
                    ui.invoke_load_older();
                }
            }
        }
        Action::Down => read_on(ui),
        Action::Ok => {
            let Some((_, m)) = current_msg(ui) else {
                if player.get_state() != 0 {
                    player.invoke_toggle(player.get_active_id());
                }
                return;
            };
            if m.has_spoiler && !m.spoiler_revealed {
                ui.invoke_reveal_spoiler(m.id);
            } else if m.track > 0 {
                // Voice message or audio track: play / pause on glasses speakers.
                player.invoke_toggle(m.id);
            } else if m.cells.row_count() > 0 {
                // Photo, video, GIF, or round video note.
                if let Some(cell) = m.cells.row_data(0) {
                    ui.invoke_open_picture(cell.id);
                }
            } else if let Some(file) = m.files.row_data(0) {
                // Films sent as files are streamed like any other video.
                let peer = crate::with_app(|app| app.chat).flatten();
                match peer {
                    Some(peer) if plays(&file.name) => super::stream_video(peer, file.id),
                    _ => crate::menus::toast("Такой файл на очках не открыть"),
                }
            } else if player.get_state() != 0 {
                player.invoke_toggle(player.get_active_id());
            } else {
                read_on(ui);
            }
        }
        Action::Next => open_next_unread(ui),
        Action::OkLong | Action::Menu => {
            if let Some((_, m)) = current_msg(ui) {
                ui.set_focus_menu_idx(0);
                ui.invoke_message_menu(m.id, 40.0, 90.0);
            }
        }
        Action::Left => {
            if audio_playing {
                let p = (player.get_progress() - 0.10).max(0.0);
                player.invoke_seek(player.get_active_id(), p);
            } else {
                close_chat_to_list(ui);
            }
        }
        Action::Right => {
            if audio_playing {
                let p = (player.get_progress() + 0.10).min(0.99);
                player.invoke_seek(player.get_active_id(), p);
            } else if ui.get_chat_can_post() {
                ask_keyboard("MESSAGE", |text| {
                    if let Some(ui) = crate::ui() {
                        ui.invoke_send_text(SharedString::from(text));
                    }
                });
            } else if !ui.get_chat_join().is_empty() {
                ui.invoke_join_chat();
            } else {
                open_next_unread(ui);
            }
        }
        Action::Back => {
            if !ui.get_bar_mode().is_empty() {
                ui.invoke_bar_cancel();
            } else if ui.get_search_open() {
                ui.invoke_close_search();
            } else {
                close_chat_to_list(ui);
            }
        }
    }
}

/// Down: the rest of a tall post, then the next one, then newer pages.
fn read_on(ui: &AppWindow) {
    let count = ui.get_messages().row_count() as i32;
    if count <= 0 || scroll_focused(ui, true) {
        return;
    }
    let Some((cur, m)) = current_msg(ui) else { return };
    if cur + 1 < count
        && let Some((idx, next)) = find_visible_msg(ui, cur + 1, 1)
    {
        focus_at(ui, idx, next.id);
        ui.invoke_focus_message_row(idx, next.id);
        return;
    }
    // The end of what is loaded. A chat with many unread messages opens on a
    // window around the first of them: the newer ones have to be fetched.
    if ui.get_detached() {
        crate::search::load_newer(m.id);
    }
}

/// Files the glasses' player takes.
fn plays(name: &str) -> bool {
    let ext = name.rsplit_once('.').map_or("", |(_, ext)| ext).to_lowercase();
    matches!(ext.as_str(), "mp4" | "m4v" | "mov" | "mkv" | "webm" | "avi" | "ts" | "mp3" | "m4a" | "flac" | "ogg")
}

fn close_chat_to_list(ui: &AppWindow) {
    leave_place(ui);
    super::repaint_all();
    ui.invoke_close_chat();
    // The list was collapsed while the chat was open; once it is laid out again,
    // bring the chat just left into view.
    slint::Timer::single_shot(Duration::from_millis(60), || {
        if let Some(ui) = crate::ui()
            && !ui.get_chat_open()
        {
            ui.invoke_scroll_dialog_into_view(ui.get_focus_chat_idx());
        }
    });
}

/// Launches the shared on-screen keyboard (`xreal-kbd`) on a background thread
/// and runs `on_done` on the UI thread if the user confirmed non-empty text.
fn ask_keyboard(title: &'static str, on_done: impl FnOnce(String) + Send + 'static) {
    let _ = std::thread::Builder::new()
        .name("keyboard".into())
        .stack_size(64 * 1024)
        .spawn(move || {
            if let Some(text) = super::keyboard::request(title) {
                let _ = slint::invoke_from_event_loop(move || on_done(text));
            }
        });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn focus_follows_its_chat() {
        assert_eq!(refocused(&[1, 2, 3], &[3, 1, 2], 1, true), 2);
        // Read and gone from an "unread" folder: the same place in the list.
        assert_eq!(refocused(&[1, 2, 3], &[1, 3], 1, true), 1);
        assert_eq!(refocused(&[1, 2, 3], &[1, 2], 2, true), 1);
        assert_eq!(refocused(&[1], &[], 0, true), 0);
        // Before the first key press the focus stays on top.
        assert_eq!(refocused(&[1, 2, 3], &[3, 1, 2], 0, false), 0);
    }

    #[test]
    fn a_tall_post_is_read_to_its_end() {
        let (view, height) = (400.0, 1000.0);
        let mut top = 8.0;
        let mut presses = 0;
        while let Some(step) = read_scroll(true, top, height, view) {
            top -= step;
            presses += 1;
            assert!(presses < 10);
        }
        assert_eq!(presses, 3);
        assert!((top + height - view).abs() < 1.0, "the last line is on screen");
        // And back up to the first line.
        while let Some(step) = read_scroll(false, top, height, view) {
            top += step;
        }
        assert!(top.abs() < 1.0);
    }

    #[test]
    fn a_short_post_moves_on_at_once() {
        assert_eq!(read_scroll(true, 100.0, 200.0, 400.0), None);
        assert_eq!(read_scroll(false, 100.0, 200.0, 400.0), None);
    }

    #[test]
    fn next_unread_wraps() {
        assert_eq!(next_unread(&[true, false, false, true], 1), Some(3));
        assert_eq!(next_unread(&[true, false, false], 1), Some(0));
        assert_eq!(next_unread(&[false, false], 0), None);
        assert_eq!(next_unread(&[], 0), None);
    }

    #[test]
    fn only_media_files_play() {
        assert!(plays("Фильм.MKV") && plays("a.b.mp4"));
        assert!(!plays("Отчёт.pdf") && !plays("mp4"));
    }
}
