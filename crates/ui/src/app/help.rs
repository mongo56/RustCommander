//! F1 help (TC's `cm_HelpIndex`): fills the window with every command, its
//! effective keys (`Keymap::bindings`, so `[keys]` overrides show) and
//! description (`Command::description`), then the hard-coded keys of the
//! panels and the full-window tools. Typing filters; Esc clears the
//! filter, then closes.

use super::*;
use crate::theme::{hspace};
use iced::widget::operation;
use crate::theme::filled;
use iced::widget::scrollable::{AbsoluteOffset, RelativeOffset};
use iced::widget::text::Wrapping;
use iced::widget::{column, container, mouse_area, responsive, row, text, Column, Row};
use iced::{Alignment, Element, Length};

const LINE: f32 = 40.0;
const KEYS_W: f32 = 260.0;
const KEYS_W_NARROW: f32 = 180.0;
/// List widths (px) below which the command id column is dropped, the keys
/// column narrows, and the keys are stacked above the description.
const HIDE_ID_BELOW: f32 = 900.0;
const NARROW_KEYS_BELOW: f32 = 760.0;
const STACK_BELOW: f32 = 560.0;
/// Header and footer around the list (for paging).
const HELP_CHROME_H: f32 = 110.0;

/// One key combo as a small boxed key cap.
fn key_chip<'a>(label: &'a str, colors: theme::Colors) -> Element<'a, Message> {
    theme::key_chip(label, colors, colors.header)
}

/// A full-width list row that reports the mouse entering/leaving and tints
/// itself when `hovered`.
fn hover_row<'a>(content: Element<'a, Message>, i: usize, hovered: bool, colors: theme::Colors) -> Element<'a, Message> {
    let tint = hovered.then(|| theme::hover_bg(colors.panel));
    mouse_area(container(content).width(Length::Fill).style(move |_: &Theme| container::Style {
        background: tint.map(Into::into),
        ..container::Style::default()
    }))
    .on_enter(Message::HelpHover(Some(i)))
    .on_exit(Message::HelpHover(None))
    .into()
}

fn list_id()-> iced::widget::Id {
    iced::widget::Id::new("help-list")
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Item {
    pub keys: String,
    pub text: String,
    /// Command id, empty for built-in keys.
    pub id: &'static str,
}

#[derive(Debug)]
pub(super) struct Section {
    pub title: &'static str,
    pub items: Vec<Item>,
}

#[derive(Debug)]
pub(super) struct Help {
    query: String,
    sections: Vec<Section>,
    /// Row under the mouse (index over all shown rows).
    pub(super) hovered: Option<usize>,
}

/// The sections with only the items matching `query`: every word must
/// appear (case-insensitive) in the keys, description, id or section title.
pub(super) fn filter<'a>(
    sections: &'a [Section],
    query: &str,
) -> Vec<(&'static str, Vec<&'a Item>)> {
    let words: Vec<String> = query.split_whitespace().map(str::to_lowercase).collect();
    sections
        .iter()
        .filter_map(|s| {
            let items: Vec<&Item> = s
                .items
                .iter()
                .filter(|i| {
                    let hay = format!("{} {} {} {}", i.keys, i.text, i.id, s.title).to_lowercase();
                    words.iter().all(|w| hay.contains(w.as_str()))
                })
                .collect();
            (!items.is_empty()).then_some((s.title, items))
        })
        .collect()
}

/// All sections: the commands with their effective keys, then the
/// hard-coded keys.
pub(super) fn sections(keymap: &keymap::Keymap, users: &[(String, String, String)]) -> Vec<Section> {
    let bindings = keymap.bindings();
    let item = |cmd: Command| Item {
        keys: keymap::Keymap::keys_for(&bindings, cmd).join(", "),
        text: cmd.description().to_owned(),
        id: cmd.id(),
    };
    let fixed = |title, keys: &[(&str, &str)]| Section {
        title,
        items: keys
            .iter()
            .map(|(k, t)| Item {
                keys: (*k).to_owned(),
                text: (*t).to_owned(),
                id: "",
            })
            .collect(),
    };
    // The commands in the palette's groups (`palette::Group`).
    let mut out = vec![fixed(
        "Key bindings",
        &[("F10, Ctrl+,", "Every command below can be bound to other keys: the settings' Key bindings page (F10), or config.toml [keys] (Ctrl+,)")],
    )];
    for group in palette::Group::ALL.into_iter().filter(|&g| g != palette::Group::User) {
        let items: Vec<Item> = Command::ALL.iter().copied().filter(|&c| palette::group_of(c) == group).map(item).collect();
        if !items.is_empty() {
            out.push(Section { title: group.help_title(), items });
        }
    }
    if !users.is_empty() {
        out.push(Section {
            title: palette::Group::User.help_title(),
            items: users
                .iter()
                .map(|(label, run, keys)| Item { keys: keys.clone(), text: format!("{label} - {run}"), id: "" })
                .collect(),
        });
    }
    out.extend([
        fixed("Panels: typing and mouse", App::PANEL_KEYS),
        fixed("Directory hotlist (Ctrl+D)", App::HOTLIST_KEYS),
        fixed("Hotlist tree (left of the panels; turn it on in the settings, F10)", App::TREE_KEYS),
        fixed("Folder history list (Alt+Down)", App::HISTORY_KEYS),
        fixed("Command palette (Ctrl+Space)", App::PALETTE_KEYS),
        fixed("Viewer (F3)", App::VIEWER_KEYS),
        fixed("Multi-rename (Ctrl+M)", App::RENAME_KEYS),
        fixed("Compare files (Alt+F2)", App::DIFF_KEYS),
        fixed("Find files (Ctrl+F)", App::FIND_KEYS),
        fixed("Synchronize folders (Alt+Shift+F2)", App::SYNC_KEYS),
        fixed("Disk usage (Alt+Shift+F7)", App::DU_KEYS),
        fixed("Connect to server (Ctrl+F7)", App::CONNECT_KEYS),
        fixed("Built-in terminal (F9)", App::TERM_KEYS),
        fixed("Settings (F10)", App::SETTINGS_KEYS),
        fixed("\"Access denied\" question (after copy, move, delete, F7, F2)", App::ELEVATE_KEYS),
    ]);
    out
}

impl App {
    pub(super) fn open_help(&mut self) -> Task<Message> {
        self.leave_edits();
        self.ws.screen = Some(Screen::Help(Help {
            query: String::new(),
            hovered: None,
            sections: sections(&self.keymap, &palette::user_items(&self.user_cmds, &self.user_keys)),
        }));
        operation::snap_to(list_id(), RelativeOffset::START)
    }

    pub(super) fn help_key(
        &mut self,
        named: Option<Named>,
        key: &keyboard::Key,
        mods: keyboard::Modifiers,
        text: Option<&str>,
    ) -> Task<Message> {
        let page = (self.ws.window_height - HELP_CHROME_H).max(LINE);
        // The help key (F1 or whatever it is bound to) closes help again.
        let again = (named.is_some() || mods.control() || mods.alt())
            && self.keymap.command(key, mods) == Some(Command::Help);
        let Some(h) = self.ws.screen.help_mut() else {
            return Task::none();
        };
        // Rows shift when the filter or scroll position changes.
        h.hovered = None;
        let scroll = |y: f32| operation::scroll_by(list_id(), AbsoluteOffset { x: 0.0, y });
        let top = || operation::snap_to(list_id(), RelativeOffset::START);
        match named {
            Some(Named::Escape) if !h.query.is_empty() => {
                h.query.clear();
                return top();
            }
            Some(Named::Escape | Named::F1) => self.ws.screen = None,
            _ if again => self.ws.screen = None,
            Some(Named::Backspace) => {
                h.query.pop();
                return top();
            }
            Some(Named::ArrowDown) => return scroll(LINE),
            Some(Named::ArrowUp) => return scroll(-LINE),
            Some(Named::PageDown) => return scroll(page),
            Some(Named::PageUp) => return scroll(-page),
            Some(Named::Home) => return top(),
            Some(Named::End) => return operation::snap_to(list_id(), RelativeOffset::END),
            _ => {
                let plain = !mods.control() && !mods.alt() && !mods.logo();
                let typed =
                    text.filter(|t| plain && !t.is_empty() && !t.chars().any(char::is_control));
                if let (Some(t), keyboard::Key::Character(_) | keyboard::Key::Named(Named::Space)) =
                    (typed, key)
                {
                    h.query.push_str(t);
                    return top();
                }
            }
        }
        Task::none()
    }

    pub(super) fn help_view<'a>(&'a self, h: &'a Help) -> Element<'a, Message> {
        let colors = theme::c();
        let shown = filter(&h.sections, &h.query);
        let count: usize = shown.iter().map(|(_, items)| items.len()).sum();

        let query: Element<'a, Message> = if h.query.is_empty() {
            text("Type to filter").size(theme::SIZE_BODY).color(colors.muted).wrapping(Wrapping::None).into()
        } else {
            text(format!("{}|", h.query)).size(theme::SIZE_BODY).wrapping(Wrapping::None).into()
        };
        let search = container(query)
            .padding([5, 8])
            .width(Length::Fill)
            .max_width(320.0)
            .clip(true)
            .style(move |_: &Theme| container::Style {
                background: Some(colors.panel.into()),
                border: iced::Border {
                    color: colors.accent,
                    width: 1.0,
                    radius: 3.0.into(),
                },
                ..container::Style::default()
            });
        let header = container(
            row![
                text("Help: keys and features").size(theme::SIZE_TITLE).wrapping(Wrapping::None),
                search,
                hspace(Length::Fill),
                text(format!("{count} shown")).size(theme::SIZE_SMALL).color(colors.muted).wrapping(Wrapping::None),
            ]
            .spacing(theme::SPACING_LOOSE)
            .align_y(Alignment::Center),
        )
        .padding(theme::PAD_LOOSE)
        .style(filled(colors.header));

        let query_text = h.query.as_str();
        let hovered = h.hovered;
        let list = responsive(move |size| {
            let wide = size.width >= HIDE_ID_BELOW;
            let stacked = size.width < STACK_BELOW;
            let keys_w = if size.width >= NARROW_KEYS_BELOW { KEYS_W } else { KEYS_W_NARROW };
            let mut list = Column::new().spacing(theme::SPACING_TIGHT).padding(theme::PAD_NORMAL);
            if shown.is_empty() {
                list = list.push(
                    text(format!("Nothing matches \"{query_text}\""))
                        .size(theme::SIZE_BODY)
                        .color(colors.muted),
                );
            }
            let mut index = 0usize;
            for &(title, ref items) in &shown {
                list = list.push(container(text(title).size(theme::SIZE_HEAD).color(colors.accent)).padding([10, 0]));
                for &item in items.iter() {
                    let keys_el = |width: Length| -> Element<'_, Message> {
                        if item.keys.is_empty() {
                            text("(no key)").size(theme::SIZE_BODY).color(colors.muted).width(width).into()
                        } else {
                            let chips = item.keys.split(", ").map(|k| key_chip(k, colors));
                            container(
                                Row::with_children(chips)
                                    .spacing(theme::SPACING_TIGHT * 2.0)
                                    .align_y(Alignment::Center)
                                    .wrap(),
                            )
                            .width(width)
                            .into()
                        }
                    };
                    let i = index;
                    index += 1;
                    // Full-width row that tints under the mouse.
                    let hoverable = |content: Element<'a, Message>| hover_row(content, i, hovered == Some(i), colors);
                    if stacked {
                        list = list.push(hoverable(
                            column![
                                keys_el(Length::Shrink),
                                container(text(item.text.as_str()).size(theme::SIZE_BODY).width(Length::Fill)).padding([0, 12]),
                            ]
                            .padding([2, 0])
                            .into(),
                        ));
                        continue;
                    }
                    let mut line = row![
                        keys_el(Length::Fixed(keys_w)),
                        text(item.text.as_str()).size(theme::SIZE_BODY).width(Length::Fill),
                    ]
                    .spacing(12)
                    .padding([2, 0])
                    .align_y(Alignment::Center);
                    if wide {
                        line = line.push(text(item.id).size(theme::SIZE_SMALL).color(colors.muted).wrapping(Wrapping::None));
                    }
                    list = list.push(hoverable(line.into()));
                }
            }
            scrollbar::thin(list).auto_scroll(true).id(list_id()).height(Length::Fill).into()
        });
        let body = container(list)
            .width(Length::Fill)
            .height(Length::Fill)
            .style(filled(colors.panel));

        let version = text(concat!("RustCommander ", env!("CARGO_PKG_VERSION")))
            .size(theme::SIZE_SMALL)
            .color(colors.accent)
            .wrapping(Wrapping::None);
        const HINTS: &[theme::Hint] = &[
            (&[], "Type to filter"),
            (&["Backspace"], "edit"),
            (&["Esc"], "clear filter / close"),
            (&["↑↓", "PgUp", "PgDn", "Home", "End"], "scroll"),
        ];
        let footer = theme::key_hints_footer(
            HINTS,
            self.ws.window_width,
            170.0,
            theme::PAD_TIGHT,
            theme::SPACING_LOOSE,
            Some(version.into()),
        );

        container(column![header, body, footer])
            .width(Length::Fill)
            .height(Length::Fill)
            .style(filled(colors.bg))
            .into()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The command items of `all`, over every group's section.
    fn commands(all: &[Section]) -> Vec<&Item> {
        all.iter().filter(|s| s.title.starts_with("Commands: ")).flat_map(|s| &s.items).collect()
    }

    #[test]
    fn every_command_is_listed_once() {
        let all = sections(&keymap::Keymap::default(), &[]);
        let listed = commands(&all);
        assert_eq!(listed.len(), Command::ALL.len());
        let mut ids: Vec<&str> = listed.iter().map(|i| i.id).collect();
        ids.sort_unstable();
        ids.dedup();
        assert_eq!(ids.len(), Command::ALL.len());
        let help = listed.iter().find(|i| i.id == "cm_HelpIndex").unwrap();
        assert_eq!(help.keys, "F1");
        // In their groups: the terminal ones together.
        let term = all.iter().find(|s| s.title == "Commands: terminal").unwrap();
        assert!(term.items.iter().any(|i| i.id == Command::DropTerminal.id()));
        assert!(all
            .iter()
            .all(|s| !s.items.is_empty() && s.items.iter().all(|i| !i.text.is_empty())));
    }

    #[test]
    fn lists_user_commands_after_the_built_in_ones() {
        let users = [("User: Code".to_owned(), "code %P".to_owned(), "Ctrl+Alt+1".to_owned())];
        let all = sections(&keymap::Keymap::default(), &users);
        assert_eq!(commands(&all).len(), Command::ALL.len());
        let at = all.iter().position(|s| s.title.starts_with("User commands")).unwrap();
        assert!(all[at - 1].title.starts_with("Commands: "));
        assert_eq!(all[at].items[0].keys, "Ctrl+Alt+1");
        assert!(all[at].items[0].text.contains("code %P"));
    }

    #[test]
    fn filter_needs_every_word() {
        let all = sections(&keymap::Keymap::default(), &[]);
        let found = |q: &str| -> Vec<String> {
            filter(&all, q)
                .into_iter()
                .flat_map(|(_, items)| items.into_iter().map(|i| i.text.clone()))
                .collect()
        };
        assert_eq!(filter(&all, "").len(), all.len());
        assert_eq!(found("cm_copy f5"), ["Copy to the other panel"]);
        assert_eq!(found("cm_copytoclipboard"), ["Copy the files to the clipboard"]);
        assert_eq!(found("COPY f5"), ["Copy to the other panel"]);
        // Section titles match too: "viewer" lists all viewer keys.
        assert!(found("viewer hex").contains(&"Hex mode".to_owned()));
        assert!(found("zzzz").is_empty());
    }
}
