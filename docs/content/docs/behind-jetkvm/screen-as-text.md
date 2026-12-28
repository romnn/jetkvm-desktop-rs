---
title: The screen as text
description: "A program that uses the computer through the JetKVM, such as an AI agent, can read the windows and controls on the screen. What each system needs for that."
weight: 5
---

# The screen as text

With OS Services, the JetKVM can read the windows on the display and the controls of the focused window as text.
A program that uses the computer through the JetKVM, such as an AI agent, uses this text together with a screenshot.

The JetKVM has a setting that turns this on.
The service only reads: the clicks and the keys come from the mouse and the keyboard of the JetKVM.

## On Windows

It needs nothing more.

## On a Mac

It needs the Accessibility permission.
macOS asks for it when the JetKVM turns the function on.

If you do not see the request, open **System Settings → Privacy & Security → Accessibility** and turn on **IP-KVM OS Services**.

## On Linux

It needs both of these:

- **An X11 session.**
  On a Wayland session, the service does not offer the function, because AT-SPI gives no positions on the screen there.
- **Applications that have AT-SPI,** the accessibility interface of the Linux desktop.
  GTK, Qt and Chromium applications have it.

The service turns on the accessibility support of the desktop session when the JetKVM turns the function on, as a screen reader does.
Some applications make their controls available only then.

If windows or controls are missing, see [what to do about it]({{< ref "/docs/help/jetkvm-messages.md#the-screen-as-text" >}}).
