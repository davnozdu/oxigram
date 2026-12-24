//! Chat export: saves a chat's history in one of three modes:
//! - "text": a single `chat.txt` with placeholders like `[Photo]`, `[Sticker]`, etc.
//! - "full": `chat.txt` plus a `media/` folder with downloaded attachments.
//! - "html": a self-contained dark `index.html` viewer plus `media/`.
//!
//! Also supports incremental updates: remembers the last exported message ID
//! and folder per chat so subsequent exports only fetch and append new messages.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, OnceLock};

use chrono::{Local, TimeZone};
use oxigram_core::chats;
use oxigram_core::store::chats::MessageRow;
use oxigram_core::tr;
use serde::{Deserialize, Serialize};

use crate::{AppWindow, format, menus, run, tg, ui, with_app};

const STATE_FILE: &str = "exports.json";

static CANCEL: OnceLock<Arc<AtomicBool>> = OnceLock::new();

fn cancel_flag() -> &'static Arc<AtomicBool> {
    CANCEL.get_or_init(|| Arc::new(AtomicBool::new(false)))
}

#[derive(Clone, Debug, Serialize, Deserialize)]
struct ExportState {
    last_id: i32,
    dir: PathBuf,
    #[serde(default)]
    mode: String,
}

fn state_path() -> Option<PathBuf> {
    dirs::data_local_dir().map(|d| d.join(crate::APP_ID).join(STATE_FILE))
}

fn load_states() -> HashMap<String, ExportState> {
    let Some(path) = state_path() else {
        return HashMap::new();
    };
    std::fs::read_to_string(path)
        .ok()
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or_default()
}

fn save_state(peer: i64, state: ExportState) {
    let Some(path) = state_path() else { return };
    let mut map = load_states();
    map.insert(peer.to_string(), state);
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    if let Ok(json) = serde_json::to_string_pretty(&map) {
        let _ = std::fs::write(path, json);
    }
}

fn prev_state(peer: i64) -> Option<ExportState> {
    load_states().remove(&peer.to_string()).filter(|s| s.dir.exists())
}

pub fn wire(window: &AppWindow) {
    window.on_export_start(|mode| start(mode.to_string()));
    window.on_export_cancel(|| {
        cancel_flag().store(true, Ordering::Relaxed);
        if let Some(ui) = ui() {
            ui.set_export_open(false);
            ui.set_export_running(false);
        }
    });
}

/// Opens the export mode chooser for `peer`.
pub fn open(peer: i64, title: &str) {
    let Some(ui) = ui() else { return };
    with_app(|app| app.export_peer = Some(peer));
    let prev = prev_state(peer);
    ui.set_export_title(title.into());
    ui.set_export_has_prev(prev.is_some());
    ui.set_export_incremental(prev.is_some());
    ui.set_export_running(false);
    ui.set_export_status(Default::default());
    ui.set_export_open(true);
}

fn start(mode: String) {
    let Some(Some((peer, title, me_id, incremental))) = with_app(|app| {
        let peer = app.export_peer?;
        let title = app
            .dialog(peer)
            .map(format::dialog_title)
            .unwrap_or_else(|| format!("chat_{peer}"));
        let incremental = app.ui.upgrade().is_some_and(|u| u.get_export_incremental());
        Some((peer, title, app.me_id, incremental))
    }) else {
        return;
    };
    let cancel = cancel_flag();
    cancel.store(false, Ordering::Relaxed);
    let cancel_task = Arc::clone(cancel);
    let prev = if incremental { prev_state(peer) } else { None };

    if let Some(ui) = ui() {
        ui.set_export_running(true);
        ui.set_export_status(
            if prev.is_some() {
                tr!("Fetching new messages…")
            } else {
                tr!("Choose a folder…")
            }
            .into(),
        );
    }

    run(
        async move {
            let (dir, since_id, is_append) = match prev {
                Some(state) => (state.dir, state.last_id, true),
                None => {
                    let folder = rfd::AsyncFileDialog::new()
                        .set_title(&tr!("Export chat"))
                        .pick_folder()
                        .await;
                    let Some(folder) = folder else {
                        return Ok(ExportDone::PickedNone);
                    };
                    let dir = make_export_dir(folder.path(), &title);
                    std::fs::create_dir_all(&dir)?;
                    (dir, 0, false)
                }
            };

            // 1. Fetch history (newest first) directly without SQLite churn,
            // stopping at `since_id` for incremental exports.
            set_status(tr!("Fetching messages… ({})", 0));
            let mut all = chats::export_history(
                tg(),
                peer,
                is_append.then_some(since_id),
                &cancel_task,
                |n| set_status(tr!("Fetching messages… ({})", n)),
            )
            .await?;
            if cancel_task.load(Ordering::Relaxed) {
                return Ok(ExportDone::Cancelled);
            }
            all.reverse();

            if is_append && all.is_empty() {
                return Ok(ExportDone::UpToDate);
            }

            // 2. Download media for "full" and "html" modes.
            let want_media = mode == "full" || mode == "html";
            let mut media_map: HashMap<i32, String> = HashMap::new();
            if want_media {
                let media_dir = dir.join("media");
                std::fs::create_dir_all(&media_dir)?;
                let targets: Vec<&MessageRow> = all.iter().filter(|m| has_downloadable_media(m)).collect();
                let total = targets.len();
                for (i, row) in targets.into_iter().enumerate() {
                    if cancel_task.load(Ordering::Relaxed) {
                        return Ok(ExportDone::Cancelled);
                    }
                    set_status(tr!("Downloading media {} / {}…", i + 1, total));
                    let fetched = match row.kind.as_str() {
                        "photo" | "sticker" => chats::message_image(tg(), peer, row.id).await,
                        "video" | "round" | "voice" | "audio" | "gif" | "document" => {
                            chats::message_file(tg(), peer, row.id, |_| {}).await
                        }
                        _ => continue,
                    };
                    if let Ok(src) = fetched {
                        let src_path = PathBuf::from(src);
                        let name = media_file_name(row, &src_path);
                        let dest = media_dir.join(&name);
                        if std::fs::copy(&src_path, &dest).is_ok() {
                            media_map.insert(row.id, format!("media/{name}"));
                        }
                    }
                }
            }

            if cancel_task.load(Ordering::Relaxed) {
                return Ok(ExportDone::Cancelled);
            }

            // 3. Write or append output file.
            let newest_id = all.last().map(|m| m.id).unwrap_or(since_id);
            let out_path = if mode == "html" {
                let path = dir.join("index.html");
                if is_append && path.exists() {
                    let existing = std::fs::read_to_string(&path)?;
                    let chunk = render_html_messages(&all, &media_map, me_id);
                    let updated = append_html(&existing, &chunk);
                    std::fs::write(&path, updated)?;
                } else {
                    let html = render_html(&title, &all, &media_map, me_id);
                    std::fs::write(&path, html)?;
                }
                path
            } else {
                let path = dir.join("chat.txt");
                if is_append && path.exists() {
                    use std::io::Write;
                    let mut file = std::fs::OpenOptions::new().append(true).open(&path)?;
                    file.write_all(render_text_messages(&all, &media_map).as_bytes())?;
                } else {
                    let text = render_text(&title, &all, &media_map);
                    std::fs::write(&path, text)?;
                }
                path
            };

            save_state(
                peer,
                ExportState {
                    last_id: newest_id,
                    dir,
                    mode,
                },
            );

            Ok::<ExportDone, oxigram_core::error::UiError>(ExportDone::Saved(out_path, all.len(), is_append))
        },
        move |res| {
            if let Some(ui) = ui() {
                ui.set_export_running(false);
                ui.set_export_open(false);
                ui.set_export_status(Default::default());
            }
            match res {
                Ok(ExportDone::PickedNone) => {}
                Ok(ExportDone::Cancelled) => menus::toast(tr!("Export cancelled")),
                Ok(ExportDone::UpToDate) => menus::toast(tr!("No new messages to export")),
                Ok(ExportDone::Saved(path, count, true)) => {
                    menus::toast(tr!("Added {} new messages to {}", count, path.display()));
                }
                Ok(ExportDone::Saved(path, _, false)) => {
                    menus::toast(tr!("Exported to {}", path.display()));
                }
                Err(err) => menus::toast(format::error(&err)),
            }
        },
    );
}

enum ExportDone {
    PickedNone,
    Cancelled,
    UpToDate,
    Saved(PathBuf, usize, bool),
}

fn set_status(text: String) {
    let _ = slint::invoke_from_event_loop(move || {
        if let Some(ui) = ui() {
            ui.set_export_status(text.into());
        }
    });
}

fn make_export_dir(base: &Path, title: &str) -> PathBuf {
    let clean = crate::files::safe_name(title);
    let stem = if clean.is_empty() { "chat".to_owned() } else { clean };
    let stamp = Local::now().format("%Y-%m-%d_%H-%M").to_string();
    base.join(format!("{stem}_{stamp}"))
}

fn has_downloadable_media(m: &MessageRow) -> bool {
    matches!(
        m.kind.as_str(),
        "photo" | "sticker" | "video" | "round" | "voice" | "audio" | "gif" | "document"
    )
}

fn media_file_name(row: &MessageRow, src: &Path) -> String {
    if !row.file_name.is_empty() {
        return format!("{}_{}", row.id, crate::files::safe_name(&row.file_name));
    }
    let ext = src
        .extension()
        .and_then(|e| e.to_str())
        .filter(|e| !e.is_empty())
        .unwrap_or(match row.kind.as_str() {
            "photo" => "jpg",
            "sticker" => "webp",
            "voice" => "ogg",
            "audio" => "mp3",
            "video" | "round" | "gif" => "mp4",
            _ => "bin",
        });
    format!("{}_{}.{}", row.id, row.kind, ext)
}

fn format_timestamp(ts: i64) -> String {
    Local
        .timestamp_opt(ts, 0)
        .single()
        .map(|dt| dt.format("%Y-%m-%d %H:%M").to_string())
        .unwrap_or_default()
}

fn format_day(ts: i64) -> String {
    Local
        .timestamp_opt(ts, 0)
        .single()
        .map(|dt| dt.format("%Y-%m-%d").to_string())
        .unwrap_or_default()
}

fn media_placeholder(row: &MessageRow) -> Option<String> {
    let tag = match row.kind.as_str() {
        "photo" => tr!("Photo"),
        "sticker" => tr!("Sticker"),
        "round" => tr!("Video message"),
        "voice" => tr!("Voice message"),
        "video" => tr!("Video"),
        "audio" => tr!("Audio"),
        "gif" => "GIF".to_owned(),
        "document" => {
            if !row.file_name.is_empty() {
                return Some(format!("[{}: {}]", tr!("File"), row.file_name));
            }
            tr!("File")
        }
        "contact" => tr!("Contact"),
        "poll" => tr!("Poll"),
        "location" => tr!("Location"),
        _ => return None,
    };
    Some(format!("[{tag}]"))
}

fn sender_label(row: &MessageRow) -> String {
    if row.outgoing {
        tr!("You")
    } else if !row.sender_name.is_empty() {
        row.sender_name.clone()
    } else {
        String::new()
    }
}

fn render_text_messages(messages: &[MessageRow], media: &HashMap<i32, String>) -> String {
    let mut out = String::new();
    for row in messages {
        let time = format_timestamp(row.date);
        let who = sender_label(row);
        if who.is_empty() {
            out.push_str(&format!("[{time}] "));
        } else {
            out.push_str(&format!("[{time}] {who}: "));
        }
        let mut parts = Vec::new();
        if let Some(rel) = media.get(&row.id) {
            if let Some(tag) = media_placeholder(row) {
                parts.push(format!("{tag} ({rel})"));
            } else {
                parts.push(format!("({rel})"));
            }
        } else if let Some(tag) = media_placeholder(row) {
            parts.push(tag);
        }
        if !row.text.is_empty() {
            parts.push(row.text.clone());
        }
        out.push_str(&parts.join(" "));
        out.push('\n');
    }
    out
}

pub(crate) fn render_text(title: &str, messages: &[MessageRow], media: &HashMap<i32, String>) -> String {
    let mut out = String::new();
    out.push_str(title);
    out.push('\n');
    out.push_str(&"=".repeat(title.chars().count().max(12)));
    out.push_str("\n\n");
    out.push_str(&render_text_messages(messages, media));
    out
}

fn escape_html(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for ch in s.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#39;"),
            _ => out.push(ch),
        }
    }
    out
}

fn render_html_messages(messages: &[MessageRow], media: &HashMap<i32, String>, _me_id: i64) -> String {
    let mut body = String::new();
    let mut last_day = String::new();
    for row in messages {
        let day = format_day(row.date);
        if day != last_day && !day.is_empty() {
            body.push_str(&format!("<div class=\"day\">{}</div>\n", escape_html(&day)));
            last_day = day;
        }
        let cls = if row.outgoing { "msg out" } else { "msg in" };
        body.push_str(&format!("<div class=\"{cls}\">"));
        let who = sender_label(row);
        if !who.is_empty() && !row.outgoing {
            body.push_str(&format!("<div class=\"who\">{}</div>", escape_html(&who)));
        }
        if let Some(rel) = media.get(&row.id) {
            let rel_esc = escape_html(rel);
            match row.kind.as_str() {
                "photo" | "sticker" => {
                    body.push_str(&format!(
                        "<a href=\"{rel_esc}\" target=\"_blank\"><img src=\"{rel_esc}\" loading=\"lazy\" /></a>"
                    ));
                }
                "video" | "round" | "gif" => {
                    body.push_str(&format!("<video src=\"{rel_esc}\" controls preload=\"metadata\"></video>"));
                }
                "voice" | "audio" => {
                    body.push_str(&format!("<audio src=\"{rel_esc}\" controls preload=\"metadata\"></audio>"));
                }
                _ => {
                    let label = if row.file_name.is_empty() { rel } else { &row.file_name };
                    body.push_str(&format!(
                        "<div class=\"file\"><a href=\"{rel_esc}\">{}</a></div>",
                        escape_html(label)
                    ));
                }
            }
        } else if let Some(tag) = media_placeholder(row) {
            body.push_str(&format!("<div class=\"media-tag\">{}</div>", escape_html(&tag)));
        }
        if !row.text.is_empty() {
            let text_html = escape_html(&row.text).replace('\n', "<br>");
            body.push_str(&format!("<div class=\"text\">{text_html}</div>"));
        }
        let time = Local
            .timestamp_opt(row.date, 0)
            .single()
            .map(|dt| dt.format("%H:%M").to_string())
            .unwrap_or_default();
        body.push_str(&format!("<div class=\"time\">{}</div>", escape_html(&time)));
        body.push_str("</div>\n");
    }
    body
}

fn append_html(existing: &str, new_chunk: &str) -> String {
    if let Some(pos) = existing.rfind("</main>") {
        let mut out = String::with_capacity(existing.len() + new_chunk.len());
        out.push_str(&existing[..pos]);
        out.push_str(new_chunk);
        out.push_str(&existing[pos..]);
        out
    } else {
        let mut out = existing.to_owned();
        out.push_str(new_chunk);
        out
    }
}

pub(crate) fn render_html(
    title: &str,
    messages: &[MessageRow],
    media: &HashMap<i32, String>,
    me_id: i64,
) -> String {
    let body = render_html_messages(messages, media, me_id);
    let title_esc = escape_html(title);
    format!(
        r#"<!doctype html>
<html lang="en">
<head>
<meta charset="utf-8">
<meta name="viewport" content="width=device-width,initial-scale=1">
<title>{title_esc}</title>
<style>
  body {{ margin:0; font-family:system-ui,-apple-system,sans-serif; background:#0e1621; color:#f5f5f5; }}
  header {{ position:sticky; top:0; background:#17212b; padding:14px 20px; border-bottom:1px solid #0f1923; font-weight:600; font-size:16px; }}
  main {{ max-width:760px; margin:0 auto; padding:16px; display:flex; flex-direction:column; gap:8px; }}
  .day {{ align-self:center; background:#17212b; color:#8b9bb0; font-size:12px; padding:4px 12px; border-radius:12px; margin:10px 0 4px; }}
  .msg {{ max-width:75%; padding:8px 12px; border-radius:12px; line-height:1.4; word-wrap:break-word; }}
  .msg.in {{ align-self:flex-start; background:#182533; }}
  .msg.out {{ align-self:flex-end; background:#2b5278; }}
  .who {{ font-size:12px; font-weight:600; color:#5ea5e8; margin-bottom:2px; }}
  .media-tag {{ font-size:13px; color:#8b9bb0; font-style:italic; margin-bottom:2px; }}
  .time {{ font-size:11px; color:#8b9bb0; text-align:right; margin-top:4px; }}
  img, video {{ max-width:100%; max-height:420px; border-radius:8px; display:block; margin-bottom:4px; }}
  audio {{ width:260px; max-width:100%; display:block; margin-bottom:4px; }}
  .file a {{ color:#5ea5e8; }}
</style>
</head>
<body>
<header>{title_esc}</header>
<main>
{body}</main>
</body>
</html>
"#
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn msg(id: i32, kind: &str, text: &str, outgoing: bool) -> MessageRow {
        MessageRow {
            id,
            peer_id: 1,
            sender_id: Some(2),
            sender_name: "Alice".into(),
            sender_photo: None,
            date: 1_700_000_000,
            text: text.into(),
            kind: kind.into(),
            outgoing,
            edited: false,
            image_w: 0,
            image_h: 0,
            file_name: String::new(),
            file_size: 0,
            playable: false,
            duration: 0,
            waveform: Vec::new(),
            track: String::new(),
            buttons: Vec::new(),
            grouped_id: None,
            reply_to_id: None,
            entities: Vec::new(),
            web: None,
            reactions: Vec::new(),
            comments: 0,
        }
    }

    #[test]
    fn text_export_marks_media_placeholders() {
        let rows = vec![
            msg(1, "text", "Hello!", false),
            msg(2, "photo", "", true),
            msg(3, "sticker", "", false),
        ];
        let txt = render_text("Alice", &rows, &Default::default());
        assert!(txt.contains("Alice: Hello!"));
        assert!(txt.contains("[Photo]"));
        assert!(txt.contains("[Sticker]"));
    }

    #[test]
    fn html_export_escapes_and_embeds_media() {
        let rows = vec![
            msg(1, "text", "<b>hi</b>", false),
            msg(2, "photo", "caption", true),
        ];
        let mut media = HashMap::new();
        media.insert(2, "media/2_photo.jpg".to_owned());
        let html = render_html("Alice & Bob", &rows, &media, 0);
        assert!(html.contains("Alice &amp; Bob"));
        assert!(html.contains("&lt;b&gt;hi&lt;/b&gt;"));
        assert!(html.contains("src=\"media/2_photo.jpg\""));
    }

    #[test]
    fn append_html_inserts_before_closing_main() {
        let existing = "<main>\n<div class=\"msg in\">old</div>\n</main>\n</body>";
        let updated = append_html(existing, "<div class=\"msg out\">new</div>\n");
        assert!(updated.contains("old</div>\n<div class=\"msg out\">new</div>\n</main>"));
    }
}
