//! Settings, read from `config.toml` next to denuo.exe.
//! A file with every default is written there on first run.

use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};

use crate::util;

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Config {
    pub recording: Recording,
    pub audio: Audio,
    pub hotkeys: Hotkeys,
    pub paths: Paths,
    pub games: Games,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct Recording {
    /// Frames per second written to clips: 30, 60, 120 or 144.
    pub fps: u32,
    /// Largest output size. Smaller games are recorded at their own size.
    pub max_width: u32,
    pub max_height: u32,
    /// Average video bitrate. Peaks may go 1.5x higher.
    pub bitrate_mbps: u32,
    /// How much gameplay the disk buffer keeps.
    pub buffer_minutes: u32,
    /// Length of a clip saved with the hotkey.
    pub clip_seconds: u32,
    /// "window" (default, captures only the game) or "monitor".
    pub capture: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct Audio {
    pub game: bool,
    pub desktop: bool,
    pub microphone: bool,
    pub discord: bool,
    /// AAC bitrate per track: 96, 128 or 160.
    pub bitrate_kbps: u32,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct Hotkeys {
    pub save_clip: String,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Paths {
    /// Empty = Videos\Denuo
    pub clips_folder: String,
    /// Empty = %LOCALAPPDATA%\Denuo\buffer
    pub buffer_folder: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct Games {
    /// Program names that are always recorded, e.g. "VALORANT-Win64-Shipping.exe".
    pub include: Vec<String>,
    /// Program names that are never recorded.
    pub exclude: Vec<String>,
    /// Also record any window that fills a whole monitor (borderless or fullscreen).
    pub detect_fullscreen: bool,
}

impl Default for Recording {
    fn default() -> Self {
        Self {
            fps: 60,
            max_width: 2560,
            max_height: 1440,
            bitrate_mbps: 35,
            buffer_minutes: 5,
            clip_seconds: 60,
            capture: "window".into(),
        }
    }
}

impl Default for Audio {
    fn default() -> Self {
        Self { game: true, desktop: true, microphone: true, discord: true, bitrate_kbps: 160 }
    }
}

impl Default for Hotkeys {
    fn default() -> Self {
        // Alt+F10 is taken by NVIDIA's own instant replay, so default to F8.
        Self { save_clip: "F8".into() }
    }
}

impl Default for Games {
    fn default() -> Self {
        Self {
            include: vec![
                "VALORANT-Win64-Shipping.exe".into(),
                "FortniteClient-Win64-Shipping.exe".into(),
                "cs2.exe".into(),
                "r5apex.exe".into(),
                "r5apex_dx12.exe".into(),
                "League of Legends.exe".into(),
                "Overwatch.exe".into(),
                "RocketLeague.exe".into(),
                "Minecraft.Windows.exe".into(),
                "javaw.exe".into(),
                "RobloxPlayerBeta.exe".into(),
                "GTA5.exe".into(),
                "GTA5_Enhanced.exe".into(),
                "eldenring.exe".into(),
                "cod.exe".into(),
                "Marvel-Win64-Shipping.exe".into(),
                "destiny2.exe".into(),
                "TslGame.exe".into(),
                "dota2.exe".into(),
                "FC25.exe".into(),
            ],
            exclude: vec![
                "explorer.exe".into(),
                "chrome.exe".into(),
                "msedge.exe".into(),
                "firefox.exe".into(),
                "opera.exe".into(),
                "brave.exe".into(),
                "Discord.exe".into(),
                "steam.exe".into(),
                "steamwebhelper.exe".into(),
                "EpicGamesLauncher.exe".into(),
                "Battle.net.exe".into(),
                "vlc.exe".into(),
                "mpc-hc64.exe".into(),
                "Medal.exe".into(),
                "obs64.exe".into(),
                "denuo.exe".into(),
                "Code.exe".into(),
                "WindowsTerminal.exe".into(),
                "conhost.exe".into(),
                "OpenConsole.exe".into(),
                "Taskmgr.exe".into(),
                "ApplicationFrameHost.exe".into(),
                "ShellExperienceHost.exe".into(),
                "SearchHost.exe".into(),
                "TextInputHost.exe".into(),
                "LockApp.exe".into(),
                "POWERPNT.EXE".into(),
            ],
            detect_fullscreen: true,
        }
    }
}

impl Config {
    /// Load `config.toml` next to the exe, writing a default one if missing.
    pub fn load_or_create() -> Result<(Config, PathBuf)> {
        let path = config_path();
        if !path.exists() {
            let text = toml::to_string_pretty(&Config::default())?;
            let header = "# Denuo settings. Edit, save, then restart denuo.exe.\n\n";
            std::fs::write(&path, format!("{header}{text}"))
                .with_context(|| format!("writing {}", path.display()))?;
        }
        let text = std::fs::read_to_string(&path)
            .with_context(|| format!("reading {}", path.display()))?;
        let mut cfg: Config = toml::from_str(&text)
            .with_context(|| format!("{} has a mistake in it", path.display()))?;
        cfg.sanitize();
        Ok((cfg, path))
    }

    fn sanitize(&mut self) {
        let r = &mut self.recording;
        r.fps = r.fps.clamp(10, 240);
        r.max_width = r.max_width.clamp(320, 7680) & !1;
        r.max_height = r.max_height.clamp(240, 4320) & !1;
        r.bitrate_mbps = r.bitrate_mbps.clamp(2, 150);
        r.buffer_minutes = r.buffer_minutes.clamp(1, 30);
        r.clip_seconds = r.clip_seconds.clamp(5, r.buffer_minutes * 60);
        self.audio.bitrate_kbps = match self.audio.bitrate_kbps {
            0..=111 => 96,
            112..=143 => 128,
            _ => 160,
        };
    }

    pub fn clips_dir(&self) -> PathBuf {
        if self.paths.clips_folder.trim().is_empty() {
            util::default_clips_dir()
        } else {
            PathBuf::from(self.paths.clips_folder.trim())
        }
    }

    pub fn buffer_dir(&self) -> PathBuf {
        if self.paths.buffer_folder.trim().is_empty() {
            util::default_buffer_dir()
        } else {
            PathBuf::from(self.paths.buffer_folder.trim())
        }
    }

    pub fn monitor_capture(&self) -> bool {
        self.recording.capture.eq_ignore_ascii_case("monitor")
    }
}

fn config_path() -> PathBuf {
    std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(Path::to_path_buf))
        .unwrap_or_else(|| PathBuf::from("."))
        .join("config.toml")
}
