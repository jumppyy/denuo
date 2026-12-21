"""Opens the real denuo.exe window on Windows and uses it like a person would:
sees the clips, plays one, renames it, deletes it. Run by the GitHub build.

Usage: python tests/window_test.py target/release/denuo.exe
"""
import base64, io, os, shutil, subprocess, sys, time
from pathlib import Path

from PIL import Image, ImageGrab
from playwright.sync_api import sync_playwright

exe = Path(sys.argv[1]).resolve()
shots = Path("shots"); shots.mkdir(exist_ok=True)
clips = Path.home() / "Videos" / "Denuo"
clips.mkdir(parents=True, exist_ok=True)
sample = Path(__file__).with_name("sample.mp4")


def names():
    return sorted(p.name for p in clips.glob("*.mp4"))


def start(*args):
    env = dict(os.environ, DENUO_TEST_PORT="9222")
    return subprocess.Popen([str(exe), *args], env=env)


def running():
    out = subprocess.run(["tasklist", "/FI", "IMAGENAME eq denuo.exe", "/FO", "CSV", "/NH"], capture_output=True, text=True).stdout
    return out.count("denuo.exe")


def attach(p):
    for _ in range(60):
        try:
            page = p.chromium.connect_over_cdp("http://127.0.0.1:9222").contexts[0].pages[0]
            page.wait_for_function("document.title === 'Denuo'")
            return page
        except Exception as e:
            err = e
            time.sleep(1)
    ImageGrab.grab().save(shots / "failed.png")
    raise err


log = Path(os.environ["LOCALAPPDATA"]) / "Denuo" / "denuo.log"
try:
    with sync_playwright() as p:
        # No game, no clips, nothing running: starting Denuo by hand opens the window.
        start()
        page = attach(p)
        page.get_by_text("No clips yet").wait_for()
        time.sleep(4)
        page.screenshot(path=shots / "1-empty.png")
        print("status:", page.locator("#status").inner_text())
        assert page.locator("#status.ready").count() == 1, "the recorder isn't running"

        # Clips that appear while the window is open show up by themselves.
        for n in ["cs2_2026-12-21_20-14-05", "cs2_2026-12-20_22-10-41", "RocketLeague_2026-12-20_19-02-11", "Best ace & 100% luck å"]:
            shutil.copy(sample, clips / f"{n}.mp4")
        page.locator(".clip").nth(3).wait_for(timeout=10000)
        page.wait_for_function("[...document.querySelectorAll('.pic')].every(e => e.style.backgroundImage && e.lastChild.textContent === '0:05')", timeout=30000)
        page.screenshot(path=shots / "2-clips.png")
        ImageGrab.grab().save(shots / "3-desktop.png")

        # Search and filter.
        page.fill("#search", "rocket"); assert page.locator(".clip").count() == 1
        page.fill("#search", ""); page.get_by_role("button", name="cs2", exact=True).click()
        assert page.locator(".clip").count() == 2
        page.get_by_role("button", name="All games").click()

        # Play, including a jump to near the end.
        page.locator(".clip", has_text="RocketLeague").click()
        page.wait_for_function("document.querySelector('#video').currentTime > 0.5", timeout=20000)
        page.evaluate("document.querySelector('#video').currentTime = 4")
        page.wait_for_function("document.querySelector('#video').currentTime > 4.2", timeout=20000)
        page.screenshot(path=shots / "4-player.png")

        # Rename: refuses a name that's taken, then works.
        page.click("#rename"); page.fill("#newName", "cs2_2026-12-21_20-14-05"); page.click("#renameOk")
        page.get_by_text("already a clip with that name").wait_for()
        page.fill("#newName", "Overtime goal"); page.click("#renameOk")
        page.wait_for_function("document.querySelector('#title').textContent === 'Overtime goal'")
        assert "Overtime goal.mp4" in names() and len(names()) == 4, names()

        # Delete while it's open in the player.
        page.click("#delete"); page.click("#deleteOk")
        page.wait_for_function("document.querySelectorAll('.clip').length === 3")
        assert "Overtime goal.mp4" not in names() and len(names()) == 3, names()

        # Starting Denuo again must not open a second window or recorder.
        before = running()
        start(); time.sleep(4)
        assert running() == before == 2, (before, running())

        # Closing the window ends it; the recorder stays, and the window opens again.
        subprocess.run(["powershell", "-c", "Get-Process denuo | ? MainWindowTitle -eq 'Denuo' | % { $_.CloseMainWindow() }"], check=True)
        time.sleep(4)
        assert running() == 1, running()
        ps = subprocess.run(["powershell", "-c", "(Get-Process denuo).WorkingSet64 / 1MB"], capture_output=True, text=True).stdout.strip()
        print("recorder alone, no game, MB:", ps)
        start("--library")
        page = attach(p)
        page.locator(".clip").nth(2).wait_for(timeout=10000)
        print("OK")
finally:
    subprocess.run(["taskkill", "/IM", "denuo.exe", "/F", "/T"], capture_output=True)
    if "--print-shots" in sys.argv:  # small copies in the build log, for when the files can't be downloaded
        for f in sorted(shots.glob("*.png")):
            b = io.BytesIO(); im = Image.open(f).convert("RGB"); im.thumbnail((1000, 1000)); im.save(b, "JPEG", quality=70)
            t = base64.b64encode(b.getvalue()).decode()
            for i in range(0, len(t), 4000):
                print(f"SHOT {f.stem} {t[i:i + 4000]}")
    print(log.read_text(encoding="utf-8", errors="replace") if log.exists() else "no log")
