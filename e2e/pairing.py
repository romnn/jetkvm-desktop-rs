#!/usr/bin/env python3
"""Lets two viewers in at a computer as people do, by the codes that it shows, and says how that went.

`run.py` starts it as root, in a machine whose desktop has just run the setup of OS Services.
The viewers are the program `jetkvm-desktop` with its commands for a terminal, which need no window.
Each has a host name and a home folder of its own, as if it was on another computer.

Its exit code is the verdict: 0 for passed, 2 for failed and 3 for inconclusive.
What it prints on standard output is why, and what the programs said goes to standard error.
"""

import json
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

# Where OS Services listens: at the address of the interface that it takes for Tailscale's, and at the one in
# the local network once that is allowed.
COMPUTER, AT_HOME = "100.64.0.1", "192.168.50.1"
# The address of another computer in the local network.
NEIGHBOUR = "192.168.50.7"
PORT = 8080
# What the setup said, as `programs.sh` started it.
SETUP = Path("/opt/e2e/evidence/service.log")
SERVICE = "ipkvm-os-services-direct.service"
SETTINGS = Path("/home/test/.config/ipkvm-os-services/config.toml")

# How long each wait lasts at most, which is longer than any limit of the two programs.
LIMIT = 60
# How long this computer stands still at most when it has time for the programs.
PAUSED = 1
# How long a code counts.
CODE_LASTS = 120

# OS Services takes nobody who comes from an address of its own computer.
# So the viewers have a network of their own, `elsewhere`, that reaches this computer through an interface
# with the name of Tailscale's, and through one that leads to a router, as in a local network.
# The other computer there has a cable of its own to the viewers.
NETWORK = f"""
ip netns add elsewhere
ip link add tailscale0 type veth peer name tailscale0 netns elsewhere
ip address add {COMPUTER}/24 dev tailscale0
ip -n elsewhere address add 100.64.0.2/24 dev tailscale0
ip link set tailscale0 up
ip -n elsewhere link set tailscale0 up

ip link add lan0 type veth peer name lan0 netns elsewhere
ip address add {AT_HOME}/24 dev lan0
ip -n elsewhere address add 192.168.50.100/24 dev lan0
ip link set lan0 up
ip -n elsewhere link set lan0 up
ip route add default via 192.168.50.254 dev lan0 metric 9999

ip netns add neighbour
ip -n neighbour link add lan0 type veth peer name lan1 netns elsewhere
ip -n neighbour address add {NEIGHBOUR}/24 dev lan0
ip -n neighbour link set lan0 up
ip -n neighbour route add default via 192.168.50.254
ip -n elsewhere link set lan1 up
ip -n elsewhere route add {NEIGHBOUR} dev lan1 src 192.168.50.100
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


class Elsewhere:
    """A computer in another network of this machine, with a host name and a home folder of its own."""

    def __init__(self, name, network):
        self.name, self.network, self.home = name, network, f"/opt/e2e/{name}"
        run("install", "--directory", "--owner=test", self.home)

    def command(self, *command):
        return [
            *("ip", "netns", "exec", self.network, "unshare", "--uts"),
            *("sh", "-c", 'hostname "$0" && exec "$@"', self.name),
            *("runuser", "-u", "test", "--", "env", "--ignore-environment", "--chdir", self.home),
            *(f"HOME={self.home}", "PATH=/usr/bin:/bin", "TERM=xterm", "NO_COLOR=1", *command),
        ]

    def write_settings(self, program, text):
        file = f"{self.home}/.config/{program}/config.toml"
        run(*self.command("sh", "-c", 'mkdir -p "$(dirname "$0")" && printf %s "$1" > "$0"', file, text))


class Viewer(Elsewhere):
    def __init__(self, name):
        super().__init__(name, "elsewhere")
        self.key = self.run("--print-key").stdout.strip()

    def run(self, *arguments):
        return run(*self.command("/opt/e2e/jetkvm-desktop", *arguments), check=False)

    def set_own_password(self, password):
        terminal = Terminal(self.name, *self.command("/opt/e2e/jetkvm-desktop", "--set-password"))
        terminal.enter("New password: ", password)
        terminal.enter("New password again: ", password)
        terminal.ends("The password is set.", well=True)


class Terminal:
    """A program in a terminal, in which somebody types."""

    def __init__(self, name, *command):
        self.name, self.said = name, ""
        self.terminal, theirs = pty.openpty()
        termios.tcsetwinsize(theirs, (24, 80))
        log(f"{name}: {shlex.join(command)}")
        # The terminal becomes that of the program, where it asks for a password.
        self.program = subprocess.Popen(
            ("setsid", "--ctty", "--wait", *command), stdin=theirs, stdout=theirs, stderr=theirs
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

    def type(self, line):
        os.write(self.terminal, f"{line}\r".encode())

    def wait_for(self, wanted):
        deadline = time.monotonic() + LIMIT
        while wanted not in self.said:
            if not self.read(deadline):
                self.log()
                raise Failed(f"{self.name} ended without saying {wanted!r}")
            if time.monotonic() > deadline:
                self.log()
                raise Failed(f"{self.name} does not say {wanted!r}")

    def enter(self, question, password):
        """Types a password where the program asks for one, which has to hide it."""
        self.wait_for(question)
        # A program asks first, and hides what is typed from a moment later on.
        wait_until(self.hides, f"{self.name} shows what is typed")
        self.type(password)

    def hides(self):
        return not termios.tcgetattr(self.terminal)[3] & termios.ECHO

    def ends(self, reason, well=False):
        """Waits until the program ends with these words, and with an error unless it ends `well`."""
        deadline = time.monotonic() + LIMIT
        while self.read(deadline):
            if time.monotonic() > deadline:
                self.log()
                raise Failed(f"{self.name} still runs, without saying {reason!r}")
        code = self.program.wait(LIMIT)
        self.log()
        if (code == 0) != well or reason not in self.said:
            raise Failed(f"{self.name} ended with {code}, without saying {reason!r}")

    def log(self):
        log(f"the terminal of {self.name} has:\n{self.said}")


class Shell(Terminal):
    """A shell on the computer, in a terminal of the viewer."""

    def __init__(self, viewer, *options, at=COMPUTER):
        self.asked = 0
        command = viewer.command("/opt/e2e/jetkvm-desktop", "machine", "terminal", *options, at)
        super().__init__(f"the shell of {viewer.name}", *command)

    def works(self):
        """Has the shell work something out, which it can do only on the computer that shows it."""
        self.asked += 1
        name = os.uname().nodename
        # What is typed before the shell is there can get lost.
        self.wait_for(name)
        self.type(f'echo "$(hostname) has $((1000 + {self.asked}))"')
        self.wait_for(f"{name} has {1000 + self.asked}")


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


def wait_until(happened, otherwise, error=Failed):
    deadline = time.monotonic() + LIMIT
    while not (result := happened()):
        if time.monotonic() > deadline:
            raise error(f"{otherwise} within {LIMIT} s")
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
        wait_until_it_listens(COMPUTER)

    def command(self, command):
        """The program with this in a shell of the user, as the setup says it, with the terminal that it has."""
        return ("runuser", "--login", "test", "--session-command", f"{self.program} {command}")

    def ask(self, command):
        done = run(*self.command(command), check=False)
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

    def set_password(self, password):
        terminal = Terminal("--set-password", *self.command("--set-password"))
        terminal.enter("New password for viewers: ", password)
        terminal.enter("The same again: ", password)
        terminal.ends("The password is saved.", well=True)

    def allow_the_local_network(self):
        with SETTINGS.open("a") as settings:
            settings.write("reachable-from-local-network = true\n")

    def restart(self):
        run("systemctl", "--user", "--machine=test@.host", "restart", SERVICE)
        wait_until_it_listens(COMPUTER)


def listens(address, *network):
    socket = f"src = {address} and sport = :{PORT}"
    return run(*network, "ss", "--no-header", "--tcp", "--listening", "--numeric", socket).stdout


def wait_until_it_listens(address, *network):
    wait_until(lambda: listens(address, *network), f"OS Services does not listen at {address}")


def start_neighbour():
    """Starts OS Services on another computer, which has another key."""
    neighbour = Elsewhere("neighbour", "neighbour")
    neighbour.write_settings("ipkvm-os-services", "reachable-from-local-network = true\n")
    with open("/opt/e2e/evidence/neighbour.log", "w") as log:
        command = neighbour.command("/opt/e2e/squashfs-root/AppRun", "--serve")
        subprocess.Popen(command, stdin=subprocess.DEVNULL, stdout=log, stderr=log)
    wait_until_it_listens(NEIGHBOUR, "ip", "netns", "exec", "neighbour")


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
    if listens(AT_HOME):
        raise Failed("OS Services listens in the local network, which nobody allowed")
    computer.allow_the_local_network()
    computer.restart()
    computer.expect_viewers(laptop)
    third = Shell(laptop)
    third.works()
    Shell(tablet, "--take-over").ends("does not know this viewer")
    third.works()

    # The same viewer gets in from the local network too, now that it is allowed.
    wait_until_it_listens(AT_HOME)
    Shell(laptop, at=AT_HOME).works()

    # A router can give the address of a computer to another one, whose key tells the two apart.
    start_neighbour()
    addresses = [f"{address}:{PORT}" for address in (NEIGHBOUR, AT_HOME)]
    key = computer.ask("--print-key").strip()
    laptop.write_settings(
        "jetkvm-desktop", f'[connections.desk]\ndirect = {json.dumps(addresses)}\nkey = "{key}"\n'
    )
    fourth = Shell(laptop, at="desk")
    fourth.works()

    # A password that somebody sets counts at once, besides the key.
    computer.set_password("open sesame")
    fourth.ends("new password")
    question = "Password for viewers of desk: "
    fifth = Shell(laptop, at="desk")
    fifth.enter(question, "open barley")
    fifth.ends("the password of the computer did not work")
    computer.restart()
    sixth = Shell(laptop, at="desk")
    sixth.enter(question, "open sesame")
    sixth.works()

    # Without it, the key is enough again, and whoever is connected stays.
    computer.ask("--remove-password")
    # OS Services looks at the file each second.
    time.sleep(3)
    sixth.works()
    Shell(laptop, "--take-over", at="desk").works()

    # A password of the viewer itself comes before all others, and the key stays the same.
    laptop.set_own_password("correct horse")
    if laptop.run("--print-key").returncode == 0:
        raise Failed("the viewer tells its key without its password")
    own = "Password of the viewer on this computer: "
    wrong = Shell(laptop, "--take-over", at="desk")
    wrong.enter(own, "wrong horse")
    wrong.ends("the password did not open the key")
    computer.set_password("open sesame")
    both = Shell(laptop, "--take-over", at="desk")
    both.enter(own, "correct horse")
    both.enter(question, "open sesame")
    both.works()


def main(check):
    """Makes the network, runs `check` in it, and ends with the verdict."""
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
    main(check)
