# 46. A shortcut starts something on one computer

**Status:** superseded by [ADR 62](0062-the-desktop-keeps-control-of-locking.md) · **Date:** 2026-12-29

## Context

The desktop takes Alt+Tab and other shortcuts before the viewer can send them to the other computer
([#207](https://github.com/romnn/jetkvm-desktop-rs/issues/207)).
A program that listens to the keyboard on both computers can instead start twice from a single press.

## Decision

The viewer asks for desktop shortcuts in full screen or with **Send all keys** on.
The window keeps shortcuts listed in `keep-shortcuts` out of the input it sends.

[ADR 62](0062-the-desktop-keeps-control-of-locking.md) describes which shortcuts each system
gives the viewer, how a key keeps its owner and when the desktop can lock.
[ADR 79](0079-windows-input-order.md) covers the order of keys and clicks on Windows.

## Alternatives

Freezing the X11 keyboard to decide whether to return each key to the desktop would also stop it
whenever the viewer stalls.
A separate connection forwarding keys could reorder them with clicks.
An event tap on macOS would require permission to control the computer.

## References

- `crates/jetkvm-desktop/src/input.rs`, `shortcut.rs` and `guard/`
