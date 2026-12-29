# 84. The way in use claims the sound

**Status:** proposed · **Date:** 2026-12-29

Supersedes the playback report as the way to silence speakers in [ADR 50](0050-the-sound-plays-only-at-the-viewer.md).

## Context

A direct connection can stand by while the viewer uses a JetKVM.
Taking the computer's audio devices as the direct connection opens moves the sound somewhere nobody hears it.
Waiting for the viewer to play a sound can let the first sound out of the computer's speakers.

## Decision

A viewer that understands audio claims says so in the direct SDP offer and claims both audio directions when it puts that connection in use.
It renews the claim every two seconds, even while muted.
The computer gives its devices back when the viewer releases the claim or the connection ends, or after four seconds without renewal.

Every session starts with the microphone off.
If a claim expires while the direct connection is still in use, the viewer renews the user's microphone request only after the new claim succeeds and only while its switch is on.
The side window reports when the computer's speakers can still play.

A computer that does not know the claim call still gets playback reports as in ADR 50.
