//! Parses hotkeys like "F8", "Alt+F10" or "Ctrl+Shift+S".

use anyhow::{bail, Result};
use windows::Win32::UI::Input::KeyboardAndMouse::*;

pub fn parse(text: &str) -> Result<(HOT_KEY_MODIFIERS, u32)> {
    let mut mods = HOT_KEY_MODIFIERS(0);
    let mut key = None;
    for part in text.split('+').map(|p| p.trim().to_ascii_lowercase()) {
        match part.as_str() {
            "ctrl" | "control" => mods |= MOD_CONTROL,
            "alt" => mods |= MOD_ALT,
            "shift" => mods |= MOD_SHIFT,
            "win" | "windows" => mods |= MOD_WIN,
            k => key = Some(vk(k).ok_or_else(|| anyhow::anyhow!("unknown key \"{k}\" in hotkey \"{text}\""))?),
        }
    }
    match key {
        Some(k) => Ok((mods, k)),
        None => bail!("hotkey \"{text}\" has no key"),
    }
}

fn vk(k: &str) -> Option<u32> {
    if let Some(n) = k.strip_prefix('f').and_then(|n| n.parse::<u32>().ok()) {
        if (1..=24).contains(&n) {
            return Some(VK_F1.0 as u32 + n - 1);
        }
    }
    if k.len() == 1 {
        let c = k.chars().next()?.to_ascii_uppercase();
        if c.is_ascii_alphanumeric() {
            return Some(c as u32);
        }
    }
    let v = match k {
        "printscreen" | "prtsc" => VK_SNAPSHOT,
        "insert" | "ins" => VK_INSERT,
        "delete" | "del" => VK_DELETE,
        "home" => VK_HOME,
        "end" => VK_END,
        "pageup" => VK_PRIOR,
        "pagedown" => VK_NEXT,
        "pause" => VK_PAUSE,
        "scrolllock" => VK_SCROLL,
        "numpad0" => VK_NUMPAD0,
        _ => return None,
    };
    Some(v.0 as u32)
}
