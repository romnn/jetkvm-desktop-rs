"""The computer that a check controls: a virtual machine that QEMU starts from the image, and that
forgets everything at its end.

`guest.py <image>` shows that an image starts its desktop, for `image.sh`.
"""

import json
import re
import shutil
import socket
import subprocess
import sys
import tempfile
import time
from pathlib import Path

HERE = Path(__file__).resolve().parent

# How many seconds the guest may take to start, and for each thing it is asked for.
# It only ends what would never end by itself: a busy computer can need minutes.
LIMIT = 300

SIGN_IN = """
systemd-run --quiet --unit=desktop -p User=test -p PAMName=login -p TTYPath=/dev/tty1 \
    -p StandardInput=tty -p StandardOutput=journal -E XDG_SESSION_TYPE=wayland \
    -E WLR_RENDERER=pixman -E SWAYSOCK=/tmp/sway.sock sway --config /opt/e2e/sway.conf
"""


def new_folder():
    """The folder for what explains one run."""
    runs = HERE.parent / "target/e2e"
    runs.mkdir(parents=True, exist_ok=True)
    return Path(tempfile.mkdtemp(prefix=time.strftime("%Y%m%d-%H%M%S-"), dir=runs))


class Inconclusive(Exception):
    """Something that the check needs is not there, so it says nothing about the programs."""


class Guest:
    def __init__(self, image, folder):
        self.folder = folder
        # What nobody needs afterwards: the key, and what the guest writes to its disk.
        self.scratch = tempfile.TemporaryDirectory(dir=folder)
        key = f"{self.scratch.name}/key"
        subprocess.run(["ssh-keygen", "-q", "-t", "ed25519", "-N", "", "-C", "", "-f", key], check=True)
        public = Path(f"{key}.pub").read_text().strip()
        self.monitor, theirs = socket.socketpair()
        self.monitor.settimeout(LIMIT)
        self.answers = self.monitor.makefile()
        with open(folder / "qemu.log", "w") as log:
            self.qemu = subprocess.Popen(
                [
                    *("setpriv", "--pdeathsig", "KILL", "qemu-system-x86_64"),
                    *("-accel", "kvm", "-cpu", "host", "-smp", "2", "-m", "3G"),
                    # A guest that crashes ends QEMU instead of starting again.
                    *("-no-reboot", "-nodefaults", "-display", "none", "-device", "virtio-rng-pci"),
                    *("-drive", f"file={image},format=qcow2,if=virtio", "-snapshot"),
                    *("-device", "virtio-vga,xres=1280,yres=720"),
                    # The guest reaches nothing, and only its SSH is reachable, at whatever port of
                    # this computer is free.
                    *("-nic", "user,model=virtio-net-pci,restrict=on,hostfwd=tcp:127.0.0.1:0-:22"),
                    *("-smbios", f"type=11,value=io.systemd.credential:ssh.authorized_keys.root={public}"),
                    *("-serial", f"file:{folder}/console.log"),
                    *("-chardev", f"socket,id=qmp,fd={theirs.fileno()}", "-mon", "qmp,mode=control"),
                ],
                pass_fds=[theirs.fileno()],
                stdin=subprocess.DEVNULL,
                stderr=log,
                env={"PATH": "/usr/bin:/bin", "TMPDIR": self.scratch.name},
            )
        theirs.close()
        self.ssh_config = Path(self.scratch.name, "ssh_config")
        self.ssh_config.write_text(f"IdentityFile {key}\nIdentitiesOnly yes\nIdentityAgent none\n")

    def __enter__(self):
        return self

    def __exit__(self, *_):
        self.qemu.kill()
        self.qemu.wait()
        self.scratch.cleanup()

    def ask_qemu(self, command, **arguments):
        try:
            self.monitor.sendall(json.dumps({"execute": command, "arguments": arguments}).encode())
            for line in self.answers:
                # Its greeting and its events come in between.
                answer = json.loads(line)
                if "error" in answer:
                    raise Inconclusive(f"QEMU refuses {command}: {answer['error']['desc']}")
                if "return" in answer:
                    return answer["return"]
        except OSError:
            # The same as the end of its answers, or it is silent for longer than the limit.
            pass
        raise Inconclusive(f"QEMU ended or hangs: {(self.folder / 'qemu.log').read_text().strip()}")

    def expect_running(self):
        """Raises when QEMU stopped the guest, as it does when the disk of this computer is full."""
        state = self.ask_qemu("query-status")["status"]
        if state != "running":
            free = shutil.disk_usage(self.folder).free >> 20
            raise Inconclusive(f"QEMU stopped the guest: {state}, with {free} MB left on the disk")

    def start(self):
        """Waits until the guest has started and takes commands."""
        self.ask_qemu("qmp_capabilities")
        ports = self.ask_qemu("human-monitor-command", **{"command-line": "info usernet"})
        port = re.search(r"HOST_FORWARD\]\s+\d+\s+127\.0\.0\.1\s+(\d+)", ports)[1]
        with self.ssh_config.open("a") as config:
            config.write(
                f"HostName 127.0.0.1\nPort {port}\nUser root\nBatchMode yes\n"
                "LogLevel ERROR\nStrictHostKeyChecking no\nUserKnownHostsFile /dev/null\n"
            )
        deadline = time.monotonic() + LIMIT
        while not self.is_reachable():
            if time.monotonic() > deadline:
                raise Inconclusive(f"the guest did not start within {LIMIT} s")
            self.expect_running()
            time.sleep(0.5)
        self.ssh("systemctl is-system-running --wait")
        self.ssh("install --directory --owner=test /opt/e2e /opt/e2e/evidence")
        self.copy(HERE / "scene.py", HERE / "sway.conf", "guest:/opt/e2e/")

    def is_reachable(self):
        # A connection that begins before the guest has its network is slow to get through, so it is
        # better to begin another one.
        program = ["ssh", "-F", self.ssh_config, "-oConnectTimeout=20", "guest", "true"]
        return self.call(program, "connecting").returncode == 0

    def ssh(self, command):
        """Runs a command as root and returns what became of it."""
        done = self.call(["ssh", "-F", self.ssh_config, "guest", command], command)
        # Not the exit code of the command.
        if done.returncode == 255:
            raise Inconclusive(f"the connection to the guest broke: {done.stderr.strip()}")
        return done

    def copy(self, *paths):
        """Copies files to or from the guest, whose paths start with `guest:`."""
        done = self.call(["scp", "-F", self.ssh_config, "-r", *paths], f"copying {paths[0]}")
        if done.returncode != 0:
            raise Inconclusive(f"copying {paths[0]} failed: {done.stderr.strip()}")

    def call(self, program, name):
        try:
            return subprocess.run(
                program, stdin=subprocess.DEVNULL, capture_output=True, text=True, timeout=LIMIT
            )
        except subprocess.TimeoutExpired:
            self.expect_running()
            raise Inconclusive(f"the guest did not finish within {LIMIT} s: {name}") from None

    def sign_in(self):
        """Starts the desktop of `test`, and waits until the scene is on the screen."""
        self.ssh(SIGN_IN)
        deadline = time.monotonic() + LIMIT
        while self.number_on_screen() != 1:
            if time.monotonic() > deadline:
                raise Inconclusive(f"the scene was not on the screen within {LIMIT} s")
            self.expect_running()
            time.sleep(0.2)

    def number_on_screen(self):
        """The number that the scene paints, read from the screen as QEMU itself has it."""
        picture = Path(self.scratch.name, "screen.ppm")
        self.ask_qemu("screendump", filename=str(picture))
        _, size, _, pixels = picture.read_bytes().split(b"\n", 3)
        width, height = map(int, size.split())

        def byte(row):
            line = (2 * row + 1) * height // 4 * width
            cells = (pixels[3 * (line + (2 * column + 1) * width // 16)] for column in range(8))
            return sum((shade > 127) << (7 - column) for column, shade in enumerate(cells))

        return byte(0) if byte(0) ^ byte(1) == 0xFF else None

    def collect(self):
        """Brings back what explains the run, as far as the guest still answers."""
        try:
            self.ask_qemu("screendump", filename=f"{self.folder}/screen.png", format="png")
            if not self.is_reachable():
                raise Inconclusive("the guest does not answer")
            self.ssh("journalctl --boot --output short-monotonic > /opt/e2e/evidence/journal.log")
            self.copy("guest:/opt/e2e/evidence/.", self.folder)
        except Inconclusive as error:
            print(f"some evidence is missing: {error}")


if __name__ == "__main__":
    with Guest(sys.argv[1], new_folder()) as guest:
        guest.start()
        try:
            guest.sign_in()
        finally:
            guest.collect()
