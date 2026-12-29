# 82. The bars travel with the picture

**Status:** proposed · **Date:** 2026-12-29

Supersedes how [ADR 81](0081-the-bars-beside-the-picture.md) draws the bars.

## Context

A job that records GPU commands still shares the viewer's queue when it writes buffers and textures.
The GPU also has to finish drawing the bars before it can draw the picture.
With FIFO presentation, a redraw between two pictures can cost the next one a refresh.
At 25 pictures a second the usual gap is 40 ms, longer than the 35 ms that a banner waits
([ADR 35](0035-the-blur-behind-a-banner.md)).

## Decision

One job paints the changed part of the bar on the CPU, using egui's glyphs and tiny-skia for the shapes.
Only a draw takes the latest finished image and puts it beside the video in the same pass.
A pass for input alone sees the bars as they were at the last draw.
The bars can ask for their own redraw after a full second without a picture, one measurement interval.

## Consequences

The viewer uploads a small image when it changes and reuses the texture while its size stays the same.
A stream can skip steps of a fade.
If pictures stop, a change can wait up to a second.
