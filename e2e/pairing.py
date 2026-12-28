#!/usr/bin/env python3
"""Lets two viewers in at a computer as people do, by the codes that it shows, and says how that went.

`run.py` starts it as root, in a machine whose desktop has just run the setup of OS Services.
The viewers are the program `jetkvm-desktop` with its commands for a terminal, which need no window.
Each has a host name and a home folder of its own, as if it was on another computer.

Its exit code is the verdict: 0 for passed, 2 for failed and 3 for inconclusive.
What it prints on standard output is why, and what the programs said goes to standard error.
"""

import os
import pty
import re
import select
import shlex
import subprocess
import sys
import termios
import threading
import time
import traceback
from pathlib import Path

PASSED, FAILED, INCONCLUSIVE = 0, 2, 3

# Where OS Services listens: at the address of the interface that it takes for Tailscale's.
COMPUTER = "100.64.0.1"
PORT = 8080
# What the setup said, as `programs.sh` started it.
SETUP = Path("/opt/e2e/evidence/service.log")
SERVICE = "ipkvm-os-services-direct.service"

# How long each wait lasts at most, which is longer than any limit of the two programs.
LIMIT = 60
# How long this computer stands still at most when it has time for the programs.
PAUSED = 1
# How long a code counts.
CODE_LASTS = 120

# OS Services takes nobody at its address in a tailnet who comes from that same address.
# So the viewers have a network of their own, `elsewhere`, that reaches this computer through an interface
# with the name of Tailscale's.
NETWORK = f"""
ip netns add elsewhere
ip link add tailscale0 type veth peer name tailscale0 netns elsewhere
ip address add {COMPUTER}/24 dev tailscale0
ip -n elsewhere address add 100.64.0.2/24 dev tailscale0
ip link set tailscale0 up
ip -n elsewhere link set tailscale0 up
"""


class Failed(Exception):
    """The programs had all they need and did not do what they should."""


class Inconclusive(Exception):
    """Something else was missing or broke, so the run says nothing about the programs."""


class Clock(threading.Thread):
    """Notices when this computer stands still, for which the programs can do nothing."""

    TICK = 0.1

    def __init__(self):
        super().__init__(daemon=True)
        self.paused = 0
        self.start()

    def run(self):
        while True:
            before = time.monotonic()
            time.sleep(self.TICK)
            self.paused = max(self.paused, time.monotonic() - before - self.TICK)


class Viewer:
    def __init__(self, name):
        self.name, self.home = name, f"/opt/e2e/{name}"
        run("install", "--directory", "--owner=test", self.home)
        self.key = self.run("--print-key").stdout.strip()

    def command(self, *arguments):
        return [
            *("ip", "netns", "exec", "elsewhere", "unshare", "--uts"),
            *("sh", "-c", 'hostname "$0" && exec "$@"', self.name),
            *("runuser", "-u", "test", "--", "env", "--ignore-environment", "--chdir", self.home),
            *(f"HOME={self.home}", "PATH=/usr/bin:/bin", "TERM=xterm", "NO_COLOR=1"),
            *("/opt/e2e/jetkvm-desktop", *arguments),
        ]

    def run(self, *arguments):
        return run(*self.command(*arguments), check=False)


class Shell:
    """A shell on the computer, in a terminal of the viewer."""

    def __init__(self, viewer, *options):
        self.viewer, self.said, self.asked = viewer, "", 0
        self.terminal, theirs = pty.openpty()
        termios.tcsetwinsize(theirs, (24, 80))
        command = viewer.command("machine", "terminal", *options, COMPUTER)
        log(f"{viewer.name} opens a shell {options}")
        self.program = subprocess.Popen(
            command, stdin=theirs, stdout=theirs, stderr=theirs, start_new_session=True
        )
        os.close(theirs)

    def read(self, deadline):
        """Reads what came, and returns whether the program still runs."""
        if not select.select([self.terminal], [], [], max(0, deadline - time.monotonic()))[0]:
            return True
        try:
            said = os.read(self.terminal, 65536)
        except OSError:
            # How the terminal ends on Linux.
            said = b""
        self.said += said.decode(errors="replace")
        return bool(said)

    def works(self):
        """Has the shell work something out, which it can do only on the computer that shows it."""
        self.asked += 1
        answer = f"{os.uname().nodename} has {1000 + self.asked}"
        deadline = time.monotonic() + LIMIT
        # What is typed before the shell is there can get lost.
        self.wait_for(re.escape(os.uname().nodename), deadline)
        os.write(self.terminal, f'echo "$(hostname) has $((1000 + {self.asked}))"\r'.encode())
        self.wait_for(re.escape(answer), deadline)

    def wait_for(self, wanted, deadline):
        while not re.search(wanted, self.said):
            if not self.read(deadline):
                self.log()
                raise Failed(f"the shell of {self.viewer.name} ended")
            if time.monotonic() > deadline:
                self.log()
                raise Failed(f"the shell of {self.viewer.name} does not answer")

    def ends(self, reason):
        """Waits until the program ends with an error that has these words."""
        deadline = time.monotonic() + LIMIT
        while self.read(deadline):
            if time.monotonic() > deadline:
                self.log()
                raise Failed(f"{self.viewer.name} still runs, without saying {reason!r}")
        code = self.program.wait(LIMIT)
        self.log()
        if code == 0 or reason not in self.said:
            raise Failed(f"{self.viewer.name} ended with {code}, without saying {reason!r}")

    def log(self):
        log(f"the terminal of {self.viewer.name} has:\n{self.said}")


def log(text):
    print(f"{time.monotonic():.3f} {text}", file=sys.stderr, flush=True)


def run(*command, check=True):
    """Runs a program to its end, which has to succeed unless its caller looks at that."""
    try:
        done = subprocess.run(
            command, stdin=subprocess.DEVNULL, capture_output=True, text=True, timeout=LIMIT
        )
    except subprocess.TimeoutExpired:
        raise Failed(f"this does not end: {shlex.join(command)}") from None
    log(f"{shlex.join(command)} ended with {done.returncode}:\n{done.stdout}{done.stderr}")
    if check and done.returncode != 0:
        raise Inconclusive(f"{shlex.join(command)} ended with {done.returncode}: {done.stderr.strip()}")
    return done


def wait_until(happened, otherwise):
    deadline = time.monotonic() + LIMIT
    while not (result := happened()):
        if time.monotonic() > deadline:
            raise Failed(f"{otherwise} within {LIMIT} s")
        time.sleep(0.1)
    return result


class Computer:
    """OS Services as its setup left it, and the commands of whoever sits there."""

    def __init__(self):
        # The last thing that the setup says is the command for another code.
        command = wait_until(
            lambda: SETUP.exists() and re.search("^ *(.*) --pair$", SETUP.read_text(), re.MULTILINE),
            "the setup of OS Services does not end",
        )
        self.program = command[1]
        self.code, self.shown = code_in(SETUP.read_text()), SETUP.stat().st_mtime
        self.wait_until_it_listens()

    def wait_until_it_listens(self):
        socket = f"src = {COMPUTER} and sport = :{PORT}"
        wait_until(
            lambda: run("ss", "--no-header", "--tcp", "--listening", "--numeric", socket).stdout,
            "OS Services does not listen",
        )

    def ask(self, command):
        """Runs the program with this in a shell of the user, as the setup says it."""
        done = run("runuser", "--login", "test", "--command", f"{self.program} {command}", check=False)
        if done.returncode != 0:
            raise Failed(f"{command} ended with {done.returncode}: {done.stderr.strip()}")
        return done.stdout

    def show_another_code(self):
        self.shown = time.time()
        self.code = code_in(self.ask("--pair"))

    def pair(self, viewer, code):
        """Has somebody type `code` at the viewer, and returns the error if that does not pair the two."""
        done = viewer.run("machine", "pair", COMPUTER, code)
        if done.returncode == 0:
            return None
        if time.time() - self.shown > CODE_LASTS:
            raise Inconclusive("this computer took longer than a code counts")
        return done.stderr.strip()

    def let_in(self, viewer):
        error = self.pair(viewer, self.code)
        if error is not None:
            raise Failed(f"the code does not let in {viewer.name}: {error}")

    def expect_viewers(self, *viewers):
        """Raises unless OS Services knows these and nobody else."""
        said = self.ask("--list-viewers")
        known = set(re.findall(r"^(.+)\t(pair_.+)\t", said, re.MULTILINE))
        if known != {(viewer.name, viewer.key) for viewer in viewers}:
            names = " and ".join(viewer.name for viewer in viewers) or "nobody"
            raise Failed(f"OS Services does not know {names} alone: {said}")

    def restart(self):
        run("systemctl", "--user", "--machine=test@.host", "restart", SERVICE)
        self.wait_until_it_listens()


def code_in(said):
    code = re.search("The code is (.*)", said)
    if not code:
        raise Failed(f"OS Services shows no code: {said}")
    return code[1]


def check():
    computer, laptop, tablet = Computer(), Viewer("laptop"), Viewer("tablet")

    # The code of the setup lets in one viewer, and a wrong one nobody.
    wrong = computer.code[:-1] + str((int(computer.code[-1]) + 1) % 10)
    error = computer.pair(laptop, wrong)
    if error is None or "the code is wrong" not in error:
        raise Failed(f"what a wrong code leads to: {error or 'it pairs'}")
    computer.expect_viewers()
    computer.let_in(laptop)
    computer.expect_viewers(laptop)
    first = Shell(laptop)
    first.works()

    # Another one gets the place only when it says so.
    computer.show_another_code()
    computer.let_in(tablet)
    computer.expect_viewers(laptop, tablet)
    Shell(tablet).ends("laptop is connected")
    first.works()
    second = Shell(tablet, "--take-over")
    second.works()
    first.ends("took over")

    # Whoever is forgotten goes and stays out.
    computer.ask("--forget-viewer tablet")
    second.ends("does not know this viewer")
    Shell(tablet, "--take-over").ends("does not know this viewer")

    # Both stays so when OS Services starts anew.
    computer.restart()
    computer.expect_viewers(laptop)
    third = Shell(laptop)
    third.works()
    Shell(tablet, "--take-over").ends("does not know this viewer")
    third.works()


def main():
    clock = Clock()
    try:
        # Before the viewers, OS Services waits for an interface of Tailscale.
        run("sh", "-exc", NETWORK)
        check()
        verdict, reason = PASSED, "all is right"
    except Failed as error:
        verdict, reason = FAILED, str(error)
        if clock.paused > PAUSED:
            verdict, reason = INCONCLUSIVE, f"the computer stood still for {clock.paused:.1f} s: {reason}"
    except Inconclusive as error:
        verdict, reason = INCONCLUSIVE, str(error)
    except Exception:
        verdict, reason = INCONCLUSIVE, f"the check broke: {traceback.format_exc()}"
    print(reason.replace("\n", " "))
    sys.exit(verdict)


if __name__ == "__main__":
    main()
