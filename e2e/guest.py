"""The computer that a check controls: a virtual machine that QEMU starts from the image, and that
forgets everything at its end.
"""

import json
import re
import shutil
import socket
import subprocess
import tempfile
import time
from pathlib import Path

HERE = Path(__file__).resolve().parent

# The number that the scene shows first.
START = 0x1B

# How many seconds the guest may take to start, and for each thing it is asked for.
# It only ends what would never end by itself: a busy computer can need minutes.
LIMIT = 300

# The desktop gets no keyboard or mouse but those of OS Services, so whether it has any says it all.
# Only Xorg has a pair of its own from the start, which is what OS Services uses there.
DEVICES = """cat > /run/udev/rules.d/90-e2e.rules <<'RULES'
KERNEL=="event*", ENV{LIBINPUT_IGNORE_DEVICE}="1"
KERNEL=="event*", ATTRS{name}=="IP-KVM OS Services", ENV{LIBINPUT_IGNORE_DEVICE}="0"
RULES
udevadm control --reload && udevadm trigger --settle --subsystem-match=input"""

# Its argument is for `programs.sh`.
SIGN_IN = (
    ". /opt/e2e/desktop.sh && systemd-run --quiet --unit=desktop -p User=test -p PAMName=login"
    " -p TTYPath=/dev/tty1 -p StandardInput=tty -p StandardOutput=journal"
    " -E XDG_SESSION_TYPE=$type -E OS_SERVICES={!r} sh -c '. /opt/e2e/desktop.sh && desktop'"
)


class Inconclusive(Exception):
    """Something that the check needs is not there, so it says nothing about the programs."""


class Guest:
    def __init__(self, image, folder):
        self.folder = folder
        # What nobody needs afterwards: the key, and what the guest writes to its disk.
        self.scratch = tempfile.TemporaryDirectory(dir=folder)
        self.ssh_config, key = f"{self.scratch.name}/ssh_config", f"{self.scratch.name}/key"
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
                    # The second monitor is not connected until a check says so.
                    *("-device", "virtio-vga,id=screen,xres=1280,yres=720,max_outputs=2"),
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

    def __enter__(self):
        return self

    def __exit__(self, *_):
        # Whoever stops a run waits for nothing else.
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

    def wait_until(self, happened, otherwise):
        deadline = time.monotonic() + LIMIT
        while not happened():
            if time.monotonic() > deadline:
                raise Inconclusive(f"{otherwise} within {LIMIT} s")
            self.expect_running()
            time.sleep(0.2)

    def start(self):
        """Waits until the guest has started and takes commands."""
        self.ask_qemu("qmp_capabilities")
        ports = self.ask_qemu("human-monitor-command", **{"command-line": "info usernet"})
        port = re.search(r"HOST_FORWARD\]\s+\d+\s+127\.0\.0\.1\s+(\d+)", ports)[1]
        Path(self.ssh_config).write_text(
            f"HostName 127.0.0.1\nPort {port}\nUser root\nIdentityFile {self.scratch.name}/key\n"
            "IdentitiesOnly yes\nIdentityAgent none\nBatchMode yes\nConnectTimeout 60\n"
            "LogLevel ERROR\nStrictHostKeyChecking no\nUserKnownHostsFile /dev/null\n"
        )
        # ssh itself ends with 255, as it does until the guest answers.
        started = "systemctl is-system-running --wait"
        self.wait_until(lambda: self.run(started).returncode != 255, "the guest did not start")
        self.ssh("install --directory --owner=test /opt/e2e /opt/e2e/evidence")
        self.ssh(DEVICES)

    def run(self, command, limit=LIMIT):
        """Runs a command as root and returns what became of it."""
        return self.call(["ssh", "-F", self.ssh_config, "guest", command], command, limit)

    def ssh(self, command):
        """Runs a command as root that has to succeed, and returns its output."""
        done = self.run(command)
        if done.returncode != 0:
            raise Inconclusive(f"{command} ended with {done.returncode}: {done.stderr.strip()}")
        return done.stdout

    def copy(self, *paths):
        """Copies files to or from the guest, whose paths start with `guest:`."""
        done = self.call(["scp", "-F", self.ssh_config, "-r", *paths], f"copying {paths[0]}")
        if done.returncode != 0:
            raise Inconclusive(f"copying {paths[0]} failed: {done.stderr.strip()}")

    def call(self, program, name, limit=LIMIT):
        try:
            return subprocess.run(
                program, stdin=subprocess.DEVNULL, capture_output=True, text=True, timeout=limit
            )
        except subprocess.TimeoutExpired:
            self.expect_running()
            raise Inconclusive(f"the guest did not finish within {limit} s: {name}") from None

    def sign_in(self, os_services):
        """Starts the desktop of `test` with OS Services, whose arguments these are, and waits until the
        scene is on the screen.
        """
        self.ssh(SIGN_IN.format(os_services))
        self.wait_until(lambda: self.shows(START, "Virtual-1"), "the scene was not on the screen")

    def shows(self, number, monitor):
        """Whether `monitor`, as QEMU itself has it, shows `number` as the scene paints it."""
        picture = Path(self.scratch.name, "screen.ppm")
        head = int(monitor.removeprefix("Virtual-")) - 1
        self.ask_qemu("screendump", device="screen", head=head, filename=str(picture))
        _, size, _, pixels = picture.read_bytes().split(b"\n", 3)
        width, height = map(int, size.split())
        return all(
            pixels[3 * (y * width + (2 * column + 1) * width // 16)] == 255 * (bits >> (7 - column) & 1)
            for y, bits in ((height // 4, number), (height * 3 // 4, ~number))
            for column in range(8)
        )

    def save_screen(self, monitor):
        file = f"{self.folder}/screen-{monitor + 1}.png"
        self.ask_qemu("screendump", device="screen", head=monitor, filename=file, format="png")

    def collect(self):
        """Brings back what explains the run, each piece as far as there is one."""
        for bring in (
            lambda: self.save_screen(0),
            lambda: self.save_screen(1),
            lambda: self.ssh("journalctl --boot --output short-monotonic > /opt/e2e/evidence/journal.log"),
            lambda: self.copy("guest:/opt/e2e/evidence/.", self.folder),
        ):
            try:
                bring()
            except Inconclusive as error:
                print(f"some evidence is missing: {error}")
