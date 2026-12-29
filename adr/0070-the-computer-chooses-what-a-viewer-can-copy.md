# 70. The computer chooses what a viewer can copy

**Status:** proposed · **Date:** 2026-12-29

## Context

A paired viewer can use the keyboard and see the screen.
An interface that reads a path would also work unseen, with the screen locked and the terminal off.

## Decision

In keeping with [ADR 56](0056-what-lets-somebody-in-is-off-at-first.md), OS Services offers files only when its owner sets `allow-file-copy = true`.
This lets a direct viewer request the current file selection on the computer's clipboard.
Only the desktop supplies the names, through its file list format.
Even a text that the viewer puts on the clipboard containing a file URL gives it no file.

OS Services opens the selected files before announcing them and keeps the handles.
A copied folder includes its children, so following a link could give away a file outside the selection.
The service refuses the entire selection if it encounters a link.

## Consequences

With this permission, any paired viewer can request files that were copied before it connected and are still on the clipboard.
The viewer asks only on a click and saves the selection together in a fresh folder.
One ordered channel carries the whole selection, with one credit window and a final confirmation from the sender.
Closing the channel cancels that paste. A new connection cannot resume it.
