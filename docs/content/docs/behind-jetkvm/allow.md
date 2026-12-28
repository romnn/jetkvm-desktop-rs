---
title: Allow the JetKVM
description: "Compare the fingerprint of the JetKVM before you allow it, and allow or remove one from a terminal."
weight: 4
---

# Allow the JetKVM

When a JetKVM connects for the first time, OS Services on the other computer shows the dialog **Allow this KVM?** with the JetKVM's fingerprint.
The JetKVM's web page shows its fingerprint in the OS Services settings, and the viewer in **Settings** of the side window.

1. Compare the two fingerprints.
2. If they are the same, click **Allow** (**Yes** on Windows).
   The settings then say **Connected**.

   If they are different, click **Don't Allow** (**No** on Windows).

Each user of the computer allows the JetKVM one time.

## From a terminal

Run one of these commands as the user of the desktop.
Outside Homebrew, `ipkvm-os-services` is [the full path of the program]({{< ref "/docs/run/start.md#where-the-program-is" >}}).

```sh
# Allow a JetKVM
ipkvm-os-services --approve-kvm <fingerprint>

# Remove a JetKVM
ipkvm-os-services --forget-kvm <fingerprint>
```

If you remove a JetKVM that is connected, the service ends its session in approximately one second.
The dialog **Allow this KVM?** then shows again.
