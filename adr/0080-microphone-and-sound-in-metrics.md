# 80. Microphone and sound in Metrics

**Status:** proposed · **Date:** 2026-12-29

Supersedes the recording label and the restriction on where recording can start in [ADR 31](0031-the-microphone-is-on-for-one-session.md).

## Context

During a call, switching the microphone or sound takes a trip to Settings.
A click on a menu item can reach the viewer after the session has changed.

## Decision

Metrics shows a microphone and a speaker beside the latency.
A slash means off and a faint icon means unavailable.
The microphone stays red until the recording device closes, even if the session ends first.

On macOS, **View → Microphone** opens the side window if necessary before it starts recording.
Closing the window still stops recording.
Each menu item and button offers the same change as Settings, including the identity of the session's microphone.
A click that arrives after that change is withdrawn has no effect.
