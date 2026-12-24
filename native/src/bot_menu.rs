//! Telegram bot command menu button and `/` autocomplete popup.

use oxigram_core::chats::{self, BotCommandInfo};
use slint::{ModelRc, VecModel};

use crate::{AppWindow, BotCommandItem, run, tg, ui, with_app};

#[derive(Default)]
pub struct BotMenu {
    peer: Option<i64>,
    commands: Vec<BotCommandInfo>,
}

pub fn wire(window: &AppWindow) {
    window.on_send_bot_command(|command| {
        let cmd = command.trim().trim_start_matches('/').to_owned();
        if cmd.is_empty() {
            return;
        }
        if let Some(ui) = ui() {
            ui.set_bot_menu_open(false);
            ui.set_bot_command_suggestions(ModelRc::new(VecModel::default()));
        }
        crate::messages::send_text(format!("/{cmd}").into());
    });
    window.on_pick_bot_suggestion(|command| {
        let cmd = command.trim().trim_start_matches('/').to_owned();
        if cmd.is_empty() {
            return;
        }
        if let Some(ui) = ui() {
            ui.set_bot_menu_open(false);
            ui.set_bot_command_suggestions(ModelRc::new(VecModel::default()));
            ui.invoke_set_composer(format!("/{cmd} ").into());
            ui.invoke_focus_composer();
        }
    });
}

/// Resets the bot command menu for the newly opened chat and fetches commands
/// when the chat is a bot.
pub fn load(peer: i64, is_bot: bool, generation: u64) {
    with_app(|app| {
        app.bot_menu = BotMenu {
            peer: if is_bot { Some(peer) } else { None },
            commands: Vec::new(),
        };
        if let Some(ui) = app.ui.upgrade() {
            clear_ui(&ui);
        }
    });
    if !is_bot {
        return;
    }
    run(
        async move { chats::bot_commands(tg(), peer).await },
        move |result| {
            let Ok(commands) = result else { return };
            with_app(|app| {
                if app.generation != generation || app.chat != Some(peer) {
                    return;
                }
                app.bot_menu = BotMenu {
                    peer: Some(peer),
                    commands,
                };
                if let Some(ui) = app.ui.upgrade() {
                    let items: Vec<BotCommandItem> =
                        app.bot_menu.commands.iter().map(to_item).collect();
                    ui.set_bot_commands(ModelRc::new(VecModel::from(items)));
                    let text = ui.get_composer_text();
                    let matches = filter_commands(&app.bot_menu.commands, text.as_str());
                    ui.set_bot_command_suggestions(ModelRc::new(VecModel::from(
                        matches.into_iter().map(to_item).collect::<Vec<_>>(),
                    )));
                }
            });
        },
    );
}

pub fn update_suggestions(text: &str) {
    with_app(|app| {
        if app.bot_menu.peer != app.chat || app.bot_menu.commands.is_empty() {
            return;
        }
        let matches = filter_commands(&app.bot_menu.commands, text);
        if let Some(ui) = app.ui.upgrade() {
            ui.set_bot_command_suggestions(ModelRc::new(VecModel::from(
                matches.into_iter().map(to_item).collect::<Vec<_>>(),
            )));
        }
    });
}

pub fn clear_ui(ui: &AppWindow) {
    ui.set_bot_menu_open(false);
    ui.set_bot_commands(ModelRc::new(VecModel::default()));
    ui.set_bot_command_suggestions(ModelRc::new(VecModel::default()));
}

fn to_item(cmd: &BotCommandInfo) -> BotCommandItem {
    BotCommandItem {
        command: format!("/{}", cmd.command).into(),
        description: cmd.description.as_str().into(),
    }
}

/// Returns commands matching a composer prefix like `/` or `/he`.
/// Empty once the user types whitespace or anything not starting with `/`.
pub fn filter_commands<'a>(commands: &'a [BotCommandInfo], text: &str) -> Vec<&'a BotCommandInfo> {
    let Some(rest) = text.strip_prefix('/') else {
        return Vec::new();
    };
    if rest.chars().any(char::is_whitespace) {
        return Vec::new();
    }
    let needle = rest.to_lowercase();
    commands
        .iter()
        .filter(|cmd| cmd.command.to_lowercase().starts_with(&needle))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample() -> Vec<BotCommandInfo> {
        vec![
            BotCommandInfo { command: "start".into(), description: "Start the bot".into() },
            BotCommandInfo { command: "help".into(), description: "Show help".into() },
            BotCommandInfo { command: "settings".into(), description: "Open settings".into() },
        ]
    }

    #[test]
    fn filters_slash_prefix() {
        let cmds = sample();
        assert_eq!(filter_commands(&cmds, "/").len(), 3);
        let st = filter_commands(&cmds, "/st");
        assert_eq!(st.len(), 1);
        assert_eq!(st[0].command, "start");
        assert_eq!(filter_commands(&cmds, "/S").len(), 2);
        assert!(filter_commands(&cmds, "start").is_empty());
        assert!(filter_commands(&cmds, "/start now").is_empty());
        assert!(filter_commands(&cmds, "").is_empty());
    }
}
