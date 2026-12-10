//! Keyboard shortcuts that can be changed: which key combinations run which
//! command. Stored in the settings file as lines like
//! `key.new_folder = Ctrl+Shift+N` (several combinations separated by commas).
//!
//! Copy, cut and paste are not here: the system reports those as editing
//! events rather than key presses, so they always stay on Ctrl+C / X / V.
//! Arrow keys, Home / End and type-to-jump are fixed as well.

use eframe::egui::{Key, Modifiers};

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Command {
    NewTab,
    CloseTab,
    NextTab,
    PrevTab,
    EditAddress,
    Search,
    SearchEverywhere,
    Refresh,
    Back,
    Forward,
    Up,
    Open,
    Properties,
    Recycle,
    DeletePermanently,
    Rename,
    SelectAll,
    NewFolder,
    ToggleHidden,
    Settings,
    Preview,
    Undo,
    Redo,
    ViewDetails,
    ViewIcons,
    ViewMap,
    FolderSizesHere,
    SplitView,
    SwitchPane,
    CopyToOtherPane,
    MoveToOtherPane,
    Terminal,
}

impl Command {
    pub const ALL: [Command; 32] = [
        Command::Open,
        Command::Back,
        Command::Forward,
        Command::Up,
        Command::Refresh,
        Command::EditAddress,
        Command::Search,
        Command::SearchEverywhere,
        Command::NewTab,
        Command::CloseTab,
        Command::NextTab,
        Command::PrevTab,
        Command::Rename,
        Command::NewFolder,
        Command::Recycle,
        Command::DeletePermanently,
        Command::SelectAll,
        Command::Undo,
        Command::Redo,
        Command::Properties,
        Command::Terminal,
        Command::Preview,
        Command::ViewDetails,
        Command::ViewIcons,
        Command::ViewMap,
        Command::FolderSizesHere,
        Command::SplitView,
        Command::SwitchPane,
        Command::CopyToOtherPane,
        Command::MoveToOtherPane,
        Command::ToggleHidden,
        Command::Settings,
    ];

    /// The name used in the settings file.
    pub fn id(self) -> &'static str {
        match self {
            Command::NewTab => "new_tab",
            Command::CloseTab => "close_tab",
            Command::NextTab => "next_tab",
            Command::PrevTab => "previous_tab",
            Command::EditAddress => "edit_address",
            Command::Search => "search",
            Command::SearchEverywhere => "search_everywhere",
            Command::Refresh => "refresh",
            Command::Back => "back",
            Command::Forward => "forward",
            Command::Up => "up",
            Command::Open => "open",
            Command::Properties => "properties",
            Command::Recycle => "delete",
            Command::DeletePermanently => "delete_permanently",
            Command::Rename => "rename",
            Command::SelectAll => "select_all",
            Command::NewFolder => "new_folder",
            Command::ToggleHidden => "toggle_hidden",
            Command::Settings => "settings",
            Command::Preview => "preview_pane",
            Command::Undo => "undo",
            Command::Redo => "redo",
            Command::ViewDetails => "view_details",
            Command::ViewIcons => "view_icons",
            Command::ViewMap => "view_map",
            Command::FolderSizesHere => "folder_sizes_here",
            Command::SplitView => "split_view",
            Command::SwitchPane => "switch_pane",
            Command::CopyToOtherPane => "copy_to_other_pane",
            Command::MoveToOtherPane => "move_to_other_pane",
            Command::Terminal => "terminal",
        }
    }

    /// The name shown in the settings screen.
    pub fn title(self) -> &'static str {
        match self {
            Command::NewTab => "New tab",
            Command::CloseTab => "Close tab",
            Command::NextTab => "Next tab",
            Command::PrevTab => "Previous tab",
            Command::EditAddress => "Edit the address",
            Command::Search => "Search this folder",
            Command::SearchEverywhere => "Search everywhere",
            Command::Refresh => "Refresh",
            Command::Back => "Back",
            Command::Forward => "Forward",
            Command::Up => "Up one level",
            Command::Open => "Open",
            Command::Properties => "Properties",
            Command::Recycle => "Delete (recycle bin)",
            Command::DeletePermanently => "Delete permanently",
            Command::Rename => "Rename",
            Command::SelectAll => "Select all",
            Command::NewFolder => "New folder",
            Command::ToggleHidden => "Show hidden items",
            Command::Settings => "Settings",
            Command::Preview => "Preview pane",
            Command::Undo => "Undo",
            Command::Redo => "Redo",
            Command::ViewDetails => "Details view",
            Command::ViewIcons => "Icon view",
            Command::ViewMap => "Size map",
            Command::FolderSizesHere => "Folder sizes in this folder, on or off",
            Command::SplitView => "Two panes",
            Command::SwitchPane => "Switch to the other pane",
            Command::CopyToOtherPane => "Copy to the other pane",
            Command::MoveToOtherPane => "Move to the other pane",
            Command::Terminal => "Open a terminal in this folder",
        }
    }

    /// Commands that still work while the cursor is in a text field (their
    /// combination must then include Ctrl or Alt, or be a function key, so
    /// that ordinary typing is never hijacked).
    pub fn works_while_typing(self) -> bool {
        matches!(
            self,
            Command::NewTab
                | Command::CloseTab
                | Command::NextTab
                | Command::PrevTab
                | Command::EditAddress
                | Command::Search
                | Command::SearchEverywhere
                | Command::Refresh
                | Command::Back
                | Command::Forward
                | Command::Up
                | Command::Settings
                | Command::SplitView
        )
    }

    fn defaults(self) -> &'static str {
        match self {
            Command::NewTab => "Ctrl+T",
            Command::CloseTab => "Ctrl+W",
            Command::NextTab => "Ctrl+Tab",
            Command::PrevTab => "Ctrl+Shift+Tab",
            Command::EditAddress => "Ctrl+L, Alt+D, F4",
            Command::Search => "Ctrl+F, Ctrl+E, F3",
            Command::SearchEverywhere => "Ctrl+Shift+F",
            Command::Refresh => "F5, Ctrl+R",
            Command::Back => "Alt+Left, Backspace",
            Command::Forward => "Alt+Right",
            Command::Up => "Alt+Up",
            Command::Open => "Enter",
            Command::Properties => "Alt+Enter",
            Command::Recycle => "Delete",
            Command::DeletePermanently => "Shift+Delete",
            Command::Rename => "F2",
            Command::SelectAll => "Ctrl+A",
            Command::NewFolder => "Ctrl+Shift+N",
            Command::ToggleHidden => "Ctrl+H",
            Command::Settings => "Ctrl+Comma",
            Command::Preview => "Space, Alt+P",
            Command::Undo => "Ctrl+Z",
            Command::Redo => "Ctrl+Y, Ctrl+Shift+Z",
            Command::ViewDetails => "Ctrl+1",
            Command::ViewIcons => "Ctrl+2",
            Command::ViewMap => "Ctrl+3",
            Command::FolderSizesHere => "Ctrl+Shift+S",
            Command::SplitView => "F8",
            Command::SwitchPane => "Tab",
            Command::CopyToOtherPane => "F6",
            Command::MoveToOtherPane => "Shift+F6",
            Command::Terminal => "Ctrl+Shift+T",
        }
    }
}

/// One key combination.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Combo {
    pub ctrl: bool,
    pub shift: bool,
    pub alt: bool,
    pub key: Key,
}

impl Combo {
    pub fn from_press(key: Key, m: Modifiers) -> Combo {
        Combo { ctrl: m.command || m.ctrl, shift: m.shift, alt: m.alt, key }
    }

    /// Reads "Ctrl+Shift+N", "Alt+Left", "F5", "Comma"...
    pub fn parse(text: &str) -> Option<Combo> {
        let mut combo = Combo { ctrl: false, shift: false, alt: false, key: Key::Enter };
        let mut key = None;
        for part in text.split('+').map(str::trim).filter(|p| !p.is_empty()) {
            match part.to_ascii_lowercase().as_str() {
                "ctrl" | "control" | "cmd" => combo.ctrl = true,
                "shift" => combo.shift = true,
                "alt" => combo.alt = true,
                "left" => key = Some(Key::ArrowLeft),
                "right" => key = Some(Key::ArrowRight),
                "up" => key = Some(Key::ArrowUp),
                "down" => key = Some(Key::ArrowDown),
                "del" => key = Some(Key::Delete),
                "esc" => key = Some(Key::Escape),
                _ => key = Some(Key::from_name(part).or_else(|| Key::from_name(&capitalised(part)))?),
            }
        }
        combo.key = key?;
        Some(combo)
    }

    pub fn label(self) -> String {
        let key = match self.key {
            Key::ArrowLeft => "Left".to_string(),
            Key::ArrowRight => "Right".to_string(),
            Key::ArrowUp => "Up".to_string(),
            Key::ArrowDown => "Down".to_string(),
            other => other.name().to_string(),
        };
        let mut out = String::new();
        for (on, name) in [(self.ctrl, "Ctrl+"), (self.alt, "Alt+"), (self.shift, "Shift+")] {
            if on {
                out.push_str(name);
            }
        }
        out + &key
    }

    /// Safe to honour while a text field has the keyboard.
    fn never_typed(self) -> bool {
        let function_key = self.key.name().starts_with('F') && self.key.name().len() > 1;
        self.ctrl || self.alt || function_key
    }
}

fn capitalised(text: &str) -> String {
    let mut chars = text.chars();
    match chars.next() {
        Some(first) => first.to_uppercase().collect::<String>() + &chars.as_str().to_lowercase(),
        None => String::new(),
    }
}

fn parse_list(text: &str) -> Vec<Combo> {
    text.split(',').filter_map(Combo::parse).collect()
}

#[derive(Clone, PartialEq, Debug)]
pub struct Keymap {
    bindings: Vec<(Command, Vec<Combo>)>,
}

impl Default for Keymap {
    fn default() -> Self {
        Keymap { bindings: Command::ALL.iter().map(|&c| (c, parse_list(c.defaults()))).collect() }
    }
}

impl Keymap {
    pub fn combos(&self, command: Command) -> &[Combo] {
        self.bindings.iter().find(|(c, _)| *c == command).map(|(_, v)| v.as_slice()).unwrap_or(&[])
    }

    /// "Ctrl+L, Alt+D, F4" (empty if nothing is bound).
    pub fn label(&self, command: Command) -> String {
        self.combos(command).iter().map(|c| c.label()).collect::<Vec<_>>().join(", ")
    }


    /// The command a key press runs, if any. While typing, only combinations
    /// that could never be text input are considered.
    pub fn command_for(&self, key: Key, modifiers: Modifiers, typing: bool) -> Option<Command> {
        let pressed = Combo::from_press(key, modifiers);
        self.bindings
            .iter()
            .find(|(command, combos)| combos.contains(&pressed) && (!typing || (command.works_while_typing() && pressed.never_typed())))
            .map(|(command, _)| *command)
    }

    /// Gives `command` exactly these combinations, taking them away from any
    /// other command that had them (one key press, one meaning).
    pub fn set(&mut self, command: Command, combos: Vec<Combo>) {
        for (other, theirs) in &mut self.bindings {
            if *other != command {
                theirs.retain(|c| !combos.contains(c));
            }
        }
        if let Some(slot) = self.bindings.iter_mut().find(|(c, _)| *c == command) {
            slot.1 = combos;
        }
    }

    /// Applies one `key.<id> = combos` line from the settings file.
    pub fn apply(&mut self, id: &str, value: &str) {
        if let Some(command) = Command::ALL.iter().copied().find(|c| c.id() == id) {
            self.set(command, parse_list(value));
        }
    }

    /// The lines to write to the settings file: only what differs from the defaults.
    pub fn changed_lines(&self) -> Vec<(String, String)> {
        let defaults = Keymap::default();
        self.bindings
            .iter()
            .filter(|(command, combos)| defaults.combos(*command) != combos.as_slice())
            .map(|(command, _)| (format!("key.{}", command.id()), self.label(*command)))
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_and_label() {
        let c = Combo::parse("ctrl + shift + n").unwrap();
        assert_eq!((c.ctrl, c.shift, c.alt, c.key), (true, true, false, Key::N));
        assert_eq!(c.label(), "Ctrl+Shift+N");
        assert_eq!(Combo::parse("Alt+Left").unwrap().label(), "Alt+Left");
        assert_eq!(Combo::parse("f5").unwrap().key, Key::F5);
        assert_eq!(Combo::parse("Ctrl+Comma").unwrap().key, Key::Comma);
        assert!(Combo::parse("Ctrl+").is_none());
        assert!(Combo::parse("Ctrl+Banana").is_none());
        // Every default parses, and labels read back to the same combination.
        for command in Command::ALL {
            let combos = parse_list(command.defaults());
            assert!(!combos.is_empty(), "{command:?}");
            for combo in combos {
                assert_eq!(Combo::parse(&combo.label()), Some(combo), "{command:?}");
            }
        }
    }

    #[test]
    fn lookup_and_typing() {
        let map = Keymap::default();
        let ctrl = Modifiers { ctrl: true, command: true, ..Default::default() };
        assert_eq!(map.command_for(Key::T, ctrl, false), Some(Command::NewTab));
        assert_eq!(map.command_for(Key::T, ctrl, true), Some(Command::NewTab));
        assert_eq!(map.command_for(Key::F2, Modifiers::NONE, false), Some(Command::Rename));
        // While typing: Backspace must not go back, and Ctrl+A belongs to the text field.
        assert_eq!(map.command_for(Key::Backspace, Modifiers::NONE, false), Some(Command::Back));
        assert_eq!(map.command_for(Key::Backspace, Modifiers::NONE, true), None);
        assert_eq!(map.command_for(Key::A, ctrl, true), None);
        assert_eq!(map.command_for(Key::Q, ctrl, false), None);
    }

    #[test]
    fn rebinding_moves_a_combination() {
        let mut map = Keymap::default();
        assert!(map.changed_lines().is_empty());
        map.apply("rename", "Ctrl+T");
        let ctrl = Modifiers { ctrl: true, command: true, ..Default::default() };
        assert_eq!(map.command_for(Key::T, ctrl, false), Some(Command::Rename));
        assert_eq!(map.command_for(Key::F2, Modifiers::NONE, false), None);
        assert_eq!(map.label(Command::NewTab), "");
        let lines = map.changed_lines();
        assert!(lines.contains(&("key.rename".to_string(), "Ctrl+T".to_string())));
        assert!(lines.contains(&("key.new_tab".to_string(), String::new())));

        // And the file form reads back to the same map.
        let mut again = Keymap::default();
        for (key, value) in &lines {
            again.apply(key.trim_start_matches("key."), value);
        }
        assert_eq!(again, map);
    }
}
