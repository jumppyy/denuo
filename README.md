# Denuo

A low-RAM game clipper for Windows. It keeps the last few minutes of your game on disk (not in RAM) and saves an MP4 when you press **F8**.

## The window

Start Denuo from the Start menu, or click its icon by the clock. You don't need a game running. The window shows all your clips by day: play them, search, filter by game, rename, delete (to the Recycle Bin) or show them in the folder.

The window is separate from the recorder. Close it and recording carries on in the background; it uses no memory while closed. Right-click the icon by the clock for the menu, including Quit.

The window uses Microsoft Edge WebView2, which is part of Windows 11 and most Windows 10 PCs.

## What it does

1. Every 2 seconds it checks the window in front. If it's a known game, or any window filling a whole monitor, it starts recording.
2. Video is captured with Windows Graphics Capture and encoded on your GPU (NVIDIA, AMD or Intel) to H.264. Frames never leave video memory.
3. Encoded video and audio go into 2-second files in `%LOCALAPPDATA%\Denuo\buffer`. Anything older than the buffer length (default 5 minutes) is deleted.
4. **F8** copies the last 60 seconds into `Videos\Denuo\<game>_<date>.mp4`, without re-encoding, and plays a Windows sound.
5. When the game closes, recording stops. You can still save its last minutes until the next game starts.

Audio tracks in every clip:

| # | Track | Contains |
|---|---|---|
| 1 | Mix | Desktop + microphone (what players and Discord play by default) |
| 2 | Game | Only the game's own sound |
| 3 | Desktop | Everything you hear |
| 4 | Microphone | Your default mic |
| 5 | Discord | Only Discord (silent if Discord isn't running) |

## One-time setup (about 20 minutes)

1. **Visual Studio Build Tools.** Download "Build Tools for Visual Studio" from visualstudio.microsoft.com/downloads (scroll to "Tools for Visual Studio"). In the installer, tick **Desktop development with C++** and install.
2. **Rust.** Go to rustup.rs, download `rustup-init.exe`, run it and press Enter to accept the defaults.
3. Close and reopen any terminal windows so they find Rust.

## Build and run

Double-click **`build-and-run.bat`** in this folder.

The first build downloads libraries and takes a few minutes. Later builds take seconds. It finishes by starting `denuo.exe`.

Or, from a terminal in this folder:

```
cargo build --release
target\release\denuo.exe
```

## Settings

The first run creates `config.toml` next to `denuo.exe`. Edit it in Notepad, save, and restart Denuo.

| Setting | Default | Meaning |
|---|---|---|
| `recording.fps` | 60 | 30, 60, 120 or 144 |
| `recording.max_width` / `max_height` | 2560 / 1440 | Largest output size. Smaller games stay at their own size |
| `recording.bitrate_mbps` | 35 | 20 for 1080p60, 35 for 1440p60, 60 to 80 for 1440p144 |
| `recording.buffer_minutes` | 5 | How much is kept on disk |
| `recording.clip_seconds` | 60 | Length of a saved clip |
| `recording.capture` | "window" | Use "monitor" if a game records as black |
| `audio.*` | all true | Turn tracks on or off |
| `hotkeys.save_clip` | "F8" | For example "Alt+F9" or "Ctrl+Shift+S" |
| `games.include` | popular games | Program names that are always recorded |
| `games.exclude` | browsers, launchers... | Program names that are never recorded |

To find a game's program name, open Task Manager, right-click the game, then **Go to details**.

## Testing checklist (milestone gates)

Please try these and send me the log (right-click the icon by the clock, Open log) and what you saw.

- [ ] **It starts recording.** Start a game. The log shows "Game found", your GPU and encoder, and "Recording WxH at N fps".
- [ ] **F8 saves a clip** within about a second, and the MP4 plays in the Windows Media Player or Films & TV app.
- [ ] **RAM.** Task Manager > Details: `denuo.exe` memory while recording. Target: under 60 MB.
- [ ] **Game FPS cost.** Compare in-game FPS with Denuo running and closed, at 1440p 144fps (fps = 144, bitrate_mbps = 60). Target: under 5% lower.
- [ ] **Audio sync.** Clap on mic during a loud in-game moment, save, and check the tracks line up (VLC: Audio > Audio Track to switch tracks).
- [ ] **Medal baseline.** Same game, same settings: note Medal's RAM in Task Manager for comparison.

## Known limits

- No trimming in the window yet, and settings are edited in a text file.
- Some games block window capture (black video). Set `capture = "monitor"`.
- HDR games will look washed out.
- Game-only and Discord tracks need Windows 10 build 20348 or newer (any Windows 11). On older Windows they're silent.
- A new game clears the previous game's buffer.
- The window is tested on Windows in every build. Recording a real game has not been tested yet, since the build machine has no graphics card.

## How the code is laid out

| File | Job |
|---|---|
| `src/main.rs` | Startup, hotkey, checks for games every 2 seconds |
| `src/library.rs` | The window: serves the page and carries out rename, delete and so on |
| `ui/library.html` | What the window looks like |
| `src/clips.rs` | Lists, renames and reads clips |
| `src/tray.rs` | Icon by the clock and its menu |
| `src/detect.rs` | Decides whether the window in front is a game |
| `src/recorder.rs` | One recording: runs the video and audio threads |
| `src/capture.rs` | Windows Graphics Capture (frames as GPU textures) |
| `src/convert.rs` | GPU scale + colour conversion to NV12 |
| `src/video_encoder.rs` | Hardware H.264 through Media Foundation |
| `src/audio.rs` | WASAPI capture of game, desktop, mic and Discord; mixing |
| `src/timeline.rs` | Keeps audio tracks in sync on one clock |
| `src/aac.rs` | AAC audio encoding (built into Windows) |
| `src/buffer.rs` | The 2-second files on disk and the hotkey save |
| `src/clip.rs` | Writes the MP4 by copying packets |
| `src/config.rs` | Settings in `config.toml` |
