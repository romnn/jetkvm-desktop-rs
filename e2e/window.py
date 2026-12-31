#!/usr/bin/env python3
"""Uses the viewer as a person does, with its window, its keys and the clipboard beside it.

`run.py` starts it as root, as it does `pairing.py`, whose computer and network it uses.
The viewer is on a laptop: it has an address, a home folder and an X server without a screen of its own.
A scene as on the computer runs there too, as the program beside the viewer in which the user copies.

Its exit code and its output are those of `pairing.py`.
"""

import json
import os
import queue
import socket
import struct
import subprocess
import sys
import threading
import time
from pathlib import Path

import cairo

from pairing import COMPUTER, LIMIT, PAUSED, Computer, Failed, Inconclusive, Viewer
from pairing import log, main, run, wait_until

# Not the address that the viewer uses, whose way to the computer counts what the viewer sends.
LAPTOP = "192.168.50.100"
# Where the scenes listen.
SCENE = 8081
DISPLAY = ":9"
# As large as the monitor of the computer, so that a pixel here is one there.
WIDTH, HEIGHT = 1280, 720
PICTURE = "/opt/e2e/evidence/viewer.png"

# Of the computer, and of the viewer itself.
PASSWORD, OWN_PASSWORD = "open sesame", "correct horse"

# Whether the monitor of the computer sleeps, by the kernel.
POWER = next(Path("/sys/class/drm").glob("card*-Virtual-1/dpms"))

# With this way to the computer, a long text takes about a second, in which the user can copy another one.
DELAY = "100ms"
# So many bytes to the computer are more than all but a long text.
ON_ITS_WAY = 300_000


class Expired(Failed):
    """Something did not happen in time, which is the programs' fault only if the desktops worked."""


class Unsaid(Expired):
    """The viewer did not say something, for which the desktop of the computer does not matter."""


class Desktop:
    """The scene on one of the two desktops, and what the clipboard there has to hold."""

    def __init__(self, name, address):
        self.name, self.number, self.window = name, 0xAC, None
        # What was on the clipboard so far, and the keys that arrived.
        self.held, self.keys = [None], []
        missing = f"the scene of {name} does not start"
        self.scene = wait_until(lambda: connect(address), missing, Inconclusive)
        self.reports = queue.Queue()
        threading.Thread(target=self.read, daemon=True).start()

    def read(self):
        for line in self.scene.makefile():
            log(f"{self.name}: {line[:200].strip()}")
            self.reports.put(json.loads(line))
        self.reports.put({"ended": True})

    def ask(self, request):
        self.scene.sendall(json.dumps(request).encode() + b"\n")

    def wait_for(self, kind, *copies, limit=LIMIT):
        """Returns the next report of this kind.

        Until then the clipboard keeps what was copied here last, or gets `copies` from the other desktop.
        """
        deadline = time.monotonic() + limit
        while True:
            try:
                report = self.reports.get(timeout=max(0, deadline - time.monotonic()))
            except queue.Empty:
                raise Expired(f"the scene of {self.name} has nothing {kind}") from None
            match report:
                case {"ended": _}:
                    raise Inconclusive(f"the scene of {self.name} ended")
                case {"window": window}:
                    self.window = window
                case {"key": {"name": name}}:
                    self.keys.append(name)
                # Wayland shows a window the clipboard each time that it gets the focus.
                case {"copied": copy} if copy != self.held[-1]:
                    if not copy["own"] and copy not in copies:
                        raise Failed(f"{self.name} got {brief(copy)} after {brief(self.held[-1])}")
                    self.held.append(copy)
            if kind in report:
                return report[kind]

    def show(self, number, *copies):
        """Has the scene show this, and returns for how long it stood still at most since the last time."""
        self.number = number
        self.ask({"show": number})
        try:
            while (shown := self.wait_for("shown", *copies))["number"] != number:
                pass
        except Expired:
            raise Inconclusive(f"the scene of {self.name} does not answer") from None
        return shown["paused"]

    def copy(self, content):
        """Has somebody copy this here, and returns it as the other desktop has to get it."""
        copies = len(self.held)
        self.ask({"copy": content})
        while len(self.held) == copies:
            self.wait_for("copied")
        return self.held[-1] | {"own": False}

    def wait_for_input(self):
        """Waits until the scene has the focus of the keyboard and the mouse that OS Services brings."""
        while not (self.window and self.window["input"] and self.window["active"]):
            self.wait_for("window")

    def can_have_input(self):
        """Whether it is up to OS Services alone that keys arrive, without whose keyboard the focus can go."""
        return self.window and (self.window["active"] or not self.window["input"])

    def expect_copied(self, copy):
        while self.held[-1] != copy:
            self.wait_for("copied", copy)

    def expect_pasted(self, copy, *before):
        """Waits for a paste, which has to be of this copy, and before it the clipboard can get others."""
        pasted = self.wait_for("pasted", *before, copy)
        if pasted != copy:
            raise Failed(f"{self.name} pasted {brief(pasted)} instead of {brief(copy)}")
        # The scene can say only later that this was copied.
        if copy != self.held[-1]:
            self.held.append(copy)


class Laptop(Viewer):
    """The computer that the viewer is on, whose screen is only in memory."""

    def __init__(self):
        super().__init__("laptop")
        screen = f"{WIDTH}x{HEIGHT}x24"
        self.start("Xvfb", DISPLAY, "-ac", "-fbdir", self.home, "-screen", "0", screen)
        wait_until(Path(f"/tmp/.X11-unix/X{DISPLAY[1:]}").exists, "Xvfb does not start", Inconclusive)
        self.start("env", "GDK_BACKEND=x11", "GSK_RENDERER=cairo", "GTK_A11Y=none", "/opt/e2e/scene.py")
        self.scene = Desktop("the laptop", LAPTOP)
        self.beside = self.window("scene")

    def start(self, *command):
        command = self.command("env", f"DISPLAY={DISPLAY}", *command)
        return subprocess.Popen(command, stdin=subprocess.DEVNULL, stdout=sys.stderr, stderr=sys.stderr)

    def open_viewer(self):
        # Neither the side window nor a sound that nobody hears.
        self.write_settings("jetkvm-desktop", "side-window = false\n")
        # In the middle, the pointer would cover what the viewer says.
        self.xdotool("mousemove", "0", "0")
        log_level = "RUST_LOG=info,jetkvm_desktop=debug"
        self.program = self.start("env", log_level, "/opt/e2e/jetkvm-desktop", "--no-audio", COMPUTER)
        # The window that asks first is not the one with the picture.
        self.focus(self.window("JetKVM.*"))
        self.enter_password("Enter the viewer", "wrong")
        self.enter_password("did not open the key", OWN_PASSWORD)
        self.viewer = self.window(os.uname().nodename)
        fill = ("windowmove", self.viewer, "0", "0", "windowsize", "--sync", self.viewer)
        self.xdotool(*fill, str(WIDTH), str(HEIGHT))

    def xdotool(self, *arguments):
        return run("env", f"DISPLAY={DISPLAY}", "xdotool", *arguments).stdout

    def window(self, title):
        """Waits for the window with this title."""
        return self.xdotool("search", "--sync", "--onlyvisible", "--name", f"^{title}$").split()[0]

    def focus(self, window):
        self.xdotool("windowraise", window, "windowfocus", "--sync", window)

    def press(self, keys):
        self.xdotool("key", keys)

    def screen(self):
        """What is on the screen, from the file that Xvfb keeps it in, which has the format of xwd."""
        file = Path(self.home, "Xvfb_screen0").read_bytes()
        header = struct.unpack(">25I", file[:100])
        pixels = bytearray(file[header[0] + 12 * header[19] :])
        return cairo.ImageSurface.create_for_data(pixels, cairo.FORMAT_RGB24, WIDTH, HEIGHT, header[12])

    def shows(self, number):
        """Whether the viewer shows this as the scene paints it, judged in the middle of each cell."""
        screen = self.screen()
        pixels, stride = screen.get_data(), screen.get_stride()
        for y, bits in ((HEIGHT // 4, number), (HEIGHT * 3 // 4, ~number)):
            for column in range(8):
                x = (2 * column + 1) * WIDTH // 16
                shades = pixels[y * stride + 4 * x :][:3]
                white = bits >> (7 - column) & 1
                if not all(shade > 191 if white else shade < 64 for shade in shades):
                    return False
        return True

    def enter_password(self, question, password):
        wait_until_it_says(self, question)
        self.xdotool("type", password)
        self.press("Return")

    def says(self, text):
        """Whether this is to be read on the screen."""
        self.save_screen()
        return text in run("tesseract", PICTURE, "-").stdout

    def save_screen(self):
        self.screen().write_to_png(PICTURE)

    def sent(self):
        """How many bytes went to the computer."""
        return int(run(*self.command("cat", "/sys/class/net/tailscale0/statistics/tx_bytes")).stdout)


def brief(copy):
    if copy is None:
        return "nothing"
    content = copy.get("text") or copy.get("picture")
    return f"{content[:40]!r} {'of its own' if copy['own'] else 'from the other desktop'}"


def connect(address):
    try:
        return socket.create_connection((address, SCENE))
    except OSError:
        return None


def check():
    run("tc", "qdisc", "add", "dev", "tailscale0", "root", "netem", "delay", DELAY, "limit", "10000")
    laptop, computer = Laptop(), Computer()
    computer.let_in(laptop)
    computer.set_password(PASSWORD)
    laptop.set_own_password(OWN_PASSWORD)
    sleeps = "SLEEPS" in os.environ
    if sleeps:
        run("runuser", "--login", "test", "--command", ". /opt/e2e/desktop.sh && fall_asleep")
        wait_until(lambda: POWER.read_text() == "Off\n", "the monitor does not sleep", Inconclusive)
    computer = Desktop("the computer", "127.0.0.1")
    try:
        laptop.open_viewer()
        laptop.focus(laptop.viewer)
        laptop.enter_password("Enter the password of", "wrong")
        laptop.enter_password("Wrong password", PASSWORD)
        begin(laptop, computer, sleeps)
        copy_and_paste(laptop, computer)
        switch_user(laptop, computer)
    except Expired as error:
        if (code := laptop.program.poll()) is not None:
            raise Failed(f"the viewer ended with {code}") from None
        desktops = [laptop.scene]
        if not isinstance(error, Unsaid):
            if not computer.can_have_input():
                raise Inconclusive(f"the scene of the computer is without the focus: {error}") from None
            # It draws nothing while its monitor sleeps.
            if POWER.read_text() == "On\n":
                desktops.append(computer)
        for desktop in desktops:
            paused = desktop.show(desktop.number)
            if paused > PAUSED:
                raise Inconclusive(f"{desktop.name} stood still for {paused:.1f} s: {error}") from None
        raise
    finally:
        laptop.save_screen()


def begin(laptop, computer, sleeps):
    """Waits for the keys, of which the first wakes a monitor that sleeps, the picture and the mouse."""
    laptop.focus(laptop.viewer)
    if sleeps:
        wait_until_it_says(laptop, "The screen is off")
    computer.wait_for_input()
    wait_until(lambda: a_key_arrives(laptop, computer), "no key arrives at the computer", Expired)
    if sleeps:
        # The key was there, so this is up to the desktop.
        wait_until(lambda: POWER.read_text() == "On\n", "the monitor stays off", Inconclusive)
        run("pkill", "swayidle")
    go_to_viewer(laptop, computer)
    x, y = WIDTH // 8, HEIGHT // 8
    laptop.xdotool("mousemove", str(x), str(y), "click", "1")
    for pressed in (True, False):
        button = computer.wait_for("button")
        if button != {"pressed": pressed, "x": x, "y": y}:
            raise Failed(f"a click at {x}, {y} arrives as {button}")


def copy_and_paste(laptop, computer):
    beside = laptop.scene
    # What was copied beside the viewer is there once the viewer has the focus.
    laptop.focus(laptop.beside)
    text = beside.copy(plain("copied beside the viewer"))
    go_to_viewer(laptop, computer, text)
    computer.expect_copied(text)
    laptop.press("ctrl+v")
    computer.expect_pasted(text)
    # A program that types what somebody says copies a text and presses Ctrl+V at once.
    text = beside.copy(plain("dictated into the viewer"))
    laptop.press("ctrl+v")
    computer.expect_pasted(text)

    # A clipboard manager gives the focus back and pastes in the same moment.
    laptop.focus(laptop.beside)
    text = beside.copy(plain("pasted by a clipboard manager"))
    laptop.xdotool("windowraise", laptop.viewer, "windowfocus", laptop.viewer, "key", "ctrl+v")
    computer.expect_pasted(text)

    # A second copy wins while a long one is on its way.
    sent = laptop.sent()
    long = beside.copy(plain("a long text\n" * 300_000))
    wait_until(lambda: laptop.sent() > sent + ON_ITS_WAY, "the long text does not set out", Expired)
    text = beside.copy(plain("copied after the long text"))
    laptop.press("ctrl+v")
    computer.expect_pasted(text, long)
    if long in computer.held:
        raise Inconclusive("the long text was there before the second one was copied")

    # What was copied on the computer comes here once the viewer loses the focus, and does not go back.
    for content in (plain("copied on the computer"), {"picture": 1}):
        copy = computer.copy(content)
        laptop.focus(laptop.beside)
        beside.expect_copied(copy)
        go_to_viewer(laptop, computer)
        laptop.press("ctrl+v")
        computer.expect_pasted(copy | {"own": True})
    # Nor has the laptop got anything else by now.
    beside.show(beside.number)


def switch_user(laptop, computer):
    """Has another user take the screen for a while, in which no key of the viewer arrives anywhere."""
    run("useradd", "other")
    session = ("User=other", "PAMName=login", "TTYPath=/dev/tty2", "StandardInput=tty")
    options = [f"--property={option}" for option in session]
    # The program there gets each key at once.
    run("systemd-run", *options, "sh", "-c", "stty -icanon && touch /tmp/reads && exec cat > /tmp/typed")
    wait_until(Path("/tmp/reads").exists, "the program of the other user does not start", Inconclusive)
    run("chvt", "2")
    wait_until_it_says(laptop, "Another user has the screen")
    laptop.press("b")
    run("chvt", "1")
    go_to_viewer(laptop, computer)
    wait_until(lambda: a_key_arrives(laptop, computer), "no key arrives at the computer", Expired)
    if "b" in computer.keys:
        raise Failed("the desktop got a key while another user had the screen")
    if typed := Path("/tmp/typed").read_text():
        raise Failed(f"the other user got {typed!r} from the viewer")


def wait_until_it_says(laptop, text):
    wait_until(lambda: laptop.says(text), f"the viewer does not say: {text}", Unsaid)


def a_key_arrives(laptop, computer):
    """Presses a key as somebody does who tries whether the viewer is ready, which nothing shows."""
    before = computer.keys.count("a")
    laptop.press("a")
    try:
        while computer.keys.count("a") == before:
            computer.wait_for("key", limit=1)
    except Expired:
        return False
    return True


def go_to_viewer(laptop, computer, *copies):
    """Gives the viewer the focus, and waits until it shows what the computer shows since then."""
    laptop.focus(laptop.viewer)
    # Every cell changes.
    number = 0xFF ^ computer.number
    computer.show(number, *copies)
    otherwise = f"Virtual-1: the window of the viewer does not show {number}"
    wait_until(lambda: laptop.shows(number), otherwise, Expired)


def plain(text):
    return {"text": text, "html": None}


if __name__ == "__main__":
    main(check)
