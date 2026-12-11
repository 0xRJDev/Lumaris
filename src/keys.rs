// Key bindings: commands with default keys, changeable in ~/.config/lumaris/keys.conf.
// The digits 1..9 always start a slideshow (Ctrl: tenths of a second).
use std::path::PathBuf;
use std::sync::{OnceLock, RwLock};

use winit::keyboard::{Key, ModifiersState, NamedKey};

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Command {
    Next,
    Previous,
    First,
    Last,
    ZoomIn,
    ZoomOut,
    ToggleFit,
    Slideshow,
    Fit,
    FitScreen,
    ActualSize,
    PanLeft,
    PanRight,
    PanUp,
    PanDown,
    RotateRight,
    RotateLeft,
    FlipHorizontal,
    FlipVertical,
    FullScreen,
    CopyImage,
    CopyPath,
    ImageInfo,
    NavigationPanel,
    Settings,
    Help,
    Open,
    OpenFolder,
    Trash,
    Wallpaper,
    Close,
    Quit,
}

use Command::*;

/// command, name in keys.conf, description (help), default keys
pub const COMMANDS: &[(Command, &str, &str, &[&str])] = &[
    (Next, "Next", "Next image", &["Right", "PageDown"]),
    (Previous, "Previous", "Previous image", &["Left", "PageUp", "Backspace"]),
    (First, "First", "First image", &["Home"]),
    (Last, "Last", "Last image", &["End"]),
    (ZoomIn, "ZoomIn", "Zoom in", &["Plus", "Equal"]),
    (ZoomOut, "ZoomOut", "Zoom out", &["Minus"]),
    (ToggleFit, "ToggleFit", "Fit to window / 100%", &[]),
    (Slideshow, "Slideshow", "Start / stop the slideshow", &["Space"]),
    (Fit, "Fit", "Fit to window", &["Enter"]),
    (FitScreen, "FitScreen", "Fit to screen on / off (every image as large as the screen allows)", &["S"]),
    (ActualSize, "ActualSize", "Original size (100%)", &["0"]),
    (PanLeft, "PanLeft", "Move the image left (zoomed in)", &["Ctrl+Left"]),
    (PanRight, "PanRight", "Move the image right (zoomed in)", &["Ctrl+Right"]),
    (PanUp, "PanUp", "Move the image up (zoomed in)", &["Up"]),
    (PanDown, "PanDown", "Move the image down (zoomed in)", &["Down"]),
    (RotateRight, "RotateRight", "Rotate right", &["R"]),
    (RotateLeft, "RotateLeft", "Rotate left", &["Shift+R"]),
    (FlipHorizontal, "FlipHorizontal", "Flip horizontally", &["H"]),
    (FlipVertical, "FlipVertical", "Flip vertically", &["V"]),
    (FullScreen, "FullScreen", "Full screen", &["F11", "F"]),
    (CopyImage, "CopyImage", "Copy image", &["Ctrl+C"]),
    (CopyPath, "CopyPath", "Copy file path", &["Ctrl+Shift+C"]),
    (ImageInfo, "ImageInfo", "Image info", &["I"]),
    (NavigationPanel, "NavigationPanel", "Navigation panel on / off", &["N"]),
    (Settings, "Settings", "Settings", &["Ctrl+Comma"]),
    (Help, "Help", "Keys (this help)", &["F1"]),
    (Open, "Open", "Open image", &["Ctrl+O"]),
    (OpenFolder, "OpenFolder", "Open containing folder", &["Ctrl+E"]),
    (Trash, "Trash", "Move to trash", &["Delete"]),
    (Wallpaper, "Wallpaper", "Set as wallpaper", &[]),
    (Close, "Close", "Close panel, stop slideshow, leave full screen, quit", &["Escape"]),
    (Quit, "Quit", "Quit", &["Ctrl+Q"]),
];

#[derive(Clone, PartialEq, Debug)]
struct Binding {
    ctrl: bool,
    shift: bool,
    alt: bool,
    key: String,
}

fn parse(text: &str) -> Option<Binding> {
    let mut b = Binding { ctrl: false, shift: false, alt: false, key: String::new() };
    for part in text.split('+').map(str::trim) {
        match part.to_ascii_lowercase().as_str() {
            "ctrl" | "control" => b.ctrl = true,
            "shift" => b.shift = true,
            "alt" => b.alt = true,
            "" => {}
            _ => b.key = normalize(part),
        }
    }
    (!b.key.is_empty()).then_some(b)
}

fn normalize(name: &str) -> String {
    let mut c = name.chars();
    match (c.next(), c.next()) {
        (Some(ch), None) => ch.to_uppercase().to_string(),
        _ => {
            let mut s = name.to_ascii_lowercase();
            if let Some(f) = s.get_mut(0..1) {
                f.make_ascii_uppercase();
            }
            // canonical spellings
            match s.as_str() {
                "Pageup" => "PageUp".into(),
                "Pagedown" => "PageDown".into(),
                "Esc" => "Escape".into(),
                "Return" => "Enter".into(),
                "Del" => "Delete".into(),
                _ => s,
            }
        }
    }
}

/// Name of a pressed key, as used in keys.conf
fn key_name(key: &Key) -> Option<String> {
    Some(match key {
        Key::Named(n) => match n {
            NamedKey::ArrowRight => "Right".into(),
            NamedKey::ArrowLeft => "Left".into(),
            NamedKey::ArrowUp => "Up".into(),
            NamedKey::ArrowDown => "Down".into(),
            NamedKey::Space => "Space".into(),
            other => normalize(&format!("{other:?}")),
        },
        Key::Character(c) => match c.as_str() {
            "+" => "Plus".into(),
            "-" => "Minus".into(),
            "=" => "Equal".into(),
            "," => "Comma".into(),
            "." => "Period".into(),
            "/" => "Slash".into(),
            s => s.to_uppercase(),
        },
        _ => return None,
    })
}

/// Shown name of a key in menus and help
fn label(b: &Binding) -> String {
    let mut s = String::new();
    if b.ctrl {
        s.push_str("Ctrl+");
    }
    if b.alt {
        s.push_str("Alt+");
    }
    if b.shift {
        s.push_str("Shift+");
    }
    s.push_str(match b.key.as_str() {
        "Plus" => "+",
        "Minus" => "-",
        "Equal" => "=",
        "Comma" => ",",
        "Period" => ".",
        "Escape" => "Esc",
        "Delete" => "Del",
        "Pageup" | "PageUp" => "Page Up",
        "Pagedown" | "PageDown" => "Page Down",
        k => k,
    });
    s
}

#[derive(Clone)]
pub struct KeyMap {
    bindings: Vec<(Command, Vec<Binding>)>,
}

impl KeyMap {
    pub fn defaults() -> KeyMap {
        KeyMap { bindings: COMMANDS.iter().map(|(c, _, _, keys)| (*c, keys.iter().filter_map(|k| parse(k)).collect())).collect() }
    }

    pub fn path() -> PathBuf {
        crate::settings::Settings::path().with_file_name("keys.conf")
    }

    fn load() -> KeyMap {
        match std::fs::read_to_string(Self::path()) {
            Ok(text) => KeyMap::from_text(&text),
            Err(_) => KeyMap::defaults(),
        }
    }

    /// The keys of keys.conf. A command the file doesn't list yet (added in a newer version)
    /// gets its default keys, taken away from the commands that had them.
    fn from_text(text: &str) -> KeyMap {
        let mut map = KeyMap::defaults();
        let mut listed = Vec::new();
        for line in text.lines().map(str::trim).filter(|l| !l.starts_with('#') && !l.is_empty()) {
            let Some((name, keys)) = line.split_once('=') else { continue };
            let Some((cmd, ..)) = COMMANDS.iter().find(|(_, n, ..)| n.eq_ignore_ascii_case(name.trim())) else { continue };
            let list: Vec<Binding> = keys.split(',').filter_map(parse).collect();
            if let Some(entry) = map.bindings.iter_mut().find(|(c, _)| c == cmd) {
                entry.1 = list;
            }
            listed.push(*cmd);
        }
        if !listed.is_empty() {
            let new: Vec<(Command, Vec<Binding>)> = map.bindings.iter().filter(|(c, _)| !listed.contains(c)).cloned().collect();
            for (cmd, keys) in &new {
                for (other, list) in map.bindings.iter_mut().filter(|(c, _)| c != cmd) {
                    if listed.contains(other) {
                        list.retain(|b| !keys.contains(b));
                    }
                }
            }
        }
        map
    }

    /// Writes keys.conf with all commands and their current keys (if it does not exist yet).
    pub fn write_file_if_missing() -> PathBuf {
        let path = Self::path();
        if !path.exists() {
            let _ = current().save();
        }
        path
    }

    /// Writes keys.conf with all commands and their keys.
    pub fn save(&self) -> std::io::Result<()> {
        let mut out = String::from(
            "# Lumaris key bindings. One line per command: Command = Key, Key ...\n\
             # Keys: letters, digits, F1..F12, Left, Right, Up, Down, PageUp, PageDown, Home, End, Space,\n\
             # Enter, Backspace, Delete, Escape, Tab, Plus, Minus, Equal, Comma, Period. Modifiers: Ctrl+, Shift+, Alt+\n\
             # An empty value removes all keys of a command. 1..9 always start a slideshow.\n\
             # Changed by the Keys page of the settings (F1). After editing this file, restart Lumaris.\n\n",
        );
        for (cmd, name, desc, _) in COMMANDS {
            let keys = self.keys(*cmd).join(", ");
            out.push_str(&format!("# {desc}\n{name} = {keys}\n"));
        }
        let path = Self::path();
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        std::fs::write(&path, out)
    }

    /// The keys of a command, as written in keys.conf ("Ctrl+Shift+C")
    pub fn keys(&self, cmd: Command) -> Vec<String> {
        self.bindings
            .iter()
            .find(|(c, _)| *c == cmd)
            .map(|(_, b)| {
                b.iter()
                    .map(|b| {
                        let mut s = String::new();
                        if b.ctrl {
                            s.push_str("Ctrl+");
                        }
                        if b.alt {
                            s.push_str("Alt+");
                        }
                        if b.shift {
                            s.push_str("Shift+");
                        }
                        s + &b.key
                    })
                    .collect()
            })
            .unwrap_or_default()
    }

    /// The command bound to the pressed key
    pub fn lookup(&self, key: &Key, mods: ModifiersState) -> Option<Command> {
        let name = key_name(key)?;
        // Shift is part of characters like "+" - it only counts for letters and named keys
        let letter = name.chars().count() == 1 && name.chars().all(|c| c.is_alphabetic());
        let named = name.chars().count() > 1 && !matches!(name.as_str(), "Plus" | "Minus" | "Equal" | "Comma" | "Period" | "Slash");
        let shift_counts = letter || named;
        self.bindings.iter().find_map(|(cmd, list)| {
            list.iter()
                .any(|b| {
                    b.key == name
                        && b.ctrl == mods.control_key()
                        && b.alt == mods.alt_key()
                        && (!shift_counts || b.shift == mods.shift_key())
                })
                .then_some(*cmd)
        })
    }

    /// Gives a command these keys (as written in keys.conf).
    pub fn set_keys(&mut self, cmd: Command, keys: &[String]) {
        if let Some(entry) = self.bindings.iter_mut().find(|(c, _)| *c == cmd) {
            entry.1 = keys.iter().filter_map(|k| parse(k)).collect();
        }
    }

    /// The command that has this key
    pub fn command_with(&self, spec: &str) -> Option<Command> {
        let b = parse(spec)?;
        self.bindings.iter().find(|(_, list)| list.contains(&b)).map(|(c, _)| *c)
    }

    /// Whether two key descriptions mean the same key
    pub fn same_key(a: &str, b: &str) -> bool {
        parse(a).is_some_and(|a| parse(b) == Some(a))
    }

    /// Description of a pressed key for keys.conf ("Ctrl+Shift+C"). None for modifier keys alone.
    pub fn spec_for(key: &Key, mods: ModifiersState) -> Option<String> {
        if let Key::Named(
            NamedKey::Shift
            | NamedKey::Control
            | NamedKey::Alt
            | NamedKey::AltGraph
            | NamedKey::Super
            | NamedKey::Meta
            | NamedKey::Hyper
            | NamedKey::CapsLock
            | NamedKey::NumLock
            | NamedKey::Fn
            | NamedKey::FnLock,
        ) = key
        {
            return None;
        }
        let name = key_name(key)?;
        let letter = name.chars().count() == 1 && name.chars().all(|c| c.is_alphabetic());
        let named = name.chars().count() > 1 && !matches!(name.as_str(), "Plus" | "Minus" | "Equal" | "Comma" | "Period" | "Slash");
        let mut s = String::new();
        if mods.control_key() {
            s.push_str("Ctrl+");
        }
        if mods.alt_key() {
            s.push_str("Alt+");
        }
        if mods.shift_key() && (letter || named) {
            s.push_str("Shift+");
        }
        Some(s + &name)
    }

    /// Whether a key description like "Ctrl+G" matches the pressed key (user commands)
    pub fn matches(spec: &str, key: &Key, mods: ModifiersState) -> bool {
        let m = KeyMap { bindings: vec![(Command::Quit, parse(spec).into_iter().collect())] };
        m.lookup(key, mods).is_some()
    }

    /// Shown form of a key description ("Ctrl+Comma" -> "Ctrl+,")
    pub fn display(spec: &str) -> String {
        parse(spec).map(|b| label(&b)).unwrap_or_default()
    }

    /// First key of a command for menus ("" if none)
    pub fn shortcut(&self, cmd: Command) -> String {
        self.bindings.iter().find(|(c, _)| *c == cmd).and_then(|(_, b)| b.first()).map(label).unwrap_or_default()
    }
}

fn map() -> &'static RwLock<KeyMap> {
    static MAP: OnceLock<RwLock<KeyMap>> = OnceLock::new();
    MAP.get_or_init(|| RwLock::new(KeyMap::load()))
}

pub fn current() -> std::sync::RwLockReadGuard<'static, KeyMap> {
    map().read().unwrap()
}

/// New key bindings (from the Keys page): used from now on and saved.
pub fn replace(new: KeyMap) {
    if let Err(e) = new.save() {
        eprintln!("lumaris: cannot save the key bindings: {e}");
    }
    *map().write().unwrap() = new;
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn bindings() {
        let m = KeyMap::defaults();
        let none = ModifiersState::empty();
        assert_eq!(m.lookup(&Key::Named(NamedKey::ArrowRight), none), Some(Next));
        assert_eq!(m.lookup(&Key::Character("r".into()), none), Some(RotateRight));
        assert_eq!(m.lookup(&Key::Character("R".into()), ModifiersState::SHIFT), Some(RotateLeft));
        assert_eq!(m.lookup(&Key::Character("+".into()), ModifiersState::SHIFT), Some(ZoomIn));
        assert_eq!(m.lookup(&Key::Character("c".into()), ModifiersState::CONTROL), Some(CopyImage));
        assert_eq!(m.lookup(&Key::Character(",".into()), ModifiersState::CONTROL), Some(Settings));
        assert_eq!(m.shortcut(CopyPath), "Ctrl+Shift+C");
        assert_eq!(m.lookup(&Key::Named(NamedKey::Space), none), Some(Slideshow));
        // keys.conf from before the slideshow key: Space moves from ToggleFit to Slideshow
        let old = KeyMap::from_text("ToggleFit = Space\nFit = Enter\nZoomIn = Plus, Equal\n");
        assert_eq!(old.lookup(&Key::Named(NamedKey::Space), none), Some(Slideshow));
        assert!(old.keys(ToggleFit).is_empty());
        // a key the user gave to a listed command stays when no new command wants it
        let own = KeyMap::from_text("ToggleFit = T\nSlideshow = \n");
        assert_eq!(own.lookup(&Key::Character("t".into()), none), Some(ToggleFit));
        assert_eq!(own.lookup(&Key::Named(NamedKey::Space), none), None);
    }

    #[test]
    fn editing() {
        let mut m = KeyMap::defaults();
        let spec = |k: Key, mods| KeyMap::spec_for(&k, mods).unwrap();
        assert_eq!(spec(Key::Character("c".into()), ModifiersState::CONTROL | ModifiersState::SHIFT), "Ctrl+Shift+C");
        // Shift is part of "+", not a modifier of it
        assert_eq!(spec(Key::Character("+".into()), ModifiersState::SHIFT), "Plus");
        assert!(KeyMap::spec_for(&Key::Named(NamedKey::Control), ModifiersState::CONTROL).is_none());
        assert_eq!(m.command_with("Ctrl+C"), Some(CopyImage));
        assert_eq!(m.command_with("ctrl+c"), Some(CopyImage));
        assert!(KeyMap::same_key("Ctrl+Comma", "control+comma"));
        m.set_keys(CopyImage, &["Ctrl+K".into()]);
        assert_eq!(m.command_with("Ctrl+C"), None);
        assert_eq!(m.keys(CopyImage), ["Ctrl+K"]);
        assert_eq!(m.lookup(&Key::Character("k".into()), ModifiersState::CONTROL), Some(CopyImage));
    }
}
