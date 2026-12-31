#!/usr/bin/env python3
"""The scene that a check watches: a full-screen window that paints a number and reports its input.

The number is a byte.
Its bits are eight cells side by side in the upper half of the screen, white for 1, and the lower half
has the opposite of each, so that nothing else on a screen passes for a number.

A check connects to port 8081, and each line is one message as JSON:

    {"window": {"monitor": "Virtual-1", "width": 1280, "height": 720, "input": true, "active": true}}
                                                 the window fills this monitor of so many pixels, the
                                                 desktop has a keyboard and a mouse, and the window has
                                                 their focus
    {"window": null}                             it fills no monitor
    {"show": 77}                                 a request to paint this number
    {"shown": {"number": 77, "paused": 0.1}}     the desktop took the picture with this number, and the
                                                 window stood still for so many seconds at most since
                                                 the last one
    {"key": {"name": "a", "pressed": true}}      a key went down or up
    {"button": {"pressed": true, "x": 9, "y": 9}}
                                                 the mouse button went down or up on this pixel
    {"copy": {"text": "a text", "html": "<b>a text</b>"}}
                                                 a request to put this on the clipboard
    {"copy": {"picture": 5}}                     the same with a picture that no other number has
    {"copied": {"text": "a text", "html": null, "own": false}}
                                                 somebody put this on the clipboard, or this window itself
    {"copied": {"picture": "6e0d…", "own": true}}
                                                 the same for a picture, by the checksum of its pixels
    {"pasted": {"text": "a text", "html": null, "own": false}}
                                                 Ctrl+V was pressed, and the clipboard had this
"""

import hashlib
import json
import random
import time

import gi

gi.require_version("Gdk", "4.0")
gi.require_version("Gtk", "4.0")
from gi.repository import Gdk, Gio, GLib, Gtk  # noqa: E402

PORT = 8081
# What it shows first, which the launcher looks for.
START = 0x1B
# The size of a picture that it copies.
WIDTH, HEIGHT = 640, 360


class Scene(Gtk.ApplicationWindow):
    def __init__(self, app):
        self.area = Gtk.DrawingArea()
        self.area.set_draw_func(self.paint)
        super().__init__(application=app, title="scene", child=self.area)
        keys = Gtk.EventControllerKey()
        keys.connect("key-pressed", self.on_key, True)
        keys.connect("key-released", self.on_key, False)
        self.add_controller(keys)
        click = Gtk.GestureClick()
        click.connect("pressed", self.on_button, True)
        click.connect("released", self.on_button, False)
        self.add_controller(click)
        self.get_clipboard().connect("changed", self.on_copy)
        self.check = self.number = None
        self.copies = 0
        self.reported = ""
        self.ticked, self.paused = time.monotonic(), 0
        self.show_number(START)
        # The focus is reported as it changes; the rest settles while the desktop starts.
        self.connect("notify::is-active", lambda *_: self.report_state())
        GLib.timeout_add(100, self.report_state)
        self.fullscreen()
        self.present()

    def paint(self, _area, cairo, width, height):
        for row, bits in enumerate((self.number, ~self.number)):
            for column in range(8):
                shade = bits >> (7 - column) & 1
                cairo.set_source_rgb(shade, shade, shade)
                cairo.rectangle(column * width / 8, row * height / 2, width / 8, height / 2)
                cairo.fill()
        self.painted = True

    def show_number(self, number):
        # What is there already is not painted again, which could repair a screen that is looked at.
        if number != self.number:
            self.number, self.painted = number, False
            self.area.queue_draw()
        self.area.add_tick_callback(self.on_frame)

    def on_frame(self, _area, _clock):
        # A frame starts only after the desktop took the one before, so what is painted by now is on
        # the screen.
        if not self.painted:
            return GLib.SOURCE_CONTINUE
        self.tick()
        self.tell({"shown": {"number": self.number, "paused": self.paused}})
        self.paused = 0
        return GLib.SOURCE_REMOVE

    def tick(self):
        now = time.monotonic()
        self.paused, self.ticked = max(self.paused, now - self.ticked), now

    def report_state(self):
        self.tick()
        display = self.get_display()
        # A keyboard that goes takes the focus along, and this shows both at once.
        display.sync()
        monitor = display.get_monitor_at_surface(self.get_surface())
        place = monitor and monitor.get_geometry()
        state = None
        if place and (self.get_width(), self.get_height()) == (place.width, place.height):
            seat, kinds = display.get_default_seat(), Gdk.SeatCapabilities
            state = {
                "monitor": monitor.get_connector(),
                "width": self.pixels(place.width),
                "height": self.pixels(place.height),
                "input": all(map(seat.get_devices, (kinds.KEYBOARD, kinds.POINTER))),
                "active": self.is_active(),
            }
        if state != self.reported:
            self.reported = state
            self.tell({"window": state})
        return GLib.SOURCE_CONTINUE

    def pixels(self, length):
        return int(length * self.get_surface().get_scale())

    def on_key(self, _keys, value, _code, state, pressed):
        self.tell({"key": {"name": Gdk.keyval_name(value), "pressed": pressed}})
        if pressed and value == Gdk.KEY_v and state & Gdk.ModifierType.CONTROL_MASK:
            self.read_clipboard(lambda content: self.tell({"pasted": content}))

    def on_button(self, _click, _presses, x, y, pressed):
        self.tell({"button": {"pressed": pressed, "x": self.pixels(x), "y": self.pixels(y)}})

    def on_copy(self, _clipboard):
        self.copies += 1
        copy = self.copies

        def report(content):
            # Otherwise its parts can be of two copies, and the later one is read by itself.
            if content and copy == self.copies:
                self.tell({"copied": content})

        self.read_clipboard(report)

    def read_clipboard(self, report):
        """Calls `report` with what the clipboard has now, or with `None` if that cannot be read."""
        clipboard = self.get_clipboard()
        own = clipboard.is_local()

        def add_owner(content):
            report(content and content | {"own": own})

        if clipboard.get_formats().contain_mime_type("image/png"):
            clipboard.read_texture_async(None, self.on_picture, add_owner)
        else:
            clipboard.read_text_async(None, self.on_text, add_owner)

    def on_picture(self, clipboard, result, report):
        try:
            picture = Gdk.TextureDownloader.new(clipboard.read_texture_finish(result))
        except GLib.Error as error:
            print(f"no picture on the clipboard: {error.message}", flush=True)
            report(None)
            return
        picture.set_format(Gdk.MemoryFormat.R8G8B8)
        pixels, _stride = picture.download_bytes()
        report({"picture": hashlib.sha256(pixels.get_data()).hexdigest()})

    def on_text(self, clipboard, result, report):
        try:
            text = clipboard.read_text_finish(result)
        except GLib.Error as error:
            print(f"no text on the clipboard: {error.message}", flush=True)
            report(None)
            return
        if clipboard.get_formats().contain_mime_type("text/html"):
            clipboard.read_async(["text/html"], GLib.PRIORITY_DEFAULT, None, self.on_html, report, text)
        else:
            report({"text": text, "html": None})

    def on_html(self, clipboard, result, report, text):
        try:
            stream, _type = clipboard.read_finish(result)
        except GLib.Error as error:
            print(f"no formatting on the clipboard: {error.message}", flush=True)
            report(None)
            return
        whole = Gio.MemoryOutputStream.new_resizable()
        flags = Gio.OutputStreamSpliceFlags.CLOSE_SOURCE | Gio.OutputStreamSpliceFlags.CLOSE_TARGET
        whole.splice_async(stream, flags, GLib.PRIORITY_DEFAULT, None, self.on_whole, report, text)

    def on_whole(self, whole, result, report, text):
        whole.splice_finish(result)
        html = whole.steal_as_bytes().get_data().decode()
        report({"text": text, "html": html})

    def copy(self, content):
        if not self.get_clipboard().set_content(content):
            print("the desktop takes no clipboard from the scene", flush=True)
            self.get_application().quit()

    def tell(self, message):
        line = json.dumps(message)
        print(line[:200], flush=True)
        try:
            if self.check:
                self.check.get_output_stream().write_all(line.encode() + b"\n")
        except GLib.Error:
            # It ended, and the next one connects anew.
            self.check = None

    def on_check(self, _server, check, _source):
        self.check = check
        self.reported = ""
        self.read(Gio.DataInputStream.new(check.get_input_stream()))

    def read(self, requests):
        requests.read_line_async(GLib.PRIORITY_DEFAULT, None, self.on_request)

    def on_request(self, requests, result):
        try:
            line, _length = requests.read_line_finish_utf8(result)
        except GLib.Error:
            line = None
        # Otherwise that check ended, and maybe the next one is there already.
        if line is not None:
            match json.loads(line):
                case {"show": number}:
                    self.show_number(number)
                case {"copy": {"text": text, "html": html}}:
                    offers = [
                        Gdk.ContentProvider.new_for_bytes(kind, GLib.Bytes.new(content.encode()))
                        for kind, content in [("text/html", html), ("text/plain;charset=utf-8", text)]
                        if content is not None
                    ]
                    self.copy(Gdk.ContentProvider.new_union(offers))
                case {"copy": {"picture": number}}:
                    pixels = GLib.Bytes.new(random.Random(number).randbytes(3 * WIDTH * HEIGHT))
                    layout = Gdk.MemoryFormat.R8G8B8
                    picture = Gdk.MemoryTexture.new(WIDTH, HEIGHT, layout, pixels, 3 * WIDTH)
                    self.copy(Gdk.ContentProvider.new_for_bytes("image/png", picture.save_to_png_bytes()))
            self.read(requests)


def start(app):
    scene = Scene(app)
    server = Gio.SocketService()
    server.add_inet_port(PORT)
    server.connect("incoming", scene.on_check)
    app.server = server


app = Gtk.Application(application_id="desktop.jetkvm.scene")
app.connect("activate", start)
app.run()
