"""Drive a Windows app on the desktop session and screenshot each state.

Dev-only helper for checking RapidCap's UI by eye. Run it in the interactive
session (e.g. through a one-shot scheduled task with /IT):

    pythonw ui_drive.py <steps.json> <outdir>

Steps: ["launch", screen?]  ["title", name|"=exact"|"*"]  ["proc", "X.exe"]
       ["front"]  ["move"|"click"|"dbl"|"rclick"|"down", x, y]  ["up"]
       ["scroll", x, y, clicks]  ["key", "ctrl+shift+69"]  ["wait", s]
       ["shot", name] (screen crop of the target)  ["pshot", title|"*", name]
       (PrintWindow)  ["screen", name]  ["list"]  ["fg"]  ["close"]
x, y are physical pixels from the target window's top-left. Input is only
sent while the target app owns the foreground and the pixel under the
cursor, so nothing ever lands in another app's window.
"""

import ctypes
import ctypes.wintypes as w
import json
import os
import subprocess
import sys
import time
import traceback

from PIL import Image, ImageGrab

user32 = ctypes.windll.user32
gdi32 = ctypes.windll.gdi32
user32.SetProcessDpiAwarenessContext(ctypes.c_void_p(-4))

# DRIVE_EXE (or a `drive-exe.txt` beside this script, since the scheduled task
# does not inherit env) runs another copy: FancyZones remembers zones per exe
# path, so a copy it has never seen opens at the app's own size.
_exe_file = os.path.join(os.path.dirname(os.path.abspath(__file__)), "drive-exe.txt")
EXE = (os.environ.get("DRIVE_EXE")
       or (open(_exe_file).read().strip() if os.path.exists(_exe_file) else "")
       or os.path.expandvars(r"%LOCALAPPDATA%\Programs\RapidCap\RapidCap.exe"))
VK = {"esc": 0x1B, "enter": 0x0D, "space": 0x20, "tab": 0x09, "left": 0x25,
      "right": 0x27, "ctrl": 0x11, "shift": 0x10, "alt": 0x12, "del": 0x2E}
POINTER_OPS = ("move", "click", "dbl", "rclick", "scroll", "down")


def pids(name):
    # No `tasklist`: from pythonw each child flashes a console window, which
    # steals the foreground and trips the input guard.
    kernel32 = ctypes.windll.kernel32
    psapi = ctypes.windll.psapi
    arr = (w.DWORD * 4096)()
    got = w.DWORD()
    psapi.EnumProcesses(arr, ctypes.sizeof(arr), ctypes.byref(got))
    found = set()
    for pid in arr[: got.value // ctypes.sizeof(w.DWORD)]:
        h = kernel32.OpenProcess(0x1000, False, pid)  # QUERY_LIMITED_INFORMATION
        if not h:
            continue
        buf = ctypes.create_unicode_buffer(520)
        size = w.DWORD(520)
        if kernel32.QueryFullProcessImageNameW(h, 0, buf, ctypes.byref(size)):
            if os.path.basename(buf.value).lower() == name.lower():
                found.add(pid)
        kernel32.CloseHandle(h)
    return found


def windows(owner):
    found = []

    @ctypes.WINFUNCTYPE(w.BOOL, w.HWND, w.LPARAM)
    def visit(hwnd, _):
        pid = w.DWORD()
        user32.GetWindowThreadProcessId(hwnd, ctypes.byref(pid))
        if pid.value in owner and user32.IsWindowVisible(hwnd):
            buf = ctypes.create_unicode_buffer(256)
            user32.GetWindowTextW(hwnd, buf, 256)
            found.append((hwnd, buf.value))
        return True

    user32.EnumWindows(visit, 0)
    return found


def rect(hwnd):
    r = w.RECT()
    user32.GetWindowRect(hwnd, ctypes.byref(r))
    return r


def print_window(hwnd):
    r = rect(hwnd)
    wd, ht = r.right - r.left, r.bottom - r.top
    if wd <= 0 or ht <= 0:
        return None
    hdc = user32.GetWindowDC(hwnd)
    mdc = gdi32.CreateCompatibleDC(hdc)
    bmp = gdi32.CreateCompatibleBitmap(hdc, wd, ht)
    gdi32.SelectObject(mdc, bmp)
    user32.PrintWindow(hwnd, mdc, 2)

    class BIH(ctypes.Structure):
        _fields_ = [("biSize", w.DWORD), ("biWidth", w.LONG), ("biHeight", w.LONG),
                    ("biPlanes", w.WORD), ("biBitCount", w.WORD), ("biCompression", w.DWORD),
                    ("biSizeImage", w.DWORD), ("biXPelsPerMeter", w.LONG),
                    ("biYPelsPerMeter", w.LONG), ("biClrUsed", w.DWORD), ("biClrImportant", w.DWORD)]

    bih = BIH(ctypes.sizeof(BIH), wd, -ht, 1, 32, 0, 0, 0, 0, 0, 0)
    buf = ctypes.create_string_buffer(wd * ht * 4)
    gdi32.GetDIBits(mdc, bmp, 0, ht, buf, ctypes.byref(bih), 0)
    gdi32.DeleteObject(bmp)
    gdi32.DeleteDC(mdc)
    user32.ReleaseDC(hwnd, hdc)
    return Image.frombuffer("RGBA", (wd, ht), buf, "raw", "BGRA", 0, 1).convert("RGB")


def main():
    steps = json.load(open(sys.argv[1], encoding="utf8"))
    out = sys.argv[2]
    os.makedirs(out, exist_ok=True)
    log = open(os.path.join(out, "log.txt"), "w", encoding="utf8")
    state = {"want": "RapidCap", "proc": "RapidCap.exe"}

    def target():
        want = state["want"]
        for hwnd, title in windows(pids(state["proc"])):
            if (want == "*" or title == want or (want.startswith("=") and title == want[1:])
                    or (want != "RapidCap" and not want.startswith("=") and want in title)):
                return hwnd
        return None

    def at(x, y):
        r = rect(target())
        user32.SetCursorPos(r.left + x, r.top + y)
        time.sleep(0.25)

    def click(down, up, n=1):
        for _ in range(n):
            user32.mouse_event(down, 0, 0, 0, 0)
            user32.mouse_event(up, 0, 0, 0, 0)
            time.sleep(0.06)

    def key(names):
        vks = [VK[n] if n in VK else int(n) for n in names.split("+")]
        for v in vks:
            user32.keybd_event(v, 0, 0, 0)
        for v in reversed(vks):
            user32.keybd_event(v, 0, 2, 0)

    def input_allowed(s):
        mine = pids(state["proc"])
        fg = w.DWORD()
        user32.GetWindowThreadProcessId(user32.GetForegroundWindow(), ctypes.byref(fg))
        ok = fg.value in mine
        # A pointer op is safe whenever the pixel under the cursor is ours
        # (checked below): the click lands in our window whoever owns the
        # keyboard. Keys need the foreground.
        if s[0] in POINTER_OPS:
            ok = True
        if s[0] in POINTER_OPS and not target():
            ok = False
        if ok and s[0] in POINTER_OPS:
            r = rect(target())
            hw = user32.WindowFromPoint(w.POINT(r.left + s[1], r.top + s[2]))
            hp = w.DWORD()
            user32.GetWindowThreadProcessId(hw, ctypes.byref(hp))
            ok = hp.value in mine
            state["why"] = f"point owner pid {hp.value}, mine {sorted(mine)}"
        return ok, fg.value

    for i, s in enumerate(steps):
        try:
            op = s[0]
            if op in POINTER_OPS + ("key",):
                ok, fg = input_allowed(s)
                if not ok:
                    log.write(f"{i} {s} ABORT: target not in front (fg pid {fg}; {state.get('why', '')}), no input sent\n")
                    break
            if op == "title":
                state["want"] = s[1]
            elif op == "proc":
                state["proc"] = s[1]
            elif op == "close":
                user32.PostMessageW(target(), 0x0010, 0, 0)
                time.sleep(1)
            elif op == "front":
                h = target()
                user32.ShowWindow(h, 9)
                user32.keybd_event(0x12, 0, 0, 0)
                user32.keybd_event(0x12, 0, 2, 0)
                user32.SetForegroundWindow(h)
                time.sleep(0.3)
            elif op == "move":
                at(s[1], s[2])
            elif op == "click":
                at(s[1], s[2]); click(2, 4)
            elif op == "dbl":
                at(s[1], s[2]); click(2, 4, 2)
            elif op == "rclick":
                at(s[1], s[2]); click(8, 16)
            elif op == "down":
                at(s[1], s[2]); user32.mouse_event(2, 0, 0, 0, 0)
            elif op == "up":
                user32.mouse_event(4, 0, 0, 0, 0)
            elif op == "scroll":
                at(s[1], s[2]); user32.mouse_event(0x800, 0, 0, s[3] * 120, 0)
            elif op == "key":
                key(s[1])
            elif op == "hotkey":
                # A global hotkey goes to whatever app is in front, which is
                # the point: it tests RapidCap taking focus from another app.
                # Only chords the app registers, so the other app gets nothing.
                if "44" not in s[1].split("+") and "ctrl+alt+shift" not in s[1]:
                    log.write(f"{i} {s} ABORT: not a RapidCap global chord\n")
                    break
                key(s[1])
            elif op == "wait":
                time.sleep(s[1])
            elif op == "launch":
                subprocess.run(["taskkill", "/F", "/IM", "RapidCap.exe"], capture_output=True, creationflags=0x08000000)
                for _ in range(40):
                    if not pids("RapidCap.exe"):
                        break
                    time.sleep(0.25)
                time.sleep(1)
                env = dict(os.environ)
                if len(s) > 1 and s[1]:
                    env["RAPIDCAP_SCREEN"] = s[1]
                env["RAPIDCAP_CAPTURABLE"] = "1"
                subprocess.Popen([EXE], env=env)
                for _ in range(40):
                    if target():
                        break
                    time.sleep(0.25)
                time.sleep(1.5)
            elif op == "shot":
                time.sleep(0.35)
                r = rect(target())
                ImageGrab.grab((r.left, r.top, r.right, r.bottom), all_screens=True).save(
                    os.path.join(out, f"{s[1]}.png"))
            elif op == "pshot":
                time.sleep(0.3)
                for h, t in windows(pids(state["proc"])):
                    if s[1] == "*" or s[1] in t:
                        img = print_window(h)
                        if img:
                            img.save(os.path.join(out, f"{s[2]}-{h}.png"))
            elif op == "screen":
                time.sleep(0.35)
                ImageGrab.grab(all_screens=True).save(os.path.join(out, f"{s[1]}.png"))
            elif op == "list":
                for h, t in windows(pids(state["proc"])):
                    r = rect(h)
                    log.write(f"   win {h} {t!r} {r.left},{r.top} {r.right - r.left}x{r.bottom - r.top}\n")
            elif op == "fg":
                buf = ctypes.create_unicode_buffer(300)
                user32.GetWindowTextW(user32.GetForegroundWindow(), buf, 300)
                log.write(f"   fg {buf.value!r}\n")
            log.write(f"{i} {s} ok t={time.monotonic():.2f}\n")
        except Exception:
            log.write(f"{i} {s} FAIL {traceback.format_exc()}\n")
    log.write("DONE\n")
    log.close()


if __name__ == "__main__":
    main()
