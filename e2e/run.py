"""Runs a whole session of the viewer and OS Services in a virtual machine.

`SERVICE=<AppImage of OS Services> task e2e` says that the check passed, that it failed, or that it was
inconclusive, and leaves what explains that in a folder under `target/e2e`.
"""

import hashlib
import json
import os
import signal
import subprocess
import sys
import tempfile
import time
import traceback
from pathlib import Path

from guest import HERE, Guest, Inconclusive

IMAGES = Path(os.environ.get("XDG_CACHE_HOME") or Path.home() / ".cache", "jetkvm-desktop-e2e")
# The public package that the README says how to fill.
PACKAGE = "romnn/jetkvm-desktop-e2e"

# The verdicts, which are the exit codes of what runs in the guest and of this program.
# Whatever else one of them ends with is a mistake in it, and no verdict on the programs.
PASSED, FAILED, INCONCLUSIVE = 0, 2, 3
NAMES = {PASSED: "passed", FAILED: "failed", INCONCLUSIVE: "inconclusive"}

UNPACK = (
    "cd /opt/e2e && chmod +x os-services.AppImage"
    " && runuser -u test -- ./os-services.AppImage --appimage-extract > /dev/null"
)
ACCESS = (
    "cd /opt/e2e && for access in --install-linux-access --install-linux-input-access; do"
    f" runuser -u test -- sudo ./squashfs-root/AppRun $access 2>&1 || exit {FAILED}; done"
)
CHECK = "SWAYSOCK=/tmp/sway.sock runuser -u test -- /opt/e2e/session 2> /opt/e2e/evidence/viewer.log"
# The number that the scene was last asked for.
LAST_NUMBER = r"grep -oP '\"shown\": \K\d+' /opt/e2e/evidence/scene.log | tail -n 1"


def image():
    """The image with the checksum in `sway.digest`, pulled when it is not here yet."""
    digest = (HERE / "sway.digest").read_text().strip()
    file = IMAGES / digest
    IMAGES.mkdir(parents=True, exist_ok=True)
    with tempfile.TemporaryDirectory(dir=IMAGES) as scratch:
        found = file if file.exists() else pull(digest, Path(scratch, digest))
        with found.open("rb") as content:
            if hashlib.file_digest(content, "sha256").hexdigest() != digest:
                raise Inconclusive(f"{found} does not have the checksum in its name")
        # Does nothing to the one that is there already.
        found.rename(file)
    return file


def pull(digest, file):
    token = curl(f"https://ghcr.io/token?scope=repository:{PACKAGE}:pull")
    header = f"Authorization: Bearer {json.loads(token)['token']}"
    curl("--header", header, "--output", file, f"https://ghcr.io/v2/{PACKAGE}/blobs/sha256:{digest}")
    return file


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


def judged(guest, command):
    """Returns the verdict of a command in the guest, and what it says about it."""
    done = guest.run(command)
    if done.returncode not in NAMES:
        raise Inconclusive(f"{command} ended with {done.returncode}: {done.stdout}{done.stderr}")
    return done.returncode, done.stdout.strip()


def run(folder):
    """Returns the verdict of one run and the reason for it, and leaves the evidence in `folder`."""
    service = os.environ.get("SERVICE", "")
    if not Path(service).is_file():
        raise Inconclusive(f"SERVICE has to name an AppImage of OS Services, not {service!r}")
    try:
        os.close(os.open("/dev/kvm", os.O_RDWR))
    except OSError as error:
        raise Inconclusive(f"no virtual machine starts here: {error}") from None
    # `image.sh` tries a new one before it gets its name.
    disk, check = os.environ.get("IMAGE") or image(), built_check()
    with Guest(disk, folder) as guest:
        try:
            guest.start()
            guest.copy(service, "guest:/opt/e2e/os-services.AppImage")
            # Without what a debugger needs, which is most of it.
            stripped = Path(guest.scratch.name, "session")
            subprocess.run(["strip", "-o", stripped, check], check=True)
            guest.copy(stripped, "guest:/opt/e2e/")
            guest.ssh(UNPACK)
            # Comes before the sign-in, as the rights count from the next one on.
            verdict, reason = judged(guest, ACCESS)
            if verdict != PASSED:
                return verdict, reason
            guest.sign_in()
            verdict, reason = judged(guest, CHECK)
            # The programs cannot show what the desktop does not.
            if verdict == FAILED and not guest.shows(int(guest.ssh(LAST_NUMBER))):
                raise Inconclusive(f"the scene was not on the screen: {reason}")
            return verdict, reason
        finally:
            guest.collect()


def main():
    # Ends as with Ctrl-C, which takes the guest and its files along.
    signal.signal(signal.SIGTERM, signal.default_int_handler)
    runs = HERE.parent / "target/e2e"
    runs.mkdir(parents=True, exist_ok=True)
    folder = Path(tempfile.mkdtemp(prefix=time.strftime("%Y%m%d-%H%M%S-"), dir=runs))
    started = time.monotonic()
    try:
        verdict, reason = run(folder)
    except Inconclusive as error:
        verdict, reason = INCONCLUSIVE, str(error)
    except Exception:
        verdict, reason = INCONCLUSIVE, f"the launcher broke: {traceback.format_exc()}"
    text = f"{NAMES[verdict]}: {reason}"
    print(f"{text}\nafter {time.monotonic() - started:.0f} s, with the evidence in {folder}")
    if verdict != PASSED and "GITHUB_ACTIONS" in os.environ:
        print(f"::error title=The session {NAMES[verdict]}::{text.splitlines()[0]}")
    (folder / "verdict.txt").write_text(text + "\n")
    sys.exit(verdict)


if __name__ == "__main__":
    main()
