# 78. Sound and microphone are offered independently

**Status:** proposed · **Date:** 2026-12-29

Supersedes the unconditional `sendrecv` offer in [ADR 31](0031-the-microphone-is-on-for-one-session.md).

## Context

Muting the viewer still receives sound for a TV and can silence the other computer's speakers.
A user may want to rule out either direction altogether, before any device opens.

## Decision

The viewer applies `allow-sound` and `allow-microphone` when setting up each session.
Both default to true, and `--no-audio` sets both to false for this run.
The one audio line is `sendrecv`, `recvonly` for sound alone, `sendonly` for the microphone alone, or absent.
Only a receive track feeds the player and TV, and only an offered and accepted send track can carry a recording.

OS Services reports its own permissions separately from device availability.
A denied switch stays visible and disabled, with the reason beside the controls.
Older versions that omit the permissions still use the negotiated tracks and device settings.
