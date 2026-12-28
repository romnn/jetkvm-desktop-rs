---
title: Messages behind a JetKVM
description: "The service does not connect to the JetKVM, the JetKVM shows its HDMI capture, or the display, the resolution or the screen as text is wrong."
weight: 4
---

# Messages behind a JetKVM

This page is for when [OS Services behind a JetKVM]({{< ref "/docs/behind-jetkvm" >}}) does not work, in the viewer or in the browser.
It also calls OS Services the service.

Start with what you see:

| What you see | Where to go on |
| --- | --- |
| The JetKVM's settings do not say **Connected** | [The service does not connect to the JetKVM](#the-service-does-not-connect-to-the-jetkvm) |
| A picture, but from HDMI and not from OS Services | [The JetKVM shows its HDMI capture](#the-jetkvm-shows-its-hdmi-capture) |
| A picture from the JetKVM, but no clipboard or files | If the JetKVM's settings say **Connected**, see whether the JetKVM allows the clipboard and files. Otherwise [the service does not connect to the JetKVM](#the-service-does-not-connect-to-the-jetkvm). |
| **No signal** in the viewer | The JetKVM gets no picture over HDMI. Wake the display, and check the cable. |
| The wrong display or size | [Display and resolution](#display-and-resolution) |

The reason is in [the log]({{< ref "/docs/run/logs.md" >}}) of the computer.
Look for its message below, and open it to see the fix.
In the commands, `ipkvm-os-services` is [the full path of the program]({{< ref "/docs/run/start.md#where-the-program-is" >}}).

## The service does not connect to the JetKVM

<details>
<summary>{{< def "no-usb-interface" >}}no OS Services USB interface found{{< /def >}}</summary>

**Cause:** The JetKVM does not offer OS Services on this USB connection.

**Fix:** Turn on **Settings → OS Services → Enable OS Services** on the JetKVM's web page.
If it is on, make sure that the JetKVM's firmware supports OS Services, and that the JetKVM's USB cable connects to this computer.

</details>

<details>
<summary>{{< def "kvm-not-approved" >}}the KVM … is not approved{{< /def >}}</summary>

**Cause:** You did not allow this JetKVM on this computer.

**Fix:** Compare the fingerprint in the log with the fingerprint in the JetKVM's OS Services settings.
If they are the same, click **Allow** (**Yes** on Windows) in the dialog, or run the `--approve-kvm` command that the log shows.

</details>

<details>
<summary>{{< def "approved-list" >}}the approved list … is damaged{{< /def >}}</summary>

**Cause:** The file that holds the JetKVMs you allowed cannot be read as a list of fingerprints.
The service opens no session until the list is valid.

**Fix:** Run `ipkvm-os-services --approve-kvm <fingerprint>` with the fingerprint in the JetKVM's OS Services settings.
The command replaces the damaged list with a list that holds only this JetKVM.
Allow each other JetKVM again.

</details>

<details>
<summary>{{< def "no-dialog" >}}no dialog program found to ask for approval{{< /def >}}</summary>

**Cause:** Linux: `zenity` is not installed.

**Fix:** Install `zenity`, or run `ipkvm-os-services --approve-kvm <fingerprint>`.

</details>

<details>
<summary>{{< def "usb-permission" >}}permission denied opening the KVM{{< /def >}}</summary>

**Cause:** Linux: the USB access rule is missing or out of date.

**Fix:** Click **Allow USB Access** in the dialog, or run the command that the log shows.
See [Linux installation]({{< ref "/docs/behind-jetkvm/linux.md" >}}).

</details>

<details>
<summary>{{< def "session-in-use" >}}the KVM session is already in use{{< /def >}}</summary>

**Cause:** Another copy of the service uses the session.

**Fix:** Stop the other copy, or sign out and sign in again.

</details>

<details>
<summary>{{< def "usb-requests" >}}the KVM could not cancel its USB requests{{< /def >}}</summary>

**Cause:** The USB function of the JetKVM does not respond.

**Fix:** Restart the JetKVM.

</details>

## The JetKVM shows its HDMI capture

When the service sends no video, the JetKVM shows its HDMI capture.
The clipboard, the terminal and file transfer continue.
After a capture or encoding failure, the service tries video again after 10 seconds.

<details>
<summary>{{< def "video-off" >}}the KVM has video off; waiting for it to turn video on{{< /def >}}</summary>

**Cause:** Video is off in the JetKVM's settings, or the JetKVM stopped after too many video failures.

**Fix:** Turn on **Video** in the JetKVM's OS Services settings.
If the JetKVM's web page says that video switched too often, turn **Video** off and on again.

</details>

<details>
<summary>{{< def "display-inactive" >}}video paused: display … is inactive; waiting for wake{{< /def >}}</summary>

**Cause:** The display is asleep.

**Fix:** Wake the display.
Video starts again when the display wakes.

</details>

<details>
<summary>{{< def "screen-recording" >}}video not available: this build has no Screen Recording grant{{< /def >}}</summary>

**Cause:** macOS did not give the Screen Recording permission.

**Fix:** Give the permission.
See [macOS installation]({{< ref "/docs/behind-jetkvm/mac.md" >}}).
If the app is already in the list, remove it and add it again.

</details>

<details>
<summary>{{< def "encoder-closed" >}}video not available: the hardware H.264 encoder does not open now{{< /def >}}</summary>

**Cause:** Windows or macOS: the hardware encoder worked before, but now it does not open, for example while its driver is updated.
The service tries again at least every 30 seconds.

**Fix:** If video does not come back, restart the computer.
If the encoder still does not open then, the CPU encodes the video.

</details>

### HDMI capture on Linux

<details>
<summary>{{< def "kvm-helper-old" >}}video not available: the installed capture helper is older than this service{{< /def >}}</summary>

**Cause:** You installed a newer version of the service, and the capture helper in `/usr/local/libexec` is older than the helper of that version.
Only an administrator can replace the helper.
The service does not capture with an older helper, so the JetKVM shows its HDMI capture.
The other services work.

**Fix:** In the dialog **Update the screen capture helper**, click **Update Helper** and enter an administrator password.
Video starts without a new sign-in.
If the dialog is closed, open **IP-KVM OS Services** from the applications menu, or sign out and sign in again: the dialog opens at each start of the service.
Without a dialog program, run `sudo ~/.local/share/ipkvm-os-services/app/AppRun --install-linux-access`.

</details>

<details>
<summary>{{< def "kvm-helper-missing" >}}video not available: drmtap-helper is not installed, or this account may not run it{{< /def >}}</summary>

**Cause:** The capture helper is missing, or you are not a member of the `ipkvm-capture` group.

**Fix:** Run `sudo ~/.local/share/ipkvm-os-services/app/AppRun --install-linux-access`.
This command installs the helper and adds you to the group.
Then restart the computer: signing out for a moment is not enough.

</details>

<details>
<summary>{{< def "render-node" >}}video not available: this account may not open the GPU's render node; add it to the render group{{< /def >}}</summary>

**Cause:** You are not a member of the `render` group.
Then only the user of the active desktop session can open `/dev/dri/renderD*`.
A screen lock that changes to a login screen removes this access.
Another session on the same seat also removes it.

**Fix:** Run `sudo usermod -aG render "$USER"`, then restart the computer.
Video starts again automatically when the access returns.

</details>

<details>
<summary>{{< def "no-scanout" >}}video not available: no display is being scanned out{{< /def >}}</summary>

**Cause:** The display is off or asleep.
Or the computer has no display: no HDMI cable goes to the JetKVM, and the computer has no panel or monitor.

**Fix:** Wake the display.
Video starts again automatically.
On a computer with no display, connect the HDMI cable of the JetKVM or a monitor.

</details>

<details>
<summary>{{< def "kvm-nvenc" >}}IP-KVM OS Services has no video: the encoder of the NVIDIA graphics card would not open{{< /def >}}</summary>

**Cause:** The computer runs the X server of the NVIDIA proprietary driver, and the driver's encoder NVENC is missing or does not work.
The lines before this one in the log have the reason.

**Fix:** Restart the computer if the driver was updated.
If that does not help, install the encoder library of the driver: `libnvidia-encode1` on Debian, and on Ubuntu `libnvidia-encode-` with the version of your driver, such as `libnvidia-encode-580`.
On another graphics card, and in a Wayland session, the CPU encodes the video instead.

</details>

<details>
<summary>{{< def "cursor-vpp" >}}[KMSVAAPI] create cursor VPP config: the requested VAEntryPoint is not supported{{< /def >}}</summary>

The JetKVM's web page shows no video from OS Services.
The other functions work.
After this line, the log shows `ipkvm-os-services: video not available: the capture pipeline failed to build; the log has why`.
The first line repeats while the problem stays.

**Cause:** The Intel VAAPI driver has no video processing function.
The service uses this function to draw the mouse pointer into the video.
On some Intel GPUs, the free driver package `intel-media-va-driver` does not have this function.
This problem occurred on Intel UHD Graphics 630, in a Lenovo M90q with Ubuntu 26.04.
Then `vainfo` shows no line with `VAProfileNone` and `VAEntrypointVideoProc`.
Newer Intel GPUs, for example the Intel N100, have the function with the free driver.

**Fix:** Install the non-free driver package `intel-media-va-driver-non-free`.
This package replaces the free package.
On Ubuntu, the package is in the `multiverse` component.
On Debian, the package is in the `non-free` component.
Then [restart the service]({{< ref "/docs/run/start.md#restart" >}}).

</details>

<details>
<summary>{{< def "kvm-vaapi" >}}Failed to initialise VAAPI connection: -1 (unknown libva error){{< /def >}}</summary>

After this line, the log shows `Failed to created derived device context: -5` and `[KMSVAAPI] graph config failed: -5`.
The CPU then encodes the video.
In a virtual machine without a graphics card, this is how it must be.

**Cause:** The VAAPI driver for the GPU did not load.
No driver package is installed, or the wrong driver is selected, for example by the `LIBVA_DRIVER_NAME` environment variable.

**Fix:** To encode on Intel or AMD graphics, [install its driver]({{< ref "/docs/getting-started/encoders.md#intel-and-amd-on-linux" >}}).

</details>

<details>
<summary>{{< def "no-encoder" >}}video not available: neither the GPU nor the CPU can encode the display's picture; the log has why{{< /def >}}</summary>

**Cause:** The GPU has no encoder for the display, and the CPU cannot read its picture, or the display is larger than 3840x2160.

**Fix:** Set the display to 3840x2160 or less.
Or use Intel or AMD graphics with a current Mesa VAAPI driver, or NVIDIA graphics with the proprietary driver.

</details>

<details>
<summary>{{< def "libdrmtap" >}}video not available: libdrmtap is not installed, or is not the version this service was built against{{< /def >}}</summary>

**Cause:** The build does not contain the correct version of the library.

**Fix:** Use the AppImage.
For a development build, run `packaging/libdrmtap/build.sh`.

</details>

## Display and resolution

<details>
<summary>{{< def "multiple-displays" >}}multiple KVM displays{{< /def >}}</summary>

**Cause:** More than one display has a monitor name that starts with `JetKVM`.

**Fix:** Select the capture display on the JetKVM's web page.

</details>

<details>
<summary>{{< def "display-not-found" >}}KVM display not found{{< /def >}}</summary>

**Cause:** The JetKVM display did not appear in 10 seconds.
If you did not select a display on the JetKVM's web page, the service looks only for a display whose monitor name starts with `JetKVM`.

**Fix:** Make sure that the JetKVM display is on in the display settings of the computer.
If the service still does not find it, select the capture display on the JetKVM's web page.
This is necessary when the KVM is not a JetKVM, when it presents a custom EDID, or when the system does not give the service the monitor names.
The log line shows the displays that the service found.

</details>

<details>
<summary>{{< def "layout-not-applied" >}}requested display layout not applied{{< /def >}}</summary>

**Cause:** The desktop did not apply the mirror or extend layout.
On Linux, the service can set the layout only in an X11 session.

**Fix:** Arrange the displays in the display settings of the computer.

</details>

<details>
<summary>{{< def "mode-not-set" >}}requested display mode not set{{< /def >}}</summary>

**Cause:** macOS or Windows did not apply the resolution from the JetKVM's settings.

**Fix:** Select the resolution in the display settings of the computer.

</details>

<details>
<summary id="other-resolution">The resolution is different from the JetKVM's setting</summary>

On macOS and Windows, the service sets the JetKVM display to the resolution of the JetKVM each time the JetKVM applies its settings.
The JetKVM applies its settings when video starts, when you turn on video, and when you change the resolution or the layout.
A resolution that you select in the display settings of the computer stays until then.

To get the resolution of the JetKVM again, do one of these steps on the JetKVM's web page:

- Turn video off and on again.
- Select a different resolution, then select the first resolution again.

On Linux, the service does not set the resolution.
Each time that you turn on video or change the resolution or the layout, the JetKVM connects its display again, and the desktop uses the resolution of the JetKVM.

</details>

## The screen as text

<details>
<summary>{{< def "accessibility" >}}accessibility not available: this build has no Accessibility grant{{< /def >}}</summary>

**Cause:** macOS did not give the Accessibility permission.

**Fix:** Give the permission.
See [The screen as text]({{< ref "/docs/behind-jetkvm/screen-as-text.md#on-a-mac" >}}).
If the app is already in the list, remove it and add it again.

</details>

<details>
<summary>{{< def "at-spi" >}}accessibility: no AT-SPI bus{{< /def >}} or {{< def "at-spi-2" >}}accessibility: no controls: no AT-SPI bus{{< /def >}}</summary>

**Cause:** Linux: the desktop session does not run the AT-SPI bus.
The JetKVM gets the windows without their controls.

**Fix:** Install the AT-SPI package of the distribution, for example `at-spi2-core` on Debian and Ubuntu.
Then sign out and sign in again.

</details>

<details>
<summary id="no-elements">The JetKVM gets no text of the screen on Linux</summary>

**Cause:** The desktop session is a Wayland session.
The service offers the screen as text only on an X11 session.

**Fix:** Sign in to an X11 session, if the desktop has one.

</details>

<details>
<summary id="no-controls">An application shows a window and no controls</summary>

**Cause:** The application does not give its controls to the accessibility interface of the OS, or it gives them only after the first read.

**Fix:** Ask again.
If the controls stay away, use the screenshot for this application.

</details>

## Opening the app on a Mac

<details>
<summary>{{< def "applications-folder" >}}move IP-KVM OS Services to the Applications folder, then open it from there{{< /def >}}</summary>

**Cause:** macOS: you opened the app from a folder other than **Applications**.

**Fix:** Drag the app to **Applications**, then open it from there.

</details>
