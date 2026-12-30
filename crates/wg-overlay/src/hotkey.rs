use thiserror::Error;
use tracing::warn;
use windows::Win32::Foundation::HWND;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    RegisterHotKey, UnregisterHotKey, HOT_KEY_MODIFIERS, MOD_ALT, MOD_CONTROL, MOD_NOREPEAT,
    MOD_SHIFT, MOD_WIN, VK_BACK, VK_DELETE, VK_DOWN, VK_END, VK_ESCAPE, VK_F1, VK_HOME, VK_INSERT,
    VK_LEFT, VK_NEXT, VK_OEM_3, VK_OEM_MINUS, VK_OEM_PLUS, VK_PAUSE, VK_PRIOR, VK_RETURN, VK_RIGHT,
    VK_SCROLL, VK_SNAPSHOT, VK_SPACE, VK_TAB, VK_UP,
};

#[derive(Debug, Error, Clone, PartialEq, Eq)]
pub enum HotKeyParseError {
    #[error("hotkey string is empty")]
    Empty,
    #[error("hotkey has no trigger key")]
    MissingKey,
    #[error("hotkey contains multiple trigger keys")]
    MultipleKeys,
    #[error("unknown hotkey token: {0}")]
    UnknownToken(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HotKeySpec {
    pub modifiers: HOT_KEY_MODIFIERS,
    pub vk: u32,
    pub normalized: String,
}

/// Parse a hotkey string such as `"F11"`, `"Ctrl+Alt+O"`, or `"Ctrl+Shift+L"`.
///
/// The returned `modifiers` always includes `MOD_NOREPEAT`.
pub fn parse_hotkey(spec: &str) -> Result<HotKeySpec, HotKeyParseError> {
    let trimmed = spec.trim();
    if trimmed.is_empty() {
        return Err(HotKeyParseError::Empty);
    }

    let mut modifiers = MOD_NOREPEAT;
    let mut mod_names: Vec<&'static str> = Vec::new();
    let mut key: Option<(u32, String)> = None;

    for raw in trimmed.split('+') {
        let token = raw.trim();
        if token.is_empty() {
            return Err(HotKeyParseError::UnknownToken(String::new()));
        }
        let upper = token.to_ascii_uppercase();
        match upper.as_str() {
            "CTRL" | "CONTROL" => {
                if !modifiers.contains(MOD_CONTROL) {
                    modifiers |= MOD_CONTROL;
                    mod_names.push("Ctrl");
                }
            }
            "ALT" => {
                if !modifiers.contains(MOD_ALT) {
                    modifiers |= MOD_ALT;
                    mod_names.push("Alt");
                }
            }
            "SHIFT" => {
                if !modifiers.contains(MOD_SHIFT) {
                    modifiers |= MOD_SHIFT;
                    mod_names.push("Shift");
                }
            }
            "WIN" | "SUPER" | "META" => {
                if !modifiers.contains(MOD_WIN) {
                    modifiers |= MOD_WIN;
                    mod_names.push("Win");
                }
            }
            _ => {
                if key.is_some() {
                    return Err(HotKeyParseError::MultipleKeys);
                }
                let vk = parse_vk(&upper).ok_or_else(|| HotKeyParseError::UnknownToken(token.to_string()))?;
                key = Some((vk, upper));
            }
        }
    }

    let Some((vk, key_name)) = key else {
        return Err(HotKeyParseError::MissingKey);
    };

    let mut parts: Vec<String> = mod_names.into_iter().map(String::from).collect();
    parts.push(key_name);

    Ok(HotKeySpec {
        modifiers,
        vk,
        normalized: parts.join("+"),
    })
}

fn parse_vk(upper: &str) -> Option<u32> {
    if let Some(rest) = upper.strip_prefix('F') {
        if let Ok(n) = rest.parse::<u32>() {
            if (1..=24).contains(&n) {
                return Some(VK_F1.0 as u32 + (n - 1));
            }
        }
    }
    if upper.len() == 1 {
        let b = upper.as_bytes()[0];
        if b.is_ascii_uppercase() || b.is_ascii_digit() {
            return Some(b as u32);
        }
    }
    match upper {
        "SPACE" => Some(VK_SPACE.0 as u32),
        "TAB" => Some(VK_TAB.0 as u32),
        "ENTER" | "RETURN" => Some(VK_RETURN.0 as u32),
        "ESC" | "ESCAPE" => Some(VK_ESCAPE.0 as u32),
        "BACKSPACE" | "BACK" => Some(VK_BACK.0 as u32),
        "INSERT" | "INS" => Some(VK_INSERT.0 as u32),
        "DELETE" | "DEL" => Some(VK_DELETE.0 as u32),
        "HOME" => Some(VK_HOME.0 as u32),
        "END" => Some(VK_END.0 as u32),
        "PAGEUP" | "PGUP" => Some(VK_PRIOR.0 as u32),
        "PAGEDOWN" | "PGDN" => Some(VK_NEXT.0 as u32),
        "UP" => Some(VK_UP.0 as u32),
        "DOWN" => Some(VK_DOWN.0 as u32),
        "LEFT" => Some(VK_LEFT.0 as u32),
        "RIGHT" => Some(VK_RIGHT.0 as u32),
        "PAUSE" => Some(VK_PAUSE.0 as u32),
        "SCROLLLOCK" | "SCROLL" => Some(VK_SCROLL.0 as u32),
        "PRINTSCREEN" | "PRTSC" => Some(VK_SNAPSHOT.0 as u32),
        "OEM_3" | "TILDE" | "~" | "`" => Some(VK_OEM_3.0 as u32),
        "MINUS" | "-" => Some(VK_OEM_MINUS.0 as u32),
        "PLUS" | "=" => Some(VK_OEM_PLUS.0 as u32),
        _ => None,
    }
}

/// RAII guard for a Win32 global hotkey registration.
#[derive(Debug)]
pub struct HotKeyRegistration {
    hwnd: HWND,
    id: i32,
    active: bool,
}

impl HotKeyRegistration {
    /// Attempt to register a hotkey on `hwnd`. Logs a warning on parse failure or conflict.
    pub fn try_register(hwnd: HWND, id: i32, spec_str: &str) -> Option<Self> {
        let spec = match parse_hotkey(spec_str) {
            Ok(s) => s,
            Err(err) => {
                warn!(hotkey = spec_str, error = %err, "ignoring invalid overlay hotkey");
                return None;
            }
        };

        let result = unsafe { RegisterHotKey(hwnd, id, spec.modifiers, spec.vk) };
        if let Err(err) = result {
            warn!(
                hotkey = %spec.normalized,
                id,
                error = %err,
                "failed to register overlay hotkey (likely already in use)"
            );
            return None;
        }

        Some(Self {
            hwnd,
            id,
            active: true,
        })
    }

    pub fn id(&self) -> i32 {
        self.id
    }
}

impl Drop for HotKeyRegistration {
    fn drop(&mut self) {
        if self.active {
            self.active = false;
            let _ = unsafe { UnregisterHotKey(self.hwnd, self.id) };
        }
    }
}
