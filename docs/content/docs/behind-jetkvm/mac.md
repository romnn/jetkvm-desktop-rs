---
title: A Mac behind a JetKVM
linkTitle: Mac
description: "Install OS Services with Homebrew on a Mac that a JetKVM is plugged into, and allow it to record the screen."
weight: 3
---

# A Mac behind a JetKVM

This page installs OS Services, the service, on a Mac that a JetKVM is plugged into.

1. On the JetKVM's web page, turn on **Settings → OS Services → Enable OS Services**.
   Without that, the service finds no JetKVM.

2. If the Mac already has **IP-KVM OS Services** from JetKVM, [remove it]({{< ref "/docs/run/remove.md#on-a-mac" >}}) first, because [Homebrew](https://brew.sh) does not replace it.
   Then install the app, which this command puts into **Applications**:

   ```sh
   brew install romnn/tap/os-services
   ```

3. Open **IP-KVM OS Services** from **Applications**.
   The app starts the service and shows a confirmation.
   The service then starts each time you sign in.

4. At **Allow this KVM?**, [compare the fingerprints]({{< ref "/docs/behind-jetkvm/allow.md" >}}), and allow the JetKVM if they are the same.

5. Give the service the Screen Recording permission.
   macOS asks for it the first time that the service connects to the JetKVM.
   If you do not see the request, open **System Settings → Privacy & Security → Screen & System Audio Recording** and turn on **IP-KVM OS Services**.

   Without the permission, the JetKVM shows its HDMI capture.

The JetKVM's settings then say **Connected**.
If not, see [Messages behind a JetKVM]({{< ref "/docs/help/jetkvm-messages.md" >}}).

[The screen as text]({{< ref "/docs/behind-jetkvm/screen-as-text.md" >}}) needs one more permission.

Homebrew also has the app for a Mac with an Intel processor.
Nobody has tried that one with a JetKVM yet.
