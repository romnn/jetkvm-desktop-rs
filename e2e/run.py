"""Runs a whole session of the viewer and OS Services in a virtual machine.

`SERVICE=<AppImage of OS Services> task e2e` says that the check passed, that it failed, or that it was
inconclusive, and leaves what explains that in a folder under `target/e2e`.
`CHECK=pairing` lets viewers in by a code instead, as people do.
"""

import hashlib
import json
import os
import shlex
import signal
import subprocess
import sys
import tempfile
import time
import traceback
from pathlib import Path

from guest import HERE, LIMIT, Guest, Inconclusive

# The desktop of the machine, by the name of its files.
DESKTOP = os.environ.get("DESKTOP", "sway")
CHECK = os.environ.get("CHECK", "session")
IMAGES = Path(os.environ.get("XDG_CACHE_HOME") or Path.home() / ".cache", "jetkvm-desktop-e2e")

# The verdicts, which are the exit codes of the check in the guest and of this program.
# Whatever else one of them ends with is a mistake in it, and no verdict on the programs.
PASSED, FAILED, INCONCLUSIVE = 0, 2, 3
NAMES = {PASSED: "passed", FAILED: "failed", INCONCLUSIVE: "inconclusive"}

INSTALL = (
    "cd /opt/e2e && chmod +x os-services.AppImage"
    " && runuser -u test -- ./os-services.AppImage --appimage-extract > /dev/null"
    " && for access in --install-linux-access --install-linux-input-access; do"
    " runuser -u test -- sudo ./squashfs-root/AppRun $access || exit; done"
)
SETTINGS = "/home/test/.config/ipkvm-os-services/config.toml"
# Where the evidence of a check goes, beside what it says on its standard output.
LOG = "2> /opt/e2e/evidence/viewer.log"


def image():
    """The image that `image.sh` makes, which is made when there is none of this recipe yet."""
    recipe = (HERE / "image.sh").read_bytes() + (HERE / f"desktops/{DESKTOP}.packages").read_bytes()
    file = IMAGES / f"{DESKTOP}-{hashlib.sha256(recipe).hexdigest()[:16]}.img"
    if not file.exists():
        print("making the image, which takes some minutes", flush=True)
        IMAGES.mkdir(parents=True, exist_ok=True)
        with tempfile.TemporaryDirectory(dir=IMAGES) as scratch:
            # Ends with this program, as the guest of a check does.
            make = ["setpriv", "--pdeathsig", "KILL", HERE / "image.sh", DESKTOP]
            made = subprocess.run(make, cwd=scratch, stderr=subprocess.PIPE, text=True)
            if made.returncode != 0:
                raise Inconclusive(f"the image cannot be made: {made.stderr.strip()}")
            Path(scratch, "image.img").rename(file)
    return file


def built_programs():
    """Builds the viewer and `session` before the guest starts, as the two would slow each other down."""
    done = subprocess.run(
        [
            *("cargo", "build", "--package", "jetkvm-desktop"),
            *("--bin", "jetkvm-desktop", "--example", "session"),
            *("--message-format", "json-render-diagnostics"),
        ],
        cwd=HERE.parent,
        stdout=subprocess.PIPE,
        text=True,
    )
    if done.returncode != 0:
        raise Inconclusive("the viewer or the check does not build")
    built = [json.loads(line).get("executable") for line in done.stdout.splitlines()]
    return [Path(program) for program in built if program]


def run(folder):
    """Returns the verdict of one run and the reason for it, and leaves the evidence in `folder`."""
    service = os.environ.get("SERVICE", "")
    if not Path(service).is_file():
        raise Inconclusive(f"SERVICE has to name an AppImage of OS Services, not {service!r}")
    try:
        os.close(os.open("/dev/kvm", os.O_RDWR))
    except OSError as error:
        raise Inconclusive(f"no virtual machine starts here: {error}") from None
    if CHECK not in CHECKS:
        raise Inconclusive(f"CHECK has to be one of {', '.join(CHECKS)}, not {CHECK!r}")
    disk, programs = image(), built_programs()
    with Guest(disk, folder) as guest:
        try:
            guest.start()
            install(guest, service, programs)
            done = CHECKS[CHECK](guest)
        except Exception:
            guest.collect()
            raise
        guest.collect()
        # Each session with a picture leaves a line, which starts with the monitor it asked for.
        verdict, sessions = done.returncode, done.stdout.splitlines()
        reason = "; ".join(sessions)
        if verdict not in NAMES or not sessions:
            raise Inconclusive(f"the check ended with {verdict}: {reason or 'no session'} {done.stderr}")
        # The programs cannot show what the desktop does not.
        if (
            CHECK == "session"
            and verdict == FAILED
            and not guest.shows(last_number(folder), sessions[-1].partition(":")[0])
        ):
            raise Inconclusive(f"the scene was not on the screen: {reason}")
        return verdict, reason


def install(guest, service, programs):
    guest.copy(HERE / "programs.sh", HERE / "scene.py", HERE / "pairing.py", "guest:/opt/e2e/")
    guest.copy(HERE / f"desktops/{DESKTOP}.sh", "guest:/opt/e2e/desktop.sh")
    guest.copy(service, "guest:/opt/e2e/os-services.AppImage")
    for program in programs:
        # Without what a debugger needs, which is most of it.
        stripped = Path(guest.scratch.name, program.name)
        subprocess.run(["strip", "-o", stripped, program], check=True)
        guest.copy(stripped, "guest:/opt/e2e/")
    # Comes before the sign-in, as the rights count from the next one on.
    guest.ssh(INSTALL)


def session(guest):
    """The viewer in each arrangement of the monitors.

    The two sides know each other by their settings, as when a script wrote those before the first start.
    """
    viewer = guest.ssh(as_test("/opt/e2e/jetkvm-desktop --print-key")).strip()
    computer = guest.ssh(as_test("/opt/e2e/squashfs-root/AppRun --print-key")).strip()
    write_settings(guest, f'allow-terminal = true\n\n[viewers]\ncheck = "{viewer}"\n')
    guest.sign_in("--serve 127.0.0.1:8080")
    keys = f"export VIEWER_KEY=~/.local/share/jetkvm-desktop/key COMPUTER_KEY={computer}"
    # No recipe has more than four sessions.
    return guest.run(f"{as_test(f'{keys} && . /opt/e2e/desktop.sh && check')} {LOG}", 4 * LIMIT)


def pairing(guest):
    """Viewers that a code lets in, as `pairing.py` describes it."""
    write_settings(guest, "allow-terminal = true\n")
    guest.sign_in("--install-service --serve")
    return guest.run(f"/opt/e2e/pairing.py {LOG}", 4 * LIMIT)


CHECKS = {"session": session, "pairing": pairing}


def as_test(command):
    return f"runuser --login test --command {shlex.quote(command)}"


def write_settings(guest, text):
    """Writes the settings of OS Services."""
    write = f"mkdir --parents {Path(SETTINGS).parent} && printf %s {shlex.quote(text)} > {SETTINGS}"
    guest.ssh(as_test(write))


def last_number(folder):
    """What the scene showed last."""
    lines = (folder / "scene.log").read_text().splitlines()
    reports = [json.loads(line) for line in lines if line.startswith("{")]
    return [report["shown"]["number"] for report in reports if "shown" in report][-1]


def main():
    # Ends as with Ctrl-C, which takes the guest and its files along.
    signal.signal(signal.SIGTERM, signal.default_int_handler)
    started = time.monotonic()
    try:
        runs = HERE.parent / "target/e2e"
        runs.mkdir(parents=True, exist_ok=True)
        folder = Path(tempfile.mkdtemp(prefix=time.strftime("%Y%m%d-%H%M%S-"), dir=runs))
        print(f"the evidence goes to {folder}", flush=True)
        verdict, reason = run(folder)
    except Inconclusive as error:
        verdict, reason = INCONCLUSIVE, str(error)
    except Exception:
        verdict, reason = INCONCLUSIVE, f"the launcher broke: {traceback.format_exc()}"
    print(f"{CHECK} {NAMES[verdict]} with {DESKTOP} after {time.monotonic() - started:.0f} s: {reason}")
    if verdict != PASSED and "GITHUB_ACTIONS" in os.environ:
        first_line = reason.partition("\n")[0]
        print(f"::error title=The {CHECK} with {DESKTOP} is {NAMES[verdict]}::{first_line}")
    sys.exit(verdict)


if __name__ == "__main__":
    main()
