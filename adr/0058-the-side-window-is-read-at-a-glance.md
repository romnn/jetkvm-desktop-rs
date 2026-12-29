# 58. The side window is read at a glance, and red means trouble

**Status:** proposed · **Date:** 2026-12-29

Extends [ADR 21](0021-a-viewer-and-a-side-window.md), which says why there is a side window, with how it shows
things.

## Context

Whoever looks at the side window wants to know whether all is well, and if not, whose fault it is.
Its design was settled on a prototype, in many steps.
The code shows what came out, and not what was tried and taken back, so popups on hover came back once already.

## Decision

- **The latency comes first, with one word on whether all is well,** and then the parts that it is made of.
  Metrics is the first tab, before Power, which takes a JetKVM, and Settings.
  Tabs change in place, and nothing slides.
- **Each part of the latency has one color everywhere:** in the bar, in the graph, in its section, and on the
  device that does it in the drawing of the way ([ADR 59](0059-the-drawing-of-the-way.md)).
- **Red is trouble, and nothing else is red** but the microphone while it is on.
  The part that is in trouble turns red, in all of these places, and the others keep their colors.
  Any two of the four colors can be told apart in light and in dark, and with each kind of color blindness.
  A new color is checked for that.
- **A number belongs to whoever did the work.**
  The time to encode is the other computer's while OS Services encodes there, and never the JetKVM's.
  The JetKVM keeps its section, with its temperature and load, and is gray while it does not encode.
  Beside the pictures a second that are shown stand those that the other side has, as in `46 of 60 fps`, so one
  sees whether that side is the slow one.
- **Numbers stand still enough to be read.**
  Each is an average of four seconds, and changes sooner only by a lot.
  It passes every whole number on its way, and all digits are equally wide, so nothing beside it moves.
- **The bar has the averages of the time that the graph shows.**
  So it can add up to another number than the large one, and says `avg`.
  The graphs are not averaged, so that a short peak stays visible.
- **Nothing pops up on hover.**
  What is useful is always there, in a few quiet words, or fades in at one fixed place without moving anything.
  A menu that opens on a click is fine.
- **Nothing is said twice.**
  The lengths in the bar are the shares, so no percentages stand beside them.
- **The power button is green while the power LED is lit, and gray while it is not.**
  Words above it say the same, so nobody has to see the color for it.

## What was left out

- **Boxes with an explanation on hover.**
  They mostly repeated the name, the color and the message, and covered the graph that they explained.
- **Gray for everything but the part in trouble.**
  It clashed with the color of the trouble.
- **Icons in the title bar, a menu, and tabs at the bottom** in the place of the three tabs.
  A title bar belongs to the system, a menu hides what there is, and tabs at the bottom are those of a phone.

## Consequences

- A number is up to four seconds behind, and differs a little from the end of its graph.
- What a number means and when it turns red is in the documentation, as the window does not explain itself.
- From far away, a round trip over 10 ms is normal, and red all the same.

## References

- `crates/jetkvm-desktop/src/side/`: `theme.rs` for the colors, `counter.rs` for the numbers, `metrics.rs`
