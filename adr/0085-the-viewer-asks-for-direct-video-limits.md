# 85. The viewer asks for video settings on each way

**Status:** accepted · **Date:** 2026-12-30

## Context

On a direct connection, a viewer may want a smaller picture, a higher or lower frame rate, or a different bitrate ceiling than the defaults, while OS Services may want limits of its own.
A single wish from the viewer avoids feedback loops and lets the sender do the best its screen, encoder and network allow.
A JetKVM has its own persistent rates for video from OS Services, which the viewer can set independently of the direct connection.

## Decision

- **Both settings files share `[video.direct]`.**
  Its optional keys are `resolution` (`"WIDTHxHEIGHT"`), `frame-rate` (pictures a second) and `bitrate` (Mbit/s).
  The viewer applies them globally or per connection, value by value, and edits them under **Settings → Direct connection**; OS Services caps what it sends to them.
- **Unset values keep existing defaults.**
  Without a wish from the viewer, OS Services sends up to 3840x2160, up to 60 pictures a second, and up to 50 Mbit/s as the network allows; higher frame rates and bitrates require the viewer to ask and are allowed by OS Services by default.
- **`guestVideoSet` carries the set values.**
  The viewer calls it when the control channel opens and whenever the user changes a choice; older OS Services versions return `METHOD_NOT_FOUND`, which is logged and changes nothing, and older viewers never send it.
- **OS Services applies limits mid-session without reporting back.**
  Bitrate and frame rate update in place where the encoder can; a new size reopens capture and scales proportionally while keeping pointer mapping intact.
- **The viewer uses `[video.jetkvm]` for a JetKVM.**
  Its optional keys are `frame-rate` (pictures a second) and `bitrate` (Mbit/s), editable under **Settings → JetKVM**.
  Each key takes the connection's value, then the global value, then the device's setting.
  A zero explicitly gives the choice of that rate to the JetKVM, and two zeros restore automatic adaptation.
  The viewer writes the rates through `setOsServicesSettings` when the JetKVM session opens and when the requested rates change.
  With both rates unset, the viewer leaves the shared setting alone.
  A JetKVM shows the picture at the size the computer sends.

## Consequences

The protocol major stays unchanged, `videoInputState.fps` still reports the display's refresh rate, and there are no viewer frame reports.
