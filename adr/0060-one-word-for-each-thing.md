# 60. One word for each thing, and names instead of addresses

**Status:** proposed · **Date:** 2026-12-29

## Context

Two computers, a small device and two programs are easy to mix up, above all for someone who sets this up for the
first time.
The app and its texts called the other computer a target, a machine, a computer or a device, another viewer a
client, and OS Services described itself with "this one", which can be either computer.

## Decision

**Everything that a user reads has one word for each thing:**

| Word | What it is | Not |
|---|---|---|
| **Computer** | the one that is shown and controlled | target, machine, device |
| **This computer**, or **This Mac** there | the one that the viewer runs on | client |
| **JetKVM** | only the JetKVM | device |
| **Viewer** | the program, also another one that takes over | client |

- **The computer goes by its name wherever it has one:** "Reset workbench?", and not the machine at some address.
  In the documentation, it is "the other computer", as nobody has a name there yet.
- **"This one" is left out** where it could mean either computer.
- **The menu that chooses a computer is _Computers_, and the one that switches it on and off is _Power_,** as is the
  tab.
- **The documentation names computers as people do,** `office`, or `office.example.ts.net` in full.
  Such a name stays when the address changes, and can be read and remembered.
  An IP address stands only where a program prints one or takes nothing else.
  Every name in it is invented.
- **A measurement has its plain technical name,** such as "End-to-end latency", and no phrase that has to be
  understood first.

**Commands and settings keep their names,** such as `jetkvm-desktop machine`, as scripts and files use them.
Code and these records may say target and client, where that is the exact word.

## What was left out

- **"Screen to screen"** for the latency.
  It sounds like an advertisement, and says less.

## Consequences

- Most of the app does not follow this yet: [#199](https://github.com/romnn/jetkvm-desktop-rs/issues/199) has the
  rest of the texts, and [#198](https://github.com/romnn/jetkvm-desktop-rs/issues/198) the menus.
