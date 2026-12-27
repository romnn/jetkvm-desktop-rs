"""Runs a whole session of the viewer and OS Services in a virtual machine.

`SERVICE=<AppImage of OS Services> task e2e` says that the check passed, that it failed, or that it was
inconclusive, and leaves what explains that in a folder under `target/e2e`.
"""

import hashlib
import json
import os
import subprocess
import sys
import time
import traceback
from pathlib import Path

from guest import HERE, Guest, Inconclusive, new_folder

IMAGES = Path(os.environ.get("XDG_CACHE_HOME") or Path.home() / ".cache", "jetkvm-desktop-e2e")
# The public package that `image.sh` says how to fill.
PACKAGE = "romnn/jetkvm-desktop-e2e"

# Python itself ends with 1 when the launcher is broken.
EXIT_CODES = {"passed": 0, "failed": 2, "inconclusive": 3}

INSTALL = """
set -e
cd /opt/e2e
runuser -u test -- ./os-services.AppImage --appimage-extract > /dev/null
for access in --install-linux-access --install-linux-input-access; do
    runuser -u test -- sudo ./squashfs-root/AppRun $access
done
"""
CHECK = (
    "SWAYSOCK=/tmp/sway.sock runuser -u test -- /opt/e2e/session /opt/e2e/evidence"
    " 2> /opt/e2e/evidence/viewer.log"
)


def image():
    """The image with the checksum in `image.digest`, pulled when it is not here yet."""
    digest = (HERE / "image.digest").read_text().strip()
    file = IMAGES / digest
    if not file.exists():
        pull(digest, file)
    with file.open("rb") as content:
        found = hashlib.file_digest(content, "sha256").hexdigest()
    if found != digest:
        raise Inconclusive(f"{file} has the checksum {found}")
    return file


def pull(digest, file):
    token = curl(f"https://ghcr.io/token?scope=repository:{PACKAGE}:pull")
    IMAGES.mkdir(parents=True, exist_ok=True)
    part = file.with_suffix(".part")
    header = f"Authorization: Bearer {json.loads(token)['token']}"
    curl("--header", header, "--output", part, f"https://ghcr.io/v2/{PACKAGE}/blobs/sha256:{digest}")
    part.rename(file)


def curl(*arguments):
    done = subprocess.run(["curl", "-fsSL", "--max-time", "1800", *arguments], capture_output=True, text=True)
    if done.returncode != 0:
        raise Inconclusive(f"the image cannot be pulled: {done.stderr.strip()}")
    return done.stdout


def built_check():
    """Builds the check before the guest starts, as the two would slow each other down."""
    build = ["cargo", "build", "--package", "jetkvm-desktop", "--example", "session"]
    done = subprocess.run(
        [*build, "--message-format", "json-render-diagnostics"],
        cwd=HERE.parent,
        stdout=subprocess.PIPE,
        text=True,
    )
    if done.returncode != 0:
        raise Inconclusive("the check does not build")
    built = map(json.loads, done.stdout.splitlines())
    return next(item["executable"] for item in built if item.get("target", {}).get("name") == "session")


def run(folder):
    """Returns the verdict of one run, whose evidence goes to `folder`."""
    service = os.environ.get("SERVICE", "")
    if not Path(service).is_file():
        raise Inconclusive(f"SERVICE has to name an AppImage of OS Services, not {service!r}")
    try:
        os.close(os.open("/dev/kvm", os.O_RDWR))
    except OSError as error:
        raise Inconclusive(f"no virtual machine starts here: {error}") from None
    disk, check = image(), built_check()
    with Guest(disk, folder) as guest:
        try:
            guest.start()
            guest.copy(service, "guest:/opt/e2e/os-services.AppImage")
            # Without what a debugger needs, which is most of it.
            stripped = Path(guest.scratch.name, "session")
            subprocess.run(["strip", "-o", stripped, check], check=True)
            guest.copy(stripped, "guest:/opt/e2e/")
            # Comes before the sign-in, as the rights count from the next one on.
            installed = guest.ssh(INSTALL)
            if installed.returncode != 0:
                return f"failed: OS Services does not install its access: {installed.stderr.strip()}"
            guest.sign_in()
            checked = guest.ssh(CHECK)
            return checked.stdout.strip() or f"inconclusive: the check ended with {checked.returncode}"
        finally:
            guest.collect()


def main():
    folder = new_folder()
    started = time.monotonic()
    try:
        verdict = run(folder)
    except Inconclusive as reason:
        verdict = f"inconclusive: {reason}"
    except Exception:
        verdict = f"inconclusive: the launcher broke: {traceback.format_exc()}"
    print(f"{verdict}\nafter {time.monotonic() - started:.0f} s, with the evidence in {folder}")
    (folder / "verdict.txt").write_text(verdict + "\n")
    outcome = verdict.partition(":")[0]
    if outcome != "passed" and "GITHUB_ACTIONS" in os.environ:
        print(f"::error title=The session {outcome}::{verdict.splitlines()[0]}")
    sys.exit(EXIT_CODES[outcome])


if __name__ == "__main__":
    main()
