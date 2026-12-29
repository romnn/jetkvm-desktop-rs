# 86. The full screen bars can go beside the camera

**Status:** proposed · **Date:** 2026-12-29

Extends [ADR 81](0081-the-bars-beside-the-picture.md) and [ADR 82](0082-the-bars-travel-with-the-picture.md).

## Context

A 16:10 picture can fill the viewer on a MacBook even when both sides of the camera housing are black.
AppKit keeps the native fullscreen viewer below that strip. [Apple's safe-area documentation](https://developer.apple.com/documentation/appkit/nsscreen/safeareainsets)

## Decision

Use the horizontal themes in the two areas that AppKit reports beside the camera when the fullscreen viewer spans the display below them and the theme fits both areas.
Keep the picture in AppKit's fullscreen window, and display the same CPU-painted bar images in two click-through child windows at the normal window level whose `constrainFrameRect:toScreen:` keeps them in the camera strip.
Full screen, its Space, and the window level and input of the menu bar stay under AppKit's control. [AppKit's fullscreen auxiliary windows](https://developer.apple.com/documentation/appkit/nswindow/collectionbehavior-swift.struct/fullscreenauxiliary)
On displays without these areas, or when the theme does not fit them, use the usual bars beside or below the picture.

## Consequences

The viewer submits its picture as before and gives AppKit the finished bar images after presenting it.
The images can be checked offscreen, while their placement in the native fullscreen Space needs a MacBook with a camera cutout.
