"""Run ui_drive.py in the interactive desktop session and wait for it.

usage: python run_drive.py <steps.json> <outdir> [--install]
--install first copies dist/RapidCap over the installed app.
Refuses to drive the UI while a game is running.
"""

import os
import re
import shutil
import subprocess
import sys
import time
from pathlib import Path

HERE = Path(__file__).resolve().parent
REPO = HERE.parent.parent
GAMES = re.compile(r"cs2|csgo|valorant|dota|fortnite|r5apex|gta|eldenring", re.I)
INSTALLED = Path(os.environ["LOCALAPPDATA"]) / "Programs" / "RapidCap"


def game_running():
    out = subprocess.run(["tasklist", "/FO", "CSV", "/NH"], capture_output=True, text=True).stdout
    return [line for line in out.splitlines() if GAMES.search(line.split(",")[0])]


def install():
    subprocess.run(["taskkill", "/F", "/IM", "RapidCap.exe"], capture_output=True)
    for _ in range(40):
        if "RapidCap.exe" not in subprocess.run(
                ["tasklist", "/FI", "IMAGENAME eq RapidCap.exe", "/NH"],
                capture_output=True, text=True).stdout:
            break
        time.sleep(0.25)
    time.sleep(1)
    shutil.rmtree(INSTALLED, ignore_errors=True)
    shutil.copytree(REPO / "dist" / "RapidCap", INSTALLED)


def main():
    steps, out = Path(sys.argv[1]).resolve(), Path(sys.argv[2]).resolve()
    if game_running():
        print("GAME-RUNNING: not driving the UI")
        sys.exit(1)
    if "--install" in sys.argv:
        install()
    shutil.rmtree(out, ignore_errors=True)
    pyw = sys.executable.replace("python.exe", "pythonw.exe")
    if not os.path.exists(pyw):
        pyw = sys.executable
    task = f'"{pyw}" "{HERE / "ui_drive.py"}" "{steps}" "{out}"'
    subprocess.run(["schtasks", "/Create", "/TN", "RapidCapDrive", "/TR", task, "/SC", "ONCE",
                    "/ST", "23:59", "/F", "/IT"], capture_output=True)
    subprocess.run(["schtasks", "/Run", "/TN", "RapidCapDrive"], capture_output=True)
    log = out / "log.txt"
    for _ in range(300):
        if log.exists() and "DONE" in log.read_text(errors="ignore"):
            break
        time.sleep(1)
    subprocess.run(["schtasks", "/Delete", "/TN", "RapidCapDrive", "/F"], capture_output=True)
    print(log.read_text(errors="ignore") if log.exists() else "no log")


if __name__ == "__main__":
    main()
