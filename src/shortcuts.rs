//! Default shortcuts and the saved overrides.

use std::collections::HashMap;

#[derive(Clone, Copy)]
pub struct ShortcutDef {
    pub id: &'static str,
    pub label: &'static str,
    pub keys: &'static str,
    pub display: &'static str,
}

pub const DEFAULTS: &[ShortcutDef] = &[
    ShortcutDef { id: "open", label: "Open", keys: "enter", display: "Enter" },
    ShortcutDef { id: "rename", label: "Rename", keys: "f2", display: "F2" },
    ShortcutDef { id: "new_folder", label: "New folder", keys: "ctrl-shift-n", display: "Ctrl+Shift+N" },
    ShortcutDef { id: "new_file", label: "New file", keys: "ctrl-alt-n", display: "Ctrl+Alt+N" },
    ShortcutDef { id: "copy", label: "Copy", keys: "ctrl-c", display: "Ctrl+C" },
    ShortcutDef { id: "cut", label: "Cut", keys: "ctrl-x", display: "Ctrl+X" },
    ShortcutDef { id: "paste", label: "Paste", keys: "ctrl-v", display: "Ctrl+V" },
    ShortcutDef { id: "copy_path", label: "Copy path", keys: "ctrl-shift-c", display: "Ctrl+Shift+C" },
    ShortcutDef { id: "trash", label: "Move to Trash", keys: "delete", display: "Delete" },
    ShortcutDef { id: "delete", label: "Delete permanently", keys: "shift-delete", display: "Shift+Delete" },
    ShortcutDef { id: "undo", label: "Undo", keys: "ctrl-z", display: "Ctrl+Z" },
    ShortcutDef { id: "redo", label: "Redo", keys: "ctrl-shift-z", display: "Ctrl+Shift+Z" },
    ShortcutDef { id: "select_all", label: "Select all", keys: "ctrl-a", display: "Ctrl+A" },
    ShortcutDef { id: "properties", label: "Properties", keys: "alt-enter", display: "Alt+Enter" },
    ShortcutDef { id: "back", label: "Go back", keys: "alt-left", display: "Alt+Left" },
    ShortcutDef { id: "forward", label: "Go forward", keys: "alt-right", display: "Alt+Right" },
    ShortcutDef { id: "up", label: "Go up", keys: "alt-up", display: "Alt+Up" },
    ShortcutDef { id: "refresh", label: "Refresh", keys: "f5", display: "F5" },
    ShortcutDef { id: "new_tab", label: "New tab", keys: "ctrl-t", display: "Ctrl+T" },
    ShortcutDef { id: "close_tab", label: "Close tab", keys: "ctrl-w", display: "Ctrl+W" },
    ShortcutDef { id: "search", label: "Search", keys: "ctrl-f", display: "Ctrl+F" },
    ShortcutDef { id: "address", label: "Address bar", keys: "ctrl-l", display: "Ctrl+L" },
    ShortcutDef { id: "palette", label: "Command palette", keys: "ctrl-shift-p", display: "Ctrl+Shift+P" },
    ShortcutDef { id: "terminal", label: "Open terminal", keys: "f4", display: "F4" },
    ShortcutDef { id: "split", label: "Split view", keys: "f3", display: "F3" },
    ShortcutDef { id: "folders", label: "Folders panel", keys: "f7", display: "F7" },
    ShortcutDef { id: "preview", label: "Preview", keys: "f11", display: "F11" },
    ShortcutDef { id: "hidden", label: "Hidden files", keys: "ctrl-h", display: "Ctrl+H" },
    ShortcutDef { id: "settings", label: "Settings", keys: "ctrl-,", display: "Ctrl+," },
    ShortcutDef { id: "quit", label: "Quit", keys: "ctrl-q", display: "Ctrl+Q" },
];

pub fn keys_for(overrides: &HashMap<String, String>, id: &str) -> String {
    overrides
        .get(id)
        .cloned()
        .or_else(|| DEFAULTS.iter().find(|d| d.id == id).map(|d| d.keys.to_string()))
        .unwrap_or_default()
}

pub fn conflict_for(overrides: &HashMap<String, String>, id: &str, keys: &str) -> Option<&'static str> {
    DEFAULTS.iter().find(|def| def.id != id && keys_for(overrides, def.id) == keys).map(|def| def.label)
}

pub fn display_for(overrides: &HashMap<String, String>, id: &str) -> String {
    let keys = keys_for(overrides, id);
    if let Some(def) = DEFAULTS.iter().find(|d| d.id == id && d.keys == keys) {
        return def.display.to_string();
    }
    keys.split('-')
        .map(|part| {
            let mut chars = part.chars();
            match chars.next() {
                Some(first) => format!("{}{}", first.to_uppercase(), chars.as_str()),
                None => String::new(),
            }
        })
        .collect::<Vec<_>>()
        .join("+")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn custom_shortcut_overrides_the_default() {
        let mut map = HashMap::new();
        map.insert("rename".into(), "ctrl-r".into());
        assert_eq!(keys_for(&map, "rename"), "ctrl-r");
        assert_eq!(keys_for(&map, "copy"), "ctrl-c");
        assert_eq!(binding_from_key(true, false, true, "n").as_deref(), Some("ctrl-shift-n"));
    }

    #[test]
    fn shortcut_conflict_names_the_other_command() {
        let mut map = HashMap::new();
        map.insert("rename".into(), "ctrl-c".into());
        assert_eq!(conflict_for(&map, "rename", "ctrl-c"), Some("Copy"));
        assert_eq!(conflict_for(&HashMap::new(), "rename", "f2"), None);
    }
}

pub fn binding_from_key(control: bool, alt: bool, shift: bool, key: &str) -> Option<String> {
    if matches!(key, "control" | "alt" | "shift" | "cmd" | "platform") {
        return None;
    }
    let mut parts = Vec::new();
    if control {
        parts.push("ctrl");
    }
    if alt {
        parts.push("alt");
    }
    if shift {
        parts.push("shift");
    }
    parts.push(key);
    Some(parts.join("-"))
}
