# 69. On Windows and macOS, the mouse of a JetKVM reaches the main display alone

**Status:** proposed · **Date:** 2026-12-29

## Context

Through a JetKVM, OS Services can show any display of the computer, and a click has to land where it is seen
([os-services#153](https://github.com/romnn/os-services/issues/153)).
The mouse is the JetKVM's own then: a USB mouse with absolute positions, which each system spreads over the desktop
as it likes.
So OS Services names the positions that reach the display it shows, in each picture.
It did that for Linux alone, and the issue took it that the other two spread the mouse over the whole desktop too.

They do not:

- **Windows** maps absolute positions to the primary monitor, unless the driver of the mouse asks for the whole
  desktop with `MOUSE_VIRTUAL_DESKTOP`
  ([`RAWMOUSE`](https://learn.microsoft.com/en-us/windows/win32/api/winuser/ns-winuser-rawmouse)).
  Its own driver for USB mice does not ask for that
  ([OSR](https://community.osr.com/t/absolute-mouse-data-on-multi-monitors/21698)).
- **macOS** does not document it.
  The makers of the JetKVM found the main display on both systems, when they measured with real computers
  (`tools/perf/README.md` and `tools/e2e/probe/probe.go` of OS Services).

## Decision

- **For the main display, all positions reach, and so do they for its mirrors.**
- **For any other display, none does, and OS Services says so:** the first position comes after the last one.
  Version 1.0.0 of the viewer takes that for all positions, so it works as before.
- **The viewer sends no mouse then, and says why in the side window,** with what helps: to make that display the main
  one, or to connect directly.
  Before, each click landed on the main display, which nobody saw.
- **OS Services never changes which display is the main one.**
  That is the desktop of whoever sits there.

## What is not known

- In 2021, users of other KVMs wrote that an update of Windows 10 (KB5003637) put the mouse back on the main display
  after it had covered all of them for some years.
  Where it covers all, the mouse is wrong on the main display too, as it was before.
- Nobody has tried this with a real JetKVM and two displays.
