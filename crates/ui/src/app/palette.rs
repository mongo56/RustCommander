//! Command palette (Ctrl+Space, `cm_CommandPalette`): a small popup over the
//! panels to find any command by its description, id or keys and run it on
//! the active panel as if its key was pressed.
//!
//! With no query it opens on a short start view: the commands last run from
//! here, a few to start with, then every command in its group (`Group`),
//! the groups collapsed. Typing searches all commands except the ones that
//! only work inside a terminal (`terminal_only`); `@group words` searches one
//! group (those included), `@` alone lists every group open.

use super::*;
use crate::theme::{hspace};
use iced::widget::text::Wrapping;
use iced::widget::{button, column, container, row, text, Column};
use iced::{Alignment, Element, Length};

/// How many commands the palette remembers as recently run.
const RECENT_MAX: usize = 8;
/// Rows moved by PgUp / PgDn.
const PAGE: usize = 8;
/// Height of every row (even rows keep `popup_snap` right).
const ROW_H: f32 = 26.0;

/// The commands offered at the start, after the recent ones.
const START: [Command; 8] = [
    Command::FindFiles,
    Command::CompareDirs,
    Command::MultiRename,
    Command::Pack,
    Command::Connect,
    Command::DropTerminal,
    Command::Configuration,
    Command::Help,
];

/// What a command is about, for the palette's groups.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Group {
    Files,
    Navigation,
    Selection,
    View,
    Tools,
    Tabs,
    Terminal,
    Network,
    App,
    User,
}

impl Group {
    pub(super) const ALL: [Group; 10] = [
        Group::Files,
        Group::Navigation,
        Group::Selection,
        Group::View,
        Group::Tools,
        Group::Tabs,
        Group::Terminal,
        Group::Network,
        Group::App,
        Group::User,
    ];

    pub(super) fn name(self) -> &'static str {
        match self {
            Group::Files => "Files",
            Group::Navigation => "Navigation",
            Group::Selection => "Selection",
            Group::View => "View and sort",
            Group::Tools => "Tools",
            Group::Tabs => "Tabs",
            Group::Terminal => "Terminal",
            Group::Network => "Network",
            Group::App => "App",
            Group::User => "User commands",
        }
    }

    /// The F1 help's section title of the group's commands.
    pub(super) fn help_title(self) -> &'static str {
        match self {
            Group::Files => "Commands: files",
            Group::Navigation => "Commands: navigation",
            Group::Selection => "Commands: selection",
            Group::View => "Commands: view and sort",
            Group::Tools => "Commands: tools",
            Group::Tabs => "Commands: tabs",
            Group::Terminal => "Commands: terminal",
            Group::Network => "Commands: network",
            Group::App => "Commands: app",
            Group::User => "User commands (config.toml [[user_commands]], Ctrl+,)",
        }
    }

    /// The groups whose name starts with `prefix` (any case; empty: all).
    fn matching(prefix: &str) -> Vec<Group> {
        let prefix = prefix.to_lowercase();
        Group::ALL.into_iter().filter(|g| g.name().to_lowercase().starts_with(&prefix)).collect()
    }
}

/// The group of a built-in command (every command has one: a new command
/// doesn't compile until it is placed here).
pub(super) fn group_of(cmd: Command) -> Group {
    use Command::*;
    match cmd {
        Edit | EditNew | Copy | Move | CopyToClipboard | CutToClipboard | PasteFromClipboard | Rename | MultiRename
        | MakeDir | Undo | Pack | Unpack | Delete | DeletePermanent | SetAttrib | SplitFile | CombineFiles => Group::Files,
        CursorUp | CursorDown | PageUp | PageDown | CursorHome | CursorEnd | CursorLeft | CursorRight | CursorBy(_)
        | Open | GoParent | GoRoot | HistoryBack | HistoryForward | DirHistory | Hotlist | HotlistTree
        | HotlistTreeHideLeft | SwitchPanel | SyncOtherPanel => Group::Navigation,
        ToggleSelect { .. } | SelectAll | DeselectAll => Group::Selection,
        Refresh | ToggleHidden | Thumbnails | QuickFilter | SortBy(_) | View | QuickView | CountDirSizes | BranchView => {
            Group::View
        }
        CompareDirs | CompareDirsOptions | SyncFolders | CompareFiles | CalcChecksum | VerifyChecksum | FindFiles
        | DiskUsage => Group::Tools,
        NewTab | CloseTab | NextTab | PrevTab | OpenInNewTab => Group::Tabs,
        InternalTerminal | DropTerminal | ToggleTerminal | NewTerminal | NextTerminal | PrevTerminal | CloseTerminal
        | TerminalFolderToPanel | SendFolderToTerminal | SplitTerminalRight | SplitTerminalDown | FocusTerminalLeft
        | FocusTerminalRight | FocusTerminalUp | FocusTerminalDown | MoveTerminalLeft | MoveTerminalRight
        | MoveTerminalUp | MoveTerminalDown | ZoomTerminalPane | TerminalZoomIn | TerminalZoomOut | TerminalZoomReset
        | Terminal => Group::Terminal,
        Connect | Disconnect | Network => Group::Network,
        EditConfig | Configuration | CommandPalette | Help | CheckForUpdates | Quit => Group::App,
    }
}

/// `cmds` in group order (`Group::ALL`), keeping their order within a group.
pub(super) fn by_group(cmds: impl IntoIterator<Item = Command>) -> Vec<Command> {
    let mut cmds: Vec<Command> = cmds.into_iter().collect();
    cmds.sort_by_key(|&c| Group::ALL.iter().position(|&g| g == group_of(c)));
    cmds
}

/// Commands that only do something inside a terminal (its split panes): the
/// palette opens over the panels, so a plain search leaves them out (the
/// Terminal group and `@terminal` still list them).
fn terminal_only(cmd: Command) -> bool {
    use Command::*;
    matches!(
        cmd,
        CloseTerminal
            | SplitTerminalRight
            | SplitTerminalDown
            | FocusTerminalLeft
            | FocusTerminalRight
            | FocusTerminalUp
            | FocusTerminalDown
            | MoveTerminalLeft
            | MoveTerminalRight
            | MoveTerminalUp
            | MoveTerminalDown
            | ZoomTerminalPane
    )
}

/// A command's short name: its description up to the first `: ` or ` (`
/// (`Quick filter: show only...` -> `Quick filter`).
fn short_name(desc: &str) -> &str {
    let cut = [desc.find(": "), desc.find(" (")].into_iter().flatten().min();
    cut.map_or(desc, |i| &desc[..i])
}

/// A row of the palette.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Line {
    /// A section title (not selectable): Recent, Start here, All commands, a group.
    Section(&'static str),
    /// A group of the start view: its command count, and whether it is open.
    Heading(Group, usize, bool),
    /// A command: an index into `items`, then into `users` (from `items.len()`).
    Item(usize),
}

impl Line {
    fn selectable(self) -> bool {
        !matches!(self, Line::Section(_))
    }
}

/// Palette state: the commands offered with their keys (taken when it
/// opens), the query, the groups opened and the rows shown.
#[derive(Debug)]
pub(super) struct Palette {
    query: String,
    items: Vec<(Command, String)>,
    /// The user commands, listed after `items` (`Line::Item` indexes continue
    /// from `items.len()`): label, run line, keys.
    users: Vec<(String, String, String)>,
    /// Groups opened in the start view.
    open: Vec<Group>,
    pub lines: Vec<Line>,
    /// Index into `lines` (a selectable one, if any).
    pub selected: usize,
}

/// Every command but the palette itself, with its effective keys.
pub(super) fn items(keymap: &keymap::Keymap) -> Vec<(Command, String)> {
    let bindings = keymap.bindings();
    Command::ALL
        .iter()
        .copied()
        .filter(|&c| c != Command::CommandPalette)
        .map(|c| (c, keymap::Keymap::keys_for(&bindings, c).join(", ")))
        .collect()
}

/// The user commands as palette rows: "User: name", the run line, the keys.
pub(super) fn user_items(
    cmds: &[crate::config::UserCommand],
    keys: &std::collections::HashMap<String, usize>,
) -> Vec<(String, String, String)> {
    cmds.iter()
        .enumerate()
        .map(|(i, c)| {
            let mut names: Vec<String> =
                keys.iter().filter(|(_, &n)| n == i).map(|(k, _)| keymap::display_key(k)).collect();
            names.sort();
            (format!("User: {}", c.name), c.run.clone(), names.join(", "))
        })
        .collect()
}

/// The indexes of the user commands matching `query` (every word in the
/// label, run line or keys), in their order.
pub(super) fn rank_users(query: &str, users: &[(String, String, String)]) -> Vec<usize> {
    let words: Vec<String> = query.split_whitespace().map(str::to_lowercase).collect();
    (0..users.len())
        .filter(|&i| {
            let (label, run, keys) = &users[i];
            let hay = format!("{label} {run} {keys}").to_lowercase();
            words.iter().all(|w| hay.contains(w.as_str()))
        })
        .collect()
}

/// The rows for `query`: the start view (empty), one or more groups
/// (`@group words`), or the search results (built-in, then user commands).
fn lines(
    query: &str,
    items: &[(Command, String)],
    users: &[(String, String, String)],
    recent: &[Command],
    open: &[Group],
) -> Vec<Line> {
    let user_lines = |found: Vec<usize>| found.into_iter().map(|i| Line::Item(items.len() + i));
    let index_of = |cmd: Command| items.iter().position(|(c, _)| *c == cmd);
    let in_group = |g: Group| -> Vec<usize> {
        match g {
            Group::User => (items.len()..items.len() + users.len()).collect(),
            _ => (0..items.len()).filter(|&i| group_of(items[i].0) == g).collect(),
        }
    };
    let query = query.trim_start();
    if let Some(rest) = query.strip_prefix('@') {
        // `@group words`: the groups starting so, each with its matches.
        let (name, words) = rest.split_once(' ').unwrap_or((rest, ""));
        let mut out = Vec::new();
        for g in Group::matching(name) {
            let found: Vec<usize> = match g {
                Group::User => rank_users(words, users).into_iter().map(|i| items.len() + i).collect(),
                _ => rank(words, items, recent).into_iter().filter(|&i| group_of(items[i].0) == g).collect(),
            };
            if !found.is_empty() {
                out.push(Line::Section(g.name()));
                out.extend(found.into_iter().map(Line::Item));
            }
        }
        return out;
    }
    if !query.trim().is_empty() {
        let found = rank(query, items, recent).into_iter().filter(|&i| !terminal_only(items[i].0));
        return found.map(Line::Item).chain(user_lines(rank_users(query, users))).collect();
    }
    let mut out = Vec::new();
    let recent: Vec<usize> = recent.iter().filter_map(|&c| index_of(c)).collect();
    if !recent.is_empty() {
        out.push(Line::Section("Recent"));
        out.extend(recent.iter().map(|&i| Line::Item(i)));
    }
    out.push(Line::Section("Start here"));
    out.extend(START.iter().filter_map(|&c| index_of(c)).filter(|i| !recent.contains(i)).map(Line::Item));
    out.push(Line::Section("All commands"));
    for g in Group::ALL {
        let members = in_group(g);
        if members.is_empty() {
            continue;
        }
        let is_open = open.contains(&g);
        out.push(Line::Heading(g, members.len(), is_open));
        if is_open {
            out.extend(members.into_iter().map(Line::Item));
        }
    }
    out
}

/// Whether `hay[i..]` starts a word: the start, after a non-letter, or a
/// capital after a lower-case letter (`MkDir`).
fn word_start(hay: &str, i: usize) -> bool {
    let mut before = hay[..i].chars().rev();
    let Some(prev) = before.next() else { return true };
    let here = hay[i..].chars().next().unwrap_or(' ');
    !prev.is_alphanumeric() || prev.is_lowercase() && here.is_uppercase()
}

/// How well one lower-case query word matches a command (lower is better),
/// `None` if it doesn't: 0 = a whole key (`f7`) or the start of the
/// description or id, 1 = the start of a word in them, 2 = anywhere.
pub(super) fn word_score(word: &str, cmd: Command, keys: &str) -> Option<u32> {
    let id = cmd.id().strip_prefix("cm_").unwrap_or(cmd.id());
    let texts = [cmd.description(), id, keys];
    if keys.split(", ").any(|k| k.eq_ignore_ascii_case(word)) {
        return Some(0);
    }
    let mut best = None;
    for hay in texts {
        let lower = hay.to_lowercase();
        // Lower-casing keeps byte offsets for the ASCII text used here; skip
        // a match whose offset isn't a boundary in the original.
        for (i, _) in lower.match_indices(word) {
            let score = match i {
                0 => 0,
                _ if hay.is_char_boundary(i) && word_start(hay, i) => 1,
                _ => 2,
            };
            best = Some(best.map_or(score, |b: u32| b.min(score)));
        }
    }
    best
}

/// The indexes of `items` matching `query` (every word somewhere in the
/// description, id or keys), best first: by summed word scores, then
/// recently run, then the usual order. An empty query lists all, recently
/// run first.
pub(super) fn rank(query: &str, items: &[(Command, String)], recent: &[Command]) -> Vec<usize> {
    let words: Vec<String> = query.split_whitespace().map(str::to_lowercase).collect();
    let mut found: Vec<(u32, usize, usize)> = items
        .iter()
        .enumerate()
        .filter_map(|(i, (cmd, keys))| {
            let score = words.iter().try_fold(0, |sum, w| word_score(w, *cmd, keys).map(|s| sum + s))?;
            let recency = recent.iter().position(|c| c == cmd).unwrap_or(usize::MAX);
            Some((score, recency, i))
        })
        .collect();
    found.sort_unstable();
    found.into_iter().map(|(_, _, i)| i).collect()
}

/// The selectable row `delta` steps from `from` (around), or `from`.
fn step(lines: &[Line], from: usize, delta: isize) -> usize {
    let n = lines.len() as isize;
    let mut at = from as isize;
    for _ in 0..n {
        at = (at + delta).rem_euclid(n.max(1));
        if lines[at as usize].selectable() {
            return at as usize;
        }
    }
    from
}

/// The first selectable row at or after `from`, else the last one before it.
fn selectable_near(lines: &[Line], from: usize) -> usize {
    (from..lines.len())
        .find(|&i| lines[i].selectable())
        .or_else(|| (0..from.min(lines.len())).rev().find(|&i| lines[i].selectable()))
        .unwrap_or(0)
}

impl App {
    /// Keys of `palette_key`, for the F1 help. Keep in sync.
    pub(super) const PALETTE_KEYS: &'static [(&'static str, &'static str)] = &[
        ("Typing, Backspace", "Find a command by description, id or key (F7, Ctrl+Q); recently run first. Commands that only work inside a terminal are left out"),
        ("@group words", "Search one group (@term zoom, @files); @ alone lists every group"),
        ("Up, Down, PgUp, PgDn, Home, End", "Pick a command or a group"),
        ("Right, Left (a group)", "Open / close the group (Enter or a click toggles it)"),
        ("Enter, click", "Run the command on the active panel, as its key would"),
        ("Esc, Ctrl+Space", "Close"),
    ];

    pub(super) fn open_palette(&mut self) -> Task<Message> {
        self.leave_edits();
        let items = items(&self.keymap);
        let users = user_items(&self.user_cmds, &self.user_keys);
        let lines = lines("", &items, &users, &self.recent_commands, &[]);
        let selected = selectable_near(&lines, 0);
        self.dialog = Some(Dialog::Palette(Palette { query: String::new(), items, users, open: Vec::new(), lines, selected }));
        self.popup_snap()
    }

    /// Rebuilds the rows after the query or the open groups changed;
    /// `keep`: select this group's heading again (else the first row).
    fn palette_rebuild(&mut self, keep: Option<Group>) {
        let Some(Dialog::Palette(p)) = &mut self.dialog else { return };
        p.lines = lines(&p.query, &p.items, &p.users, &self.recent_commands, &p.open);
        let heading = keep.and_then(|g| p.lines.iter().position(|l| matches!(l, Line::Heading(h, ..) if *h == g)));
        p.selected = heading.unwrap_or_else(|| selectable_near(&p.lines, 0));
    }

    /// Opens (`Some(true)`), closes or toggles (`None`) group `g`.
    fn palette_group(&mut self, g: Group, open: Option<bool>) {
        let Some(Dialog::Palette(p)) = &mut self.dialog else { return };
        let is_open = p.open.contains(&g);
        match open.unwrap_or(!is_open) {
            true if !is_open => p.open.push(g),
            false => p.open.retain(|&o| o != g),
            _ => return,
        }
        self.palette_rebuild(Some(g));
    }

    /// The open group the selected command row sits in (start view).
    fn palette_group_of_selected(&self) -> Option<Group> {
        let Some(Dialog::Palette(p)) = &self.dialog else { return None };
        if !matches!(p.lines.get(p.selected), Some(Line::Item(_))) {
            return None;
        }
        p.lines[..p.selected].iter().rev().find_map(|l| match l {
            Line::Heading(g, _, true) => Some(Some(*g)),
            Line::Section(_) | Line::Heading(..) => Some(None),
            Line::Item(_) => None,
        })?
    }

    pub(super) fn palette_key(
        &mut self,
        named: Option<Named>,
        key: &keyboard::Key,
        mods: keyboard::Modifiers,
        text: Option<&str>,
    ) -> Task<Message> {
        let again = self.keymap.command(key, mods) == Some(Command::CommandPalette);
        let in_group = self.palette_group_of_selected();
        let Some(Dialog::Palette(p)) = &mut self.dialog else { return Task::none() };
        let heading = match p.lines.get(p.selected) {
            Some(Line::Heading(g, _, open)) => Some((*g, *open)),
            _ => None,
        };
        let any = p.lines.iter().any(|l| l.selectable());
        match named {
            _ if again => self.dialog = None,
            Some(Named::Escape) => self.dialog = None,
            Some(Named::Enter) => {
                let selected = p.selected;
                return self.palette_pick(selected);
            }
            Some(Named::ArrowRight) if heading.is_some() => {
                if let Some((g, _)) = heading {
                    self.palette_group(g, Some(true));
                }
            }
            Some(Named::ArrowLeft) if heading.is_some_and(|(_, open)| open) || in_group.is_some() => {
                if let Some(g) = heading.map(|(g, _)| g).or(in_group) {
                    self.palette_group(g, Some(false));
                }
            }
            Some(Named::ArrowUp) if any => p.selected = step(&p.lines, p.selected, -1),
            Some(Named::ArrowDown) if any => p.selected = step(&p.lines, p.selected, 1),
            Some(Named::PageUp) if any => {
                let to = p.selected.saturating_sub(PAGE);
                p.selected = if p.lines[to].selectable() { to } else { step(&p.lines, to, 1) };
            }
            Some(Named::PageDown) if any => {
                let to = (p.selected + PAGE).min(p.lines.len() - 1);
                p.selected = if p.lines[to].selectable() { to } else { step(&p.lines, to, -1) };
            }
            Some(Named::Home) if any => p.selected = selectable_near(&p.lines, 0),
            Some(Named::End) if any => p.selected = step(&p.lines, 0, -1),
            Some(Named::Backspace) => {
                p.query.pop();
                self.palette_rebuild(None);
            }
            _ => {
                // AltGr (Ctrl+Alt on Windows) types too: @ on many layouts.
                let plain = mods.control() == mods.alt() && !mods.logo();
                if let Some(t) = text.filter(|t| plain && !t.is_empty() && !t.chars().any(char::is_control)) {
                    p.query.push_str(t);
                    self.palette_rebuild(None);
                }
            }
        }
        Task::none()
    }

    /// Row `i` was picked: a command runs on the active panel (closing the
    /// palette; remembered as recently run), a group opens or closes.
    pub(super) fn palette_pick(&mut self, i: usize) -> Task<Message> {
        let Some(Dialog::Palette(p)) = &mut self.dialog else { return Task::none() };
        let j = match p.lines.get(i) {
            Some(Line::Item(j)) => *j,
            Some(&Line::Heading(g, ..)) => {
                p.selected = i;
                self.palette_group(g, None);
                return self.popup_snap();
            }
            _ => return Task::none(),
        };
        if j >= p.items.len() {
            let user = j - p.items.len();
            self.dialog = None;
            return self.run_user(user);
        }
        let (cmd, _) = p.items[j];
        self.dialog = None;
        self.recent_commands.retain(|&c| c != cmd);
        self.recent_commands.insert(0, cmd);
        self.recent_commands.truncate(RECENT_MAX);
        self.save_session();
        self.run(cmd)
    }

    pub(super) fn palette_view<'a>(&'a self, p: &'a Palette) -> Element<'a, Message> {
        let colors = theme::c();
        let total = p.items.len() + p.users.len();
        let query: Element<'a, Message> = if p.query.is_empty() {
            text(format!("Type to search {total} commands \u{b7} @group to search one")).size(13).color(colors.muted).into()
        } else {
            text(format!("{}|", p.query)).size(13).into()
        };
        let search = container(query).padding([6, 8]).width(Length::Fill).style(move |_: &Theme| container::Style {
            background: Some(colors.panel.into()),
            border: iced::Border { color: colors.accent, width: 1.0, radius: 3.0.into() },
            ..container::Style::default()
        });

        let start_view = p.query.trim().is_empty();
        let searching = !start_view && !p.query.trim_start().starts_with('@');
        let mut list = Column::new();
        let mut indent = false;
        for (n, line) in p.lines.iter().enumerate() {
            let selected = n == p.selected;
            let row_el: Element<'a, Message> = match *line {
                Line::Section(title) => {
                    indent = false;
                    container(
                        text(title.to_uppercase())
                            .size(10)
                            .color(colors.muted)
                            .font(iced::Font { weight: iced::font::Weight::Bold, ..iced::Font::DEFAULT }),
                    )
                    .padding([0, 8])
                    .height(Length::Fixed(ROW_H))
                    .align_y(iced::alignment::Vertical::Bottom)
                    .into()
                }
                Line::Heading(g, count, open) => {
                    indent = open;
                    let content = row![
                        // Advanced shaping: the default font has no triangles, a fallback font does.
                        text(if open { "\u{25be}" } else { "\u{25b8}" })
                            .size(12)
                            .color(colors.muted)
                            .shaping(iced::widget::text::Shaping::Advanced),
                        text(g.name()).size(13).width(Length::Fill),
                        text(format!("{count}")).size(11).color(colors.muted),
                    ]
                    .spacing(8)
                    .align_y(Alignment::Center);
                    button(content)
                        .on_press(Message::PalettePick(n))
                        .width(Length::Fill)
                        .height(Length::Fixed(ROW_H))
                        .padding([4, 8])
                        .style(theme::suggestion(selected))
                        .into()
                }
                Line::Item(i) => {
                    let (name, keys, tag) = match p.items.get(i) {
                        Some((cmd, keys)) => (short_name(cmd.description()).to_owned(), keys.as_str(), group_of(*cmd).name()),
                        None => {
                            let (label, _, keys) = &p.users[i - p.items.len()];
                            (label.clone(), keys.as_str(), Group::User.name())
                        }
                    };
                    let mut content = row![
                        text(name).size(13).width(Length::Fill).wrapping(Wrapping::None),
                        text(keys).size(12).color(colors.dir).wrapping(Wrapping::None),
                    ]
                    .spacing(10)
                    .align_y(Alignment::Center);
                    if searching {
                        content = content.push(
                            container(text(tag).size(11).color(colors.muted).wrapping(Wrapping::None))
                                .width(Length::Fixed(90.0))
                                .align_x(iced::alignment::Horizontal::Right),
                        );
                    }
                    let left = if indent { 26.0 } else { 8.0 };
                    button(container(content).clip(true))
                        .on_press(Message::PalettePick(n))
                        .width(Length::Fill)
                        .height(Length::Fixed(ROW_H))
                        .padding(iced::Padding { top: 4.0, right: 8.0, bottom: 4.0, left })
                        .style(theme::suggestion(selected))
                        .into()
                }
            };
            list = list.push(row_el);
        }
        let body: Element<'a, Message> = if p.lines.is_empty() {
            let msg = match p.query.trim_start().strip_prefix('@') {
                Some(rest) if Group::matching(rest.split(' ').next().unwrap_or("")).is_empty() => {
                    let names: Vec<&str> = Group::ALL.iter().map(|g| g.name()).collect();
                    format!("No group starts so; groups: {}", names.join(", "))
                }
                _ => format!("No command matches \"{}\"", p.query.trim()),
            };
            text(msg).size(13).color(colors.muted).into()
        } else {
            container(scrollbar::thin(list).id(hotlist::popup_list_id()))
                .max_height((self.window_height - 260.0).clamp(120.0, 420.0))
                .into()
        };
        // What the selected row is: the full description and id, or what a group holds.
        let details = match p.lines.get(p.selected) {
            Some(Line::Item(i)) => match p.items.get(*i) {
                Some((cmd, _)) => format!("{} \u{b7} {}", cmd.description(), cmd.id()),
                None => p.users.get(i - p.items.len()).map(|(_, run, _)| format!("Runs: {run}")).unwrap_or_default(),
            },
            Some(Line::Heading(g, count, open)) => {
                let verb = if *open { "\u{2190} or Enter hides" } else { "\u{2192} or Enter shows" };
                format!("{verb} the {count} commands of {}", g.name())
            }
            _ => String::new(),
        };
        let details = container(text(details).size(12).color(colors.muted))
            .height(Length::Fixed(34.0))
            .width(Length::Fill)
            .clip(true);
        let count = if start_view { format!("{total} commands") } else { format!("{} found", p.lines.iter().filter(|l| matches!(l, Line::Item(_))).count()) };
        let header = row![text("Command palette").size(16), hspace(Length::Fill), text(count).size(12).color(colors.muted)]
            .align_y(Alignment::Center);
        const HINTS: &[theme::Hint] = &[
            (&["Enter"], "run"),
            (&["\u{2191}\u{2193}"], "pick"),
            (&["\u{2192}\u{2190}"], "open / close group"),
            (&["@"], "group"),
            (&["Esc"], "close"),
        ];
        let hint = theme::key_hints_row(HINTS, 568.0);
        let content = column![header, search, body, details, hint].spacing(10);
        container(content).padding(16).width(Length::Fixed(600.0)).style(theme::dialog).into()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ranked(query: &str, recent: &[Command]) -> Vec<Command> {
        let items = items(&keymap::Keymap::default());
        rank(query, &items, recent).into_iter().map(|i| items[i].0).collect()
    }

    /// The commands of `lines`, and the section / heading titles as `#title`.
    fn shown(query: &str, recent: &[Command], open: &[Group]) -> Vec<String> {
        let items = items(&keymap::Keymap::default());
        lines(query, &items, &[], recent, open)
            .into_iter()
            .map(|l| match l {
                Line::Section(t) => format!("#{t}"),
                Line::Heading(g, n, open) => format!("#{}{} {n}", if open { "-" } else { "+" }, g.name()),
                Line::Item(i) => items[i].0.id().to_owned(),
            })
            .collect()
    }

    #[test]
    fn offers_every_command_but_itself() {
        let all = ranked("", &[]);
        assert_eq!(all.len(), Command::ALL.len() - 1);
        assert!(!all.contains(&Command::CommandPalette));
        assert_eq!(all[0], Command::ALL[0]);
    }

    #[test]
    fn recent_commands_come_first() {
        let all = ranked("", &[Command::MakeDir, Command::Copy]);
        assert_eq!(all[..2], [Command::MakeDir, Command::Copy]);
        assert_eq!(all.len(), Command::ALL.len() - 1);
        // Among equal matches too.
        let size = Command::SortBy(rc_core::SortKey::Size);
        let sorts = ranked("sort", &[size]);
        assert_eq!(sorts[0], size);
    }

    #[test]
    fn prefix_and_word_starts_rank_higher() {
        // The id starts with it.
        assert_eq!(ranked("mkdir", &[])[0], Command::MakeDir);
        // A whole key beats a key containing it (Shift+F5).
        assert_eq!(ranked("f5", &[])[0], Command::Copy);
        assert_eq!(ranked("ctrl+q", &[])[0], Command::Quit);
        assert_eq!(ranked("tab", &[])[0], Command::SwitchPanel);
        // Start of the description before a word inside another one.
        let copy = ranked("copy", &[]);
        assert_eq!(copy[0], Command::Copy);
        // Every word must match.
        assert_eq!(ranked("new tab", &[])[0], Command::NewTab);
        assert!(ranked("zzzz", &[]).is_empty());
        assert!(ranked("COPY", &[]).contains(&Command::Copy));
    }

    #[test]
    fn start_view_is_short_with_groups_closed() {
        let start = shown("", &[Command::Copy], &[]);
        assert_eq!(start[..3], ["#Recent", "cm_Copy", "#Start here"]);
        assert!(start.contains(&"cm_SearchFor".to_owned()) || start.contains(&Command::FindFiles.id().to_owned()));
        let all = start.iter().position(|s| s == "#All commands").unwrap();
        // Only the group headings after it, every built-in command counted once.
        let headings = &start[all + 1..];
        assert!(headings.iter().all(|h| h.starts_with("#+")), "{headings:?}");
        let counted: usize = headings.iter().map(|h| h.rsplit(' ').next().unwrap().parse::<usize>().unwrap()).sum();
        assert_eq!(counted, Command::ALL.len() - 1);
        // A recent command isn't offered twice.
        let start = shown("", &[Command::FindFiles], &[]);
        assert_eq!(start.iter().filter(|s| *s == Command::FindFiles.id()).count(), 1);
        // An open group lists its commands under its heading.
        let open = shown("", &[], &[Group::Tabs]);
        let at = open.iter().position(|s| s.starts_with("#-Tabs")).unwrap();
        assert_eq!(open[at + 1], Command::NewTab.id());
    }

    #[test]
    fn search_leaves_terminal_pane_commands_to_the_group() {
        let found = shown("terminal", &[], &[]);
        assert!(found.contains(&Command::NewTerminal.id().to_owned()));
        assert!(!found.contains(&Command::FocusTerminalLeft.id().to_owned()));
        // @group: that group only, terminal pane commands included.
        let group = shown("@term focus", &[], &[]);
        assert_eq!(group[0], "#Terminal");
        assert!(group.contains(&Command::FocusTerminalLeft.id().to_owned()));
        assert!(group[1..].iter().all(|id| group_of(Command::from_id(id).unwrap()) == Group::Terminal));
        // @ alone: every group, all open.
        let every = shown("@", &[], &[]);
        assert_eq!(every.iter().filter(|s| s.starts_with('#')).count(), Group::ALL.len() - 1);
        assert_eq!(every.iter().filter(|s| !s.starts_with('#')).count(), Command::ALL.len() - 1);
        assert!(shown("@zzz", &[], &[]).is_empty());
    }

    #[test]
    fn short_names() {
        assert_eq!(short_name("Quick filter: show only entries matching typed text"), "Quick filter");
        assert_eq!(short_name("Bigger text in this terminal, or in the file panels (font size +1)"), "Bigger text in this terminal, or in the file panels");
        assert_eq!(short_name("Copy to the other panel"), "Copy to the other panel");
    }

    #[test]
    fn moving_skips_section_titles() {
        let lines = [Line::Section("A"), Line::Item(0), Line::Section("B"), Line::Heading(Group::Files, 3, false)];
        assert_eq!(selectable_near(&lines, 0), 1);
        assert_eq!(step(&lines, 1, 1), 3);
        assert_eq!(step(&lines, 3, 1), 1);
        assert_eq!(step(&lines, 1, -1), 3);
    }

    #[test]
    fn user_commands_follow_the_built_in_ones() {
        let users = vec![
            ("User: Code".to_owned(), "code %P".to_owned(), "Ctrl+Alt+1".to_owned()),
            ("User: Hash".to_owned(), "sha %F".to_owned(), String::new()),
        ];
        let items = items(&keymap::Keymap::default());
        let n = items.len();
        assert_eq!(lines("user hash", &items, &users, &[], &[]), [Line::Item(n + 1)]);
        assert_eq!(lines("ctrl+alt+1", &items, &users, &[], &[]), [Line::Item(n)]);
        assert_eq!(rank_users("%f", &users), [1]);
        // Their own group in the start view.
        let start = lines("", &items, &users, &[], &[Group::User]);
        let at = start.iter().position(|l| matches!(l, Line::Heading(Group::User, 2, true))).unwrap();
        assert_eq!(start[at + 1..], [Line::Item(n), Line::Item(n + 1)]);
    }

    #[test]
    fn word_scores() {
        assert_eq!(word_score("mkdir", Command::MakeDir, "F7"), Some(0));
        assert_eq!(word_score("f7", Command::MakeDir, "F7"), Some(0));
        assert_eq!(word_score("dir", Command::MakeDir, "F7"), Some(1)); // MkDir
        assert_eq!(word_score("kdi", Command::MakeDir, "F7"), Some(2));
        assert_eq!(word_score("zz", Command::MakeDir, "F7"), None);
    }
}
