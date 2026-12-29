# 71. Wake belongs to the selected computer after its connection ends

**Status:** proposed · **Date:** 2026-12-29

Extends [ADR 26](0026-one-way-to-the-target-is-in-use.md) and [ADR 48](0048-one-computer-has-the-input-at-a-time.md).

The Power tab also appears for a direct offer, which supersedes the requirement for a JetKVM in [ADR 58](0058-the-side-window-is-read-at-a-glance.md).

## Context

A computer that sleeps cannot answer a call.
Forgetting every control when a connection ends loses Wake at the moment it becomes useful.
Keeping them all could send an earlier confirmation to a new session.

## Decision

Only the local address for Wake survives the direct session, while the same computer stays selected.
The viewer learns the network adapter's address from OS Services and chooses the broadcast network itself.
A new direct session replaces the offer, including when it offers nothing.
Leaving the computer forgets it.

Each confirmation ends with its own offer.
Losing the JetKVM leaves a question for the computer alone, and losing the direct connection leaves a question for the JetKVM alone.
Reconnecting repeats no action, even when the answer was lost.
