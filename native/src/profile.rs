//! The profile column of the open chat (click on the chat header): big
//! avatar, title, subtitle, username, about, phone and the mute switch.
//! Content follows `src/views/InfoPanel.svelte` of the WebView build.

use oxigram_core::chats::{self, PeerInfo};
use slint::{ComponentHandle, ModelRc, SharedString, VecModel};

use oxigram_core::{tr, trn};

use crate::{AppWindow, ProfileLine, SharedItem, SharedTab, format, run, tg, ui, with_app};

/// The column's avatar is drawn at this size, in logical pixels.
const PHOTO_PX: f32 = 120.0;

pub fn wire(window: &AppWindow) {
    window.on_open_info(|| {
        if let Some(ui) = ui() {
            ui.set_info_open(true);
        }
        load();
    });
    window.on_info_media_tab(|kind| {
        let Some(Some((peer, generation))) = with_app(|app| app.chat.map(|p| (p, app.generation))) else {
            return;
        };
        load_media(peer, kind.to_string(), generation);
    });
    window.on_info_media_open(|id, _kind| {
        let Some(Some((peer, generation))) = with_app(|app| app.chat.map(|p| (p, app.generation))) else {
            return;
        };
        crate::search::goto_message(peer, id, generation);
    });
}

/// Another chat was opened: the column, if open, shows it.
pub fn chat_changed() {
    if ui().is_some_and(|ui| ui.get_info_open()) {
        load();
    }
}

/// Fills the column from the chat's list row at once, then from the full profile.
fn load() {
    let Some(Some((peer, generation))) = with_app(|app| {
        let peer = app.chat?;
        let ui = app.ui.upgrade()?;
        let dialog = app.dialog(peer);
        let title = dialog.map(format::dialog_title).unwrap_or_default();
        let saved = dialog.is_some_and(|d| d.kind == "saved");
        ui.set_info_initial(format::initial(&title).into());
        ui.set_info_title(title.into());
        ui.set_info_color(format::avatar_color(peer));
        ui.set_info_saved(saved);
        ui.set_info_can_mute(!saved);
        ui.set_info_subtitle(dialog.map(|d| basic_subtitle(d)).unwrap_or_default().into());
        ui.set_info_error(SharedString::new());
        ui.set_info_loading(true);
        ui.set_info_lines(ModelRc::new(VecModel::from(Vec::<ProfileLine>::new())));
        ui.set_info_media_tabs(ModelRc::new(VecModel::from(Vec::<SharedTab>::new())));
        ui.set_info_media_kind(SharedString::new());
        ui.set_info_media_items(ModelRc::new(VecModel::from(Vec::<SharedItem>::new())));
        ui.set_info_media_loading(false);
        match app.avatars.get(&peer) {
            Some(photo) => {
                ui.set_info_photo(photo.clone());
                ui.set_info_has_photo(true);
            }
            None => ui.set_info_has_photo(false),
        }
        Some((peer, app.generation))
    }) else {
        return;
    };
    if let Some(photo_id) = with_app(|app| app.dialog(peer).and_then(|d| d.photo_id.clone())).flatten() {
        load_photo(peer, photo_id, generation);
    }
    run(async move { chats::peer_info(tg(), peer).await }, move |info| {
        with_app(|app| {
            if app.generation != generation {
                return;
            }
            let Some(ui) = app.ui.upgrade() else { return };
            ui.set_info_loading(false);
            match info {
                Ok(info) => {
                    ui.set_info_title(info.title.as_str().into());
                    ui.set_info_initial(format::initial(&info.title).into());
                    let (bot, seen) = app
                        .dialog(peer)
                        .map(|d| (d.bot, format::presence_text(d.presence.as_ref())))
                        .unwrap_or_default();
                    ui.set_info_subtitle(subtitle(&info, bot, seen).into());
                    ui.set_info_lines(ModelRc::new(VecModel::from(lines(&info))));
                    ui.set_info_can_mute(info.kind != "saved");
                    let tabs = media_tabs(&info.media);
                    let first_kind = tabs.first().map(|t| t.kind.to_string());
                    ui.set_info_media_tabs(ModelRc::new(VecModel::from(tabs)));
                    // Own profile or a photo the list did not know yet.
                    if let Some(photo_id) = info.photo_id.clone()
                        && !ui.get_info_has_photo()
                    {
                        load_photo(peer, photo_id, generation);
                    }
                    if let Some(kind) = first_kind {
                        load_media(peer, kind, generation);
                    }
                }
                Err(err) => ui.set_info_error(format::error(&err).into()),
            }
        });
    });
}

fn media_label(kind: &str) -> String {
    match kind {
        "photo" => tr!("Photos"),
        "video" => tr!("Videos"),
        "file" => tr!("Files"),
        "audio" => tr!("Audio"),
        "link" => tr!("Links"),
        "voice" => tr!("Voice"),
        "gif" => "GIF".to_owned(),
        _ => kind.to_owned(),
    }
}

fn media_tabs(media: &[oxigram_core::chats::MediaCount]) -> Vec<SharedTab> {
    media
        .iter()
        .map(|m| SharedTab {
            kind: m.kind.into(),
            label: media_label(m.kind).into(),
            count: m.count,
        })
        .collect()
}

fn shared_item(row: &oxigram_core::store::chats::MessageRow, kind: &str) -> SharedItem {
    let flat: String = row.text.split_whitespace().collect::<Vec<_>>().join(" ");
    let title = if !row.file_name.is_empty() {
        row.file_name.clone()
    } else if !flat.is_empty() {
        flat.chars().take(80).collect()
    } else {
        format::kind_label(&row.kind)
            .unwrap_or_else(|| media_label(kind))
            .to_owned()
    };
    let mut meta = format::list_date(row.date);
    if row.file_size > 0 {
        meta = format!("{meta} · {}", crate::menus::format_size(row.file_size as u64));
    } else if row.duration > 0 {
        meta = format!("{meta} · {}:{:02}", row.duration / 60, row.duration % 60);
    }
    if !row.sender_name.is_empty() {
        meta = format!("{} · {meta}", row.sender_name);
    }
    SharedItem {
        id: row.id,
        title: title.into(),
        subtitle: meta.into(),
        kind: kind.into(),
    }
}

fn load_media(peer: i64, kind: String, generation: u64) {
    if let Some(ui) = ui() {
        ui.set_info_media_kind(kind.as_str().into());
        ui.set_info_media_loading(true);
        ui.set_info_media_items(ModelRc::new(VecModel::from(Vec::<SharedItem>::new())));
    }
    let kind_req = kind.clone();
    run(
        async move { chats::shared_media(tg(), peer, &kind_req, None, 30).await },
        move |res| {
            with_app(|app| {
                if app.generation != generation {
                    return;
                }
                let Some(ui) = app.ui.upgrade() else { return };
                if ui.get_info_media_kind().as_str() != kind {
                    return;
                }
                ui.set_info_media_loading(false);
                if let Ok(rows) = res {
                    let items: Vec<SharedItem> = rows.iter().map(|r| shared_item(r, &kind)).collect();
                    ui.set_info_media_items(ModelRc::new(VecModel::from(items)));
                }
            });
        },
    );
}

/// The photo at the column's size (the list's one is too small).
fn load_photo(peer: i64, photo_id: String, generation: u64) {
    let scale = ui().map_or(1.0, |ui| ui.window().scale_factor());
    let px = (PHOTO_PX * scale).ceil() as u32;
    if !with_app(|app| app.settings.avatars).unwrap_or(true) {
        return;
    }
    run(
        async move {
            let path = chats::avatar(tg(), peer, &photo_id).await.ok()?;
            tokio::task::spawn_blocking(move || {
                let picture = crate::pictures::open_image(path).ok()?;
                let big = picture.resize_to_fill(px, px, image::imageops::FilterType::Triangle);
                Some(crate::circle(big.to_rgba8()))
            })
            .await
            .ok()
            .flatten()
        },
        move |pixels| {
            let Some(pixels) = pixels else { return };
            with_app(|app| {
                if app.generation != generation {
                    return;
                }
                let Some(ui) = app.ui.upgrade() else { return };
                let buffer = slint::SharedPixelBuffer::<slint::Rgba8Pixel>::clone_from_slice(
                    pixels.as_raw(),
                    pixels.width(),
                    pixels.height(),
                );
                ui.set_info_photo(slint::Image::from_rgba8(buffer));
                ui.set_info_has_photo(true);
            });
        },
    );
}

/// What is known before the profile arrives.
fn basic_subtitle(dialog: &oxigram_core::store::chats::DialogRow) -> String {
    match dialog.kind.as_str() {
        "saved" => tr!("Saved Messages"),
        "user" if dialog.bot => tr!("bot"),
        "user" => {
            let seen = format::presence_text(dialog.presence.as_ref());
            if seen.is_empty() { tr!("Private chat") } else { seen }
        }
        "channel" => tr!("Channel"),
        _ => tr!("Group"),
    }
}

fn subtitle(info: &PeerInfo, bot: bool, seen: String) -> String {
    match info.kind.as_str() {
        "saved" => tr!("Saved Messages"),
        "user" if bot => tr!("bot"),
        "user" if seen.is_empty() => tr!("Private chat"),
        "user" => seen,
        kind => match info.members {
            None => if kind == "channel" { tr!("Channel") } else { tr!("Group") },
            Some(n) if kind == "channel" => {
                trn!("{n} subscriber", "{n} subscribers", n)
            }
            Some(n) => {
                let text = trn!("{n} member", "{n} members", n);
                match info.online.filter(|o| *o > 0) {
                    Some(online) => tr!("{}, {} online", text, format::number(online.into())),
                    None => text,
                }
            }
        },
    }
}

fn birthday(value: &str) -> String {
    let mut parts = value.split('.');
    let (Some(day), Some(month)) = (parts.next(), parts.next()) else { return value.to_owned() };
    let month = month.parse::<u32>().ok().filter(|m| (1..=12).contains(m));
    match (day.parse::<u32>(), month) {
        (Ok(day), Some(month)) => match parts.next().and_then(|y| y.parse::<i32>().ok()) {
            Some(year) => format::month_day(month - 1, day, Some(year)),
            None => format::month_day(month - 1, day, None),
        },
        _ => value.to_owned(),
    }
}

fn lines(info: &PeerInfo) -> Vec<ProfileLine> {
    let group_like = info.kind == "group" || info.kind == "channel";
    let line = |value: String, label: &str| ProfileLine { value: value.into(), label: label.into() };
    let mut rows = Vec::new();
    if let Some(phone) = info.phone.as_deref().filter(|p| !p.is_empty()) {
        let phone = phone.trim_start_matches('+');
        rows.push(line(format!("+{phone}"), &tr!("Phone")));
    }
    if let Some(name) = info.username.as_deref().filter(|u| !u.is_empty()) {
        rows.push(line(format!("@{name}"), &if group_like { tr!("Link") } else { tr!("Username") }));
    }
    if let Some(day) = info.birthday.as_deref().filter(|b| !b.is_empty()) {
        rows.push(line(birthday(day), &tr!("Birthday")));
    }
    if !info.about.trim().is_empty() {
        rows.push(line(info.about.trim().to_owned(), &if group_like { tr!("Description") } else { tr!("Bio") }));
    }
    if let Some(n) = info.common_chats.filter(|n| *n > 0) {
        rows.push(line(
            trn!("{n} common group", "{n} common groups", n),
            &tr!("Common groups"),
        ));
    }
    if let Some(link) = info.invite_link.as_deref().filter(|l| !l.is_empty()) {
        rows.push(line(link.to_owned(), &tr!("Invite link")));
    }
    if !info.participants.is_empty() {
        rows.push(line(info.participants.join("\n"), &tr!("Members")));
    }
    rows
}

#[cfg(test)]
mod tests {
    use super::birthday;

    #[test]
    fn birthdays_read_as_dates() {
        assert_eq!(birthday("13.11"), "November 13");
        assert_eq!(birthday("05.01.1990"), "January 5, 1990");
        assert_eq!(birthday("junk"), "junk");
    }
}
