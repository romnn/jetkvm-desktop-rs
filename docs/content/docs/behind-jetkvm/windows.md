---
title: A Windows computer behind a JetKVM
linkTitle: Windows
description: "Install OS Services with the setup on a Windows computer that a JetKVM is plugged into."
weight: 2
---

# A Windows computer behind a JetKVM

This page installs OS Services, the service, on a Windows computer that a JetKVM is plugged into.

1. On the JetKVM's web page, turn on **Settings → OS Services → Enable OS Services**.
   Without that, the service finds no JetKVM.

2. On the computer, download the file that ends in `windows_amd64_setup.exe`, or in `windows_arm64_setup.exe` for ARM, from the [latest release](https://github.com/romnn/os-services/releases/latest), and run it.
   It is not signed, so Windows may warn you.

   The setup installs the service for the current user, in `%LOCALAPPDATA%\IP-KVM OS Services`, and starts it.
   The service then starts each time you sign in.

3. At **Allow this KVM?**, [compare the fingerprints]({{< ref "/docs/behind-jetkvm/allow.md" >}}), and allow the JetKVM if they are the same.

The JetKVM's settings then say **Connected**.
If not, see [Messages behind a JetKVM]({{< ref "/docs/help/jetkvm-messages.md" >}}).

[Graphics cards and encoders]({{< ref "/docs/getting-started/encoders.md" >}}) says what encodes the video.
