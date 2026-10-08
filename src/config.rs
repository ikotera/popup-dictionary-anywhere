//! User settings, stored in `NSUserDefaults` and shared with the worker
//! thread and the popup.

use std::sync::RwLock;

use objc2_foundation::{NSString, NSUserDefaults};

pub const VERSION: &str = "0.1";
pub const DEFAULT_DICTIONARY: &str = "英辞郎";
pub const DEFAULT_FONT: &str = "FOT-Budo Std";
pub const DEFAULT_FONT_SIZE: f64 = 13.0;

/// A modifier combination, held and released on its own (a "tap") to fire
/// some action - the trigger toggles the popup, the capture key copies it
/// to the clipboard. `(command, shift, control, option)`, matched exactly:
/// no other modifier may be down at the same time.
pub trait ModifierCombo: Copy + PartialEq + Sized + 'static {
    const ALL: &'static [Self];
    fn label(self) -> &'static str;
    fn key(self) -> &'static str;
    /// `(command, shift, control, option)`.
    fn modifiers(self) -> (bool, bool, bool, bool);

    fn from_key(key: &str) -> Option<Self> {
        Self::ALL.iter().copied().find(|t| t.key() == key)
    }
}

/// The modifier that toggles the popup on and off. Always includes Command,
/// so it can never be confused with the capture key below.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Trigger {
    Command,
    CommandShift,
    CommandControl,
}

impl ModifierCombo for Trigger {
    const ALL: &'static [Trigger] = &[
        Trigger::Command,
        Trigger::CommandShift,
        Trigger::CommandControl,
    ];

    fn label(self) -> &'static str {
        match self {
            Trigger::Command => "コマンド",
            Trigger::CommandShift => "コマンド＋シフト",
            Trigger::CommandControl => "コマンド＋コントロール",
        }
    }

    fn key(self) -> &'static str {
        match self {
            Trigger::Command => "command",
            Trigger::CommandShift => "command+shift",
            Trigger::CommandControl => "command+control",
        }
    }

    fn modifiers(self) -> (bool, bool, bool, bool) {
        match self {
            Trigger::Command => (true, false, false, false),
            Trigger::CommandShift => (true, true, false, false),
            Trigger::CommandControl => (true, false, true, false),
        }
    }
}

/// The modifier combination that copies the popup's current content to the
/// clipboard, for reporting bugs - held and released on its own, the same
/// way the trigger is. None of these include Command, so a capture tap and
/// a trigger tap can never be the same combination.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum CaptureKey {
    OptionControl,
    ShiftOption,
    ShiftControl,
}

impl ModifierCombo for CaptureKey {
    const ALL: &'static [CaptureKey] = &[
        CaptureKey::OptionControl,
        CaptureKey::ShiftOption,
        CaptureKey::ShiftControl,
    ];

    fn label(self) -> &'static str {
        match self {
            CaptureKey::OptionControl => "オプション＋コントロール",
            CaptureKey::ShiftOption => "シフト＋オプション",
            CaptureKey::ShiftControl => "シフト＋コントロール",
        }
    }

    fn key(self) -> &'static str {
        match self {
            CaptureKey::OptionControl => "option+control",
            CaptureKey::ShiftOption => "shift+option",
            CaptureKey::ShiftControl => "shift+control",
        }
    }

    fn modifiers(self) -> (bool, bool, bool, bool) {
        match self {
            CaptureKey::OptionControl => (false, false, true, true),
            CaptureKey::ShiftOption => (false, true, false, true),
            CaptureKey::ShiftControl => (false, true, true, false),
        }
    }
}

/// Which color scheme the popup uses.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Appearance {
    /// Follows the system's light/dark setting, switching when it does.
    Auto,
    Light,
    Dark,
}

impl Appearance {
    pub const ALL: &'static [Appearance] = &[Appearance::Auto, Appearance::Light, Appearance::Dark];

    pub fn label(self) -> &'static str {
        match self {
            Appearance::Auto => "OSの設定に合わせる",
            Appearance::Light => "ライト",
            Appearance::Dark => "ダーク",
        }
    }

    fn key(self) -> &'static str {
        match self {
            Appearance::Auto => "auto",
            Appearance::Light => "light",
            Appearance::Dark => "dark",
        }
    }
}

/// The popup's colors for one appearance. Colors are `#RRGGBB`.
#[derive(Clone, PartialEq, Debug)]
pub struct Scheme {
    /// Headword and the definition text proper.
    pub headword: String,
    /// Structure: part-of-speech headings and sense numbers.
    pub structure: String,
    /// Everything else: pronunciation, examples, notes, cross-references.
    pub text: String,
    pub background: String,
    /// How much of the glass shows through the background, 0 (a solid
    /// background) to 1 (bare glass).
    pub glass: f64,
}

impl Scheme {
    pub fn default_light() -> Self {
        Self {
            headword: "#A020F0".into(),
            structure: "#0000FF".into(),
            text: "#000000".into(),
            background: "#FFFFFF".into(),
            glass: 0.4,
        }
    }

    pub fn default_dark() -> Self {
        Self {
            headword: "#F2B4D8".into(),
            structure: "#A8E6A1".into(),
            text: "#B0B0B0".into(),
            background: "#0D0D0D".into(),
            glass: 0.4,
        }
    }
}

/// Mouse buttons that can toggle the popup, numbered the way mouse
/// utilities do: 1 is the left button, 3 the middle, 4/5 back/forward.
pub const MOUSE_BUTTONS: std::ops::RangeInclusive<u8> = 3..=10;

#[derive(Clone, Debug)]
pub struct Config {
    pub trigger: Trigger,
    /// A mouse button (see `MOUSE_BUTTONS`) that toggles the popup too,
    /// alongside the keyboard trigger.
    pub mouse_trigger: Option<u8>,
    pub capture_key: CaptureKey,
    pub appearance: Appearance,
    pub light: Scheme,
    pub dark: Scheme,
    pub dictionary: String,
    pub font_family: String,
    pub font_size: f64,
    pub launch_at_login: bool,
    pub debug: bool,
}

impl Config {
    pub fn scheme(&self, dark: bool) -> &Scheme {
        if dark { &self.dark } else { &self.light }
    }
}

impl Default for Config {
    fn default() -> Self {
        Self {
            trigger: Trigger::Command,
            mouse_trigger: None,
            capture_key: CaptureKey::OptionControl,
            appearance: Appearance::Auto,
            light: Scheme::default_light(),
            dark: Scheme::default_dark(),
            dictionary: DEFAULT_DICTIONARY.to_string(),
            font_family: DEFAULT_FONT.to_string(),
            font_size: DEFAULT_FONT_SIZE,
            launch_at_login: false,
            debug: false,
        }
    }
}

static CONFIG: RwLock<Option<Config>> = RwLock::new(None);

const KEY_TRIGGER: &str = "trigger";
const KEY_CAPTURE_KEY: &str = "captureKey";
const KEY_DICTIONARY: &str = "dictionary";
const KEY_FONT_FAMILY: &str = "fontFamily";
const KEY_FONT_SIZE: &str = "fontSize";
const KEY_LAUNCH_AT_LOGIN: &str = "launchAtLogin";
const KEY_DEBUG: &str = "debug";
const KEY_MOUSE_TRIGGER: &str = "mouseTrigger";
const KEY_APPEARANCE: &str = "appearance";

/// Parses `#RRGGBB` into 0..1 components.
pub fn parse_hex(hex: &str) -> Option<(f64, f64, f64)> {
    let digits = hex.strip_prefix('#')?;
    if digits.len() != 6 {
        return None;
    }
    let channel = |i: usize| {
        u8::from_str_radix(&digits[i..i + 2], 16)
            .ok()
            .map(|v| v as f64 / 255.0)
    };
    Some((channel(0)?, channel(2)?, channel(4)?))
}

/// The `NSUserDefaults` keys a scheme's fields are stored under.
fn scheme_keys(prefix: &str) -> [String; 5] {
    ["headword", "structure", "text", "background", "glass"].map(|f| format!("{prefix}.{f}"))
}

/// Reads the stored settings (first call) and returns the current ones.
pub fn get() -> Config {
    if let Some(config) = CONFIG.read().unwrap().clone() {
        return config;
    }
    let loaded = load();
    *CONFIG.write().unwrap() = Some(loaded.clone());
    loaded
}

/// Replaces the settings and writes them back to `NSUserDefaults`.
pub fn set(config: Config) {
    save(&config);
    *CONFIG.write().unwrap() = Some(config);
}

fn load() -> Config {
    let defaults = NSUserDefaults::standardUserDefaults();
    let string = |key: &str| {
        defaults
            .stringForKey(&NSString::from_str(key))
            .map(|s| s.to_string())
            .filter(|s| !s.is_empty())
    };
    let fallback = Config::default();
    let scheme = |prefix: &str, fallback: Scheme| {
        let [headword, structure, text, background, glass] = scheme_keys(prefix);
        let color = |key: &str, fallback: String| {
            string(key)
                .filter(|s| parse_hex(s).is_some())
                .unwrap_or(fallback)
        };
        Scheme {
            headword: color(&headword, fallback.headword),
            structure: color(&structure, fallback.structure),
            text: color(&text, fallback.text),
            background: color(&background, fallback.background),
            glass: string(&glass)
                .and_then(|s| s.parse::<f64>().ok())
                .map(|g| g.clamp(0.0, 1.0))
                .unwrap_or(fallback.glass),
        }
    };
    Config {
        trigger: string(KEY_TRIGGER)
            .and_then(|s| Trigger::from_key(&s))
            .unwrap_or(fallback.trigger),
        mouse_trigger: u8::try_from(defaults.integerForKey(&NSString::from_str(KEY_MOUSE_TRIGGER)))
            .ok()
            .filter(|b| MOUSE_BUTTONS.contains(b)),
        appearance: string(KEY_APPEARANCE)
            .and_then(|s| Appearance::ALL.iter().copied().find(|a| a.key() == s))
            .unwrap_or(fallback.appearance),
        light: scheme("light", fallback.light),
        dark: scheme("dark", fallback.dark),
        capture_key: string(KEY_CAPTURE_KEY)
            .and_then(|s| CaptureKey::from_key(&s))
            .unwrap_or(fallback.capture_key),
        dictionary: string(KEY_DICTIONARY).unwrap_or(fallback.dictionary),
        font_family: string(KEY_FONT_FAMILY).unwrap_or(fallback.font_family),
        font_size: match defaults.doubleForKey(&NSString::from_str(KEY_FONT_SIZE)) {
            size if size >= 8.0 => size,
            _ => fallback.font_size,
        },
        launch_at_login: defaults.boolForKey(&NSString::from_str(KEY_LAUNCH_AT_LOGIN)),
        debug: defaults.boolForKey(&NSString::from_str(KEY_DEBUG)),
    }
}

fn save(config: &Config) {
    let defaults = NSUserDefaults::standardUserDefaults();
    unsafe {
        defaults.setObject_forKey(
            Some(&NSString::from_str(config.trigger.key())),
            &NSString::from_str(KEY_TRIGGER),
        );
        defaults.setObject_forKey(
            Some(&NSString::from_str(config.capture_key.key())),
            &NSString::from_str(KEY_CAPTURE_KEY),
        );
        defaults.setObject_forKey(
            Some(&NSString::from_str(&config.dictionary)),
            &NSString::from_str(KEY_DICTIONARY),
        );
        defaults.setObject_forKey(
            Some(&NSString::from_str(&config.font_family)),
            &NSString::from_str(KEY_FONT_FAMILY),
        );
        defaults.setDouble_forKey(config.font_size, &NSString::from_str(KEY_FONT_SIZE));
        defaults.setBool_forKey(
            config.launch_at_login,
            &NSString::from_str(KEY_LAUNCH_AT_LOGIN),
        );
        defaults.setBool_forKey(config.debug, &NSString::from_str(KEY_DEBUG));
        defaults.setInteger_forKey(
            config.mouse_trigger.map_or(0, |b| b as isize),
            &NSString::from_str(KEY_MOUSE_TRIGGER),
        );
        defaults.setObject_forKey(
            Some(&NSString::from_str(config.appearance.key())),
            &NSString::from_str(KEY_APPEARANCE),
        );
        for (prefix, scheme) in [("light", &config.light), ("dark", &config.dark)] {
            let values = [
                scheme.headword.clone(),
                scheme.structure.clone(),
                scheme.text.clone(),
                scheme.background.clone(),
                format!("{:.2}", scheme.glass),
            ];
            for (key, value) in scheme_keys(prefix).iter().zip(values) {
                defaults.setObject_forKey(
                    Some(&NSString::from_str(&value)),
                    &NSString::from_str(key),
                );
            }
        }
    }
}
