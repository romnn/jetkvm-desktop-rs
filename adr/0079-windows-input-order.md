# 79. Windows delivers modifiers in order with clicks

**Status:** proposed · **Date:** 2026-12-29

Details Windows input delivery for [ADR 62](0062-in-full-screen-the-keyboard-belongs-to-the-other-computer.md).
Windows keeps the Windows key and its shortcuts, including Windows+L.

## Context

Windows delivers posted messages before queued keyboard and mouse input.
Posting Ctrl down and up can therefore turn Ctrl+click into a plain click.
Ignoring window keys while the hook thread runs also loses releases for keys held when capture starts.
Windows can remove the hook without ending the thread.

## Decision

Windows delivers modifiers, clicks and scrolling together.
The window accepts ordinary keys throughout capture.
The hook leaves existing presses to Windows and takes only new presses for the viewer.
It keeps each decision through repeats and release, even when the viewer leaves full screen.

The hook withholds the keys it takes from Windows and posts a wake to the viewer.
The viewer uses the Windows input timestamps to deliver these keys before the next later native event.
When a modifier or mouse button changes in the same millisecond, its state at the hook tells which came first.
For example, Escape pressed while the button is still down reaches the target before the drop.
Once native input has drained, the viewer delivers the remaining keys.
The hook leaves new presses to Windows if 256 events are waiting and still delivers every release it owes.

## Limits

A captured key and a pointer move or scroll can have the same timestamp.
Delivering the key first could put V ahead of Ctrl when the user moves the mouse just before pasting.
Only a modifier or button change can settle the order within that millisecond.
Without one, the key waits for a later timestamp or the end of native input.
The order between modifiers and mouse actions always comes from Windows.
