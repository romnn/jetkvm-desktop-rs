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
- **The whole latency decides when to warn.**
  The large number and its verdict use the same three readings, or as many as are known so far.
  The viewer measures once a second and waits for three consecutive readings over a limit.
  The warning clears when the average of the last three falls at least 15 % below that limit.
  This keeps a single spike from raising a warning and the warning from flickering near a limit.

  | What the window shows | Each of three readings | Clears at an average of |
  |---|---|---|
  | The slow part, such as **Slow network** | over 50 ms | 42.5 ms or less |
  | The same words and part in red | over 100 ms | 85 ms or less |

  With a known latency and no warning the line says **Normal**.
  Without a latency it stays blank unless the JetKVM is too hot.

  In [a study by MacKenzie and Ware](https://www.yorku.ca/mack/CHI93b.html), people hit a target with the mouse
  3 % slower at a lag of 25 ms, 16 % slower at 75 ms and 64 % slower at 225 ms, with three times the errors there.
  The number here is the way of the picture alone, and the way of the mouse and the display add to it.
- **Name the part whose average exceeds its usual time by the most milliseconds.**
  On a local network we allow 14 ms to encode, 4 ms for the network and 10 ms to decode.
  These times only decide which part to name.
  Keep the previous name while its excess is within 15 % of the largest.
  If any of the three measurements lacks an encode time, omit encoding from all three totals and from the comparison.
  Otherwise a slow encoder could make a healthy network turn red.
- **What makes the picture stutter or stop is red at any latency:** lost packets, uneven arrival and dropped
  pictures, and a computer or a JetKVM that is overloaded or too hot.
  Each of these has a limit of its own.
  When the computer or JetKVM reports a missing picture, the headline turns red.
  Connecting and waiting keep their usual color.
- **One place in the code gives the verdict,** and whatever shows the latency takes it from there.
- **A number belongs to whoever did the work.**
  The time to encode is the other computer's while OS Services encodes there, and never the JetKVM's.
  The JetKVM keeps its section, with its temperature and load, and is gray while it does not encode.
  Beside the pictures a second that are shown stand those that the other side has, as in `46 of 60 fps`, so one
  sees whether that side is the slow one.
- **Numbers stand still enough to be read.**
  The latency and its parts follow each new average so they keep up with the verdict.
  Other live numbers average four seconds and change sooner only by a lot.
  Each passes every whole number on its way, and all digits are equally wide, so nothing beside it moves.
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

- **A limit for each part and for the round trip.**
  From far away, both were always over it, although all was well.
- **A color for the middle,** such as yellow.
  That is the encoder's.
- **A margin of 8 ms** in the place of 15 %.
  A long latency varies more than a short one, so one near 100 ms still came and went.
- **Boxes with an explanation on hover.**
  They mostly repeated the name, the color and the message, and covered the graph that they explained.
- **Gray for everything but the part in trouble.**
  It clashed with the color of the trouble.
- **Icons in the title bar, a menu, and tabs at the bottom** in the place of the three tabs.
  A title bar belongs to the system, a menu hides what there is, and tabs at the bottom are those of a phone.

## Consequences

- A number is up to four seconds behind, and differs a little from the end of its graph.
- What a number means and when it turns red is in the documentation, as the window does not explain itself.
- Without the time to encode, the latency is the sum of the other two parts, and feels worse than it says.
- While the screen stands still, the viewer reuses the last frame timings with each new round trip.
  A single late picture can then count repeatedly, and the latency and verdict can change without another picture.

## References

- `crates/jetkvm-desktop/src/side/`: `theme.rs` for the colors, `counter.rs` for the numbers, `metrics.rs`
