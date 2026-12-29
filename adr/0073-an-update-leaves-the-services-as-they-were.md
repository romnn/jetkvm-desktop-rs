# 73. An update on Windows leaves the services as they were

**Status:** proposed · **Date:** 2026-12-29

## Context

On Windows a user can remove either the service for a JetKVM or the one for direct connections.
An update can run the previous uninstaller, which removes both.
The installer used to register the JetKVM service unconditionally, undoing the user's choice on every update
([os-services#155](https://github.com/romnn/os-services/issues/155)).

## Decision

- **Ask Task Scheduler which services the current user has before changing anything.**
  Keep the arguments of the direct service too.
  If Windows cannot answer, report the failure and stop the installation.
- **Only a first installation adds the JetKVM service by default.**
  The installer recognizes one by the absence of `uninstall.exe` in the installation folder.
- **Stop the services before replacing files, leaving their registrations in place.**
  Removing them at this step could make an interrupted update look like a request to remove both.
- **Register and start the services remembered at the start of the update.**
  Leave the box to open the app unchecked, since opening it registers the JetKVM service.

## Other ways

A separate file or registry entry for the user's choice could disagree with Task Scheduler.

## Consequences

A user who removed both services still has neither after an update.
Opening the app or running `ipkvm-os-services --install-service` brings the JetKVM service back.
