#!/usr/bin/env python3
"""The scene that a check watches: a full-screen window that paints a number and reports its keys.

The number is a byte.
Its bits are eight cells side by side in the upper half of the screen, white for 1, and the lower half
has the opposite of each, so that nothing else on a screen passes for a number.

A check connects to port 8081, and each line is one message as JSON:

    {"ready": {"width": 1280, "height": 720}}    the window has the focus and fills a monitor of this
                                                 many pixels
    "unready"                                    it has not, or not any more
    {"show": 77}                                 the one request there is: paint this number
    {"shown": {"number": 77, "paused": 0.1}}     the desktop took the picture with this number, and the
                                                 window stood still for so many seconds at most since
                                                 the last one
    {"key": {"name": "a", "pressed": true}}      a key went down or up
"""

import json
import time

import gi

gi.require_version("Gdk", "4.0")
gi.require_version("Gtk", "4.0")
from gi.repository import Gdk, Gio, GLib, Gtk  # noqa: E402

PORT = 8081
# What it shows first, which the launcher looks for.
START = 0x1B


class Scene(Gtk.ApplicationWindow):
    def __init__(self, app):
        self.area = Gtk.DrawingArea()
        self.area.set_draw_func(self.paint)
        super().__init__(application=app, child=self.area)
        keys = Gtk.EventControllerKey()
        keys.connect("key-pressed", self.on_key, True)
        keys.connect("key-released", self.on_key, False)
        self.add_controller(keys)
        self.check = self.reported = self.number = None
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
        monitor = self.get_display().get_monitor_at_surface(self.get_surface())
        state = "unready"
        if monitor and self.is_active():
            place, scale = monitor.get_geometry(), monitor.get_scale()
            if (self.get_width(), self.get_height()) == (place.width, place.height):
                size = {"width": round(place.width * scale), "height": round(place.height * scale)}
                state = {"ready": size}
        if state != self.reported:
            self.reported = state
            self.tell(state)
        return GLib.SOURCE_CONTINUE

    def on_key(self, _keys, value, _code, _state, pressed):
        self.tell({"key": {"name": Gdk.keyval_name(value), "pressed": pressed}})

    def tell(self, message):
        line = json.dumps(message)
        print(line, flush=True)
        if self.check:
            self.check.get_output_stream().write_all(line.encode() + b"\n")

    def on_check(self, _server, check, _source):
        self.check = check
        self.reported = None
        self.read(Gio.DataInputStream.new(check.get_input_stream()))

    def read(self, requests):
        requests.read_line_async(GLib.PRIORITY_DEFAULT, None, self.on_request)

    def on_request(self, requests, result):
        line, _length = requests.read_line_finish_utf8(result)
        if line is None:
            self.check = None
            return
        self.show_number(json.loads(line)["show"])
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
