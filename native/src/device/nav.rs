//! Remote control (D-pad + OK + Back + Menu) navigation for XREAL One Pro.
//!
//! 2D spatial navigation model (TV / AR glasses style):
//!   - Chat list screen (`!chat-open`) has 3 vertical zones (`focus_zone`):
//!       0 = Top bar (`focus_top_idx`: 0 = ☰ Sidebar Menu, 1 = 🔍 Search)
//!       1 = Folder tabs (only when >1 folder exists; ◄► switches folders)
//!       2 = Chat list (default; ▲ from row 0 moves up to Folders or Top bar,
//!           ◄ opens Sidebar Menu immediately, OK / ► opens the focused chat)
//!   - Sidebar drawer (`drawer-open`): ▲▼ selects item, OK opens, ►/Back closes.
//!   - Open chat (`chat-open`): ▲▼ scrolls & focuses messages (message-only, no
//!     comments/likes), OK plays voice/audio/video or opens photo, ► writes a
//!     message (or seeks +10% while audio plays), ◄ / Back returns to chat list
//!     (or seeks -10% while audio plays), Long-OK / Menu opens message actions.
//!   - Photo viewer (`viewer-open`): ◄► prev/next photo, OK / Back closes.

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
            _ => None,
        }
    }
}

/// Dispatches a remote navigation action on the UI thread.
pub fn handle(action: Action) {
    let Some(ui) = crate::ui() else { return };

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
    {
        if matches!(action, Action::Back | Action::Left) {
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
        "◄► Пред/След фото  •  OK / Назад Закрыть"
    } else if ui.get_menu_open() {
        "▲▼ Выбор  •  OK Применить  •  Назад Закрыть"
    } else if ui.get_drawer_open() {
        "▲▼ Пункт меню  •  OK Открыть  •  ► / Назад Закрыть"
    } else if ui.get_stage() != "ready" {
        "OK Ввести (клавиатура)  •  ► Вход по QR  •  Назад Назад"
    } else if ui.get_chat_open() {
        let playing = ui.global::<Player>().get_state() == 2;
        if playing {
            "▲▼ Сообщения  •  ◄► Перемотка  •  OK Пауза/Пуск  •  Назад К чатам"
        } else if ui.get_chat_can_post() {
            "▲▼ Сообщения  •  OK Проиграть/Открыть  •  ► Написать  •  ◄ / Назад К чатам"
        } else {
            "▲▼ Сообщения  •  OK Проиграть/Открыть  •  ◄ / Назад К чатам"
        }
    } else {
        match ui.get_focus_zone() {
            ZONE_TOP => {
                if ui.get_focus_top_idx() == 0 {
                    "OK Открыть боковое меню  •  ► Поиск  •  ▼ К чатам"
                } else {
                    "OK Поиск (клавиатура)  •  ◄ Боковое меню  •  ▼ К чатам"
                }
            }
            ZONE_FOLDERS => "OK (X) / ◄► Сменить папку  •  ▲ Меню/Поиск  •  ▼ К чатам",
            _ => "▲▼ Чаты (▲ вверх к меню)  •  ◄ Боковое меню  •  OK / ► Открыть  •  Назад Выход",
        }
    };
    ui.set_device_hint(SharedString::from(text));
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
        Action::Left => ui.invoke_viewer_prev(),
        Action::Right => ui.invoke_viewer_next(),
        Action::Ok | Action::Back => ui.invoke_viewer_close(),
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
    // Matches the 6 DrawerItem rows in app.slint:
    // 0: Saved Messages, 1: Contacts, 2: Archive, 3: Refresh chats, 4: Free up memory, 5: Settings
    const ITEMS: i32 = 6;
    let cur = ui.get_focus_drawer_idx().clamp(0, ITEMS - 1);
    match action {
        Action::Up => ui.set_focus_drawer_idx((cur - 1).max(0)),
        Action::Down => ui.set_focus_drawer_idx((cur + 1).min(ITEMS - 1)),
        Action::Ok => {
            ui.set_drawer_open(false);
            match cur {
                0 => ui.invoke_open_saved(),
                1 => ui.invoke_open_contacts(),
                2 => {
                    ui.invoke_toggle_archive();
                    ui.set_focus_zone(ZONE_CHATS);
                    ui.set_focus_chat_idx(0);
                }
                3 => ui.invoke_reload_dialogs(),
                4 => ui.invoke_open_saver(),
                5 => ui.invoke_open_settings(),
                _ => {}
            }
        }
        Action::Back | Action::Right | Action::Left | Action::Menu => {
            ui.set_drawer_open(false);
        }
        Action::OkLong => {}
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
                        ui.invoke_filter_dialogs(SharedString::from(text.as_str()));
                        ui.invoke_global_search(SharedString::from(text));
                        ui.set_focus_zone(ZONE_CHATS);
                        ui.set_focus_chat_idx(0);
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
        Action::Ok | Action::Right => {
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
        Action::Back => {
            if ui.get_show_archive() {
                ui.invoke_toggle_archive();
                ui.set_focus_chat_idx(0);
                ui.invoke_scroll_dialogs_top();
            } else {
                let _ = slint::quit_event_loop();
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
    ui.set_focus_msg_idx(-1);
    ui.invoke_open_chat(idx);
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
            if count <= 0 {
                return;
            }
            let cur = ui.get_focus_msg_idx();
            let target = if cur < 0 || cur >= count {
                count - 1
            } else {
                (cur - 1).max(0)
            };
            if let Some((idx, m)) = find_visible_msg(ui, target, -1) {
                ui.set_focus_msg_idx(idx);
                ui.invoke_focus_message_row(idx, m.id);
                if idx <= 4 {
                    ui.invoke_load_older();
                }
            }
        }
        Action::Down => {
            if count <= 0 {
                return;
            }
            let cur = ui.get_focus_msg_idx();
            if cur < 0 || cur >= count - 1 {
                if let Some((idx, _)) = find_visible_msg(ui, count - 1, -1) {
                    ui.set_focus_msg_idx(idx);
                }
                ui.invoke_scroll_to_bottom();
                return;
            }
            if let Some((idx, m)) = find_visible_msg(ui, cur + 1, 1) {
                ui.set_focus_msg_idx(idx);
                if idx >= count - 1 {
                    ui.invoke_scroll_to_bottom();
                } else {
                    ui.invoke_focus_message_row(idx, m.id);
                }
            }
        }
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
            } else if m.files.row_count() > 0 {
                if let Some(file) = m.files.row_data(0) {
                    ui.invoke_file_click(file.id);
                }
            } else if player.get_state() != 0 {
                player.invoke_toggle(player.get_active_id());
            } else {
                ui.set_focus_menu_idx(0);
                ui.invoke_message_menu(m.id, 40.0, 90.0);
            }
        }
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
                ui.invoke_toggle_mute();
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

fn close_chat_to_list(ui: &AppWindow) {
    ui.set_focus_msg_idx(-1);
    ui.invoke_close_chat();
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
