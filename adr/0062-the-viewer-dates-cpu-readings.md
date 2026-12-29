# 62. The viewer dates CPU readings

**Status:** proposed · **Date:** 2026-12-29

Supersedes the subscription in [ADR 44](0044-numbers-of-the-computer-are-what-it-has.md).

## Context

The reliable channel can take seconds to deliver a CPU reading while video keeps coming.
Starting the three seconds at receipt can make an idle computer look overloaded.
The two computers' clocks need not agree.

## Decision

The viewer calls `guestNumbers` about once a second with at most one call outstanding.
The first call starts the sampler for this session.
OS Services answers with the next measurement, with `load` set to the share of all cores in use or
`null` if it could not measure them.

The viewer counts three seconds from when it made the call.
This bounds the age of the result even after retransmission.
A late answer leaves a gap and the viewer asks again.

## Consequences

On a slow connection the reading has less time left to show, and the graph can have gaps while the video plays.
OS Services 1.0.0 refuses the first call and the viewer stops asking.
