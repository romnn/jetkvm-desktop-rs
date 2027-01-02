# Changelog

## Unreleased

## v1.2.2

- **With a Cyrillic, Greek or other keyboard layout that has no V,** Ctrl+V waits for the text or picture that you just copied, as it does with a V. It could paste what was copied before. ([#381](https://github.com/romnn/jetkvm-desktop-rs/pull/381))
- **Settings** says when the sound comes through the JetKVM instead of the direct connection. The other computer then has to play to the JetKVM's sound card to be heard. ([#379](https://github.com/romnn/jetkvm-desktop-rs/pull/379))
- **Skipping in a recording is quick** when it was made over a direct connection. The player had to decode up to a minute of pictures first, and now it is about five seconds. ([#378](https://github.com/romnn/jetkvm-desktop-rs/pull/378))
- **A TV with AirPlay or Google Cast plays on when only the bitrate changes.** With an NVIDIA card in the other computer, the picture on the TV could be gone for one to two seconds then. ([#377](https://github.com/romnn/jetkvm-desktop-rs/pull/377))
- **The sound on such a TV stays close to the picture.** A hiccup of the connection could make it later for good, by as much as the hiccup lasted. Now some of the sound may be missing instead. ([#377](https://github.com/romnn/jetkvm-desktop-rs/pull/377))
- **This computer is silent while a TV plays.** Turn **Mute this computer** off in the list of the TVs to hear the sound on both, which is `mute-this-computer-on-tv = false` in the settings file. ([#377](https://github.com/romnn/jetkvm-desktop-rs/pull/377))
- **Match the sound of a TV to its picture.** Some TVs play it later, such as an LG TV by more than a third of a second. **Sound calibration** in the list of the TVs flashes and beeps on the TV and finds out by how much, and **Save** keeps that for this TV. `jetkvm-desktop measure-tv` can read it from a video of the TV too. It is `sound-lag` below `[tvs."NAME"]` in the settings file, for a TV with AirPlay or Google Cast. ([#377](https://github.com/romnn/jetkvm-desktop-rs/pull/377))

## v1.2.1

- **Record a screencast.** `jetkvm-desktop --record demo.mkv` records the other computer's picture as it arrives, and its sound, until you leave the viewer. `--include-microphone` adds your voice in a track of its own, which the other computer does not hear, and `--include-microphone="Desk Mic"` takes another microphone than the default one. When the picture's size or codec changes, the recording goes on in `demo-2.mkv`. ([#372](https://github.com/romnn/jetkvm-desktop-rs/pull/372))

## v1.2.0

- **Ask for a password on top of the pairing.** `ipkvm-os-services --set-password` on the other computer sets one, with OS Services newer than 1.1.0. Every viewer then asks for it each time that you connect directly, and so do the `machine` commands. A viewer from before this has to be updated for such a computer. ([#356](https://github.com/romnn/jetkvm-desktop-rs/pull/356))
- **Lock the viewer itself with a password.** `jetkvm-desktop --set-password` sets one, which the viewer asks for each time that it starts, before it connects to anything, and so do the `machine` commands and `--print-key`. It encrypts the private key of the viewer, so a copy of that is of no use without it. With a password, those no longer run unattended. ([#359](https://github.com/romnn/jetkvm-desktop-rs/pull/359))
- **Breaking: the viewer does not start with a key file that it cannot use,** also for a JetKVM. That is one that is damaged, that other users can get at, or that leads nowhere. The viewer says what is wrong, and leaves the file as it is. ([#359](https://github.com/romnn/jetkvm-desktop-rs/pull/359))
- **Copy long and formatted text** over a direct connection, with OS Services newer than 1.1.0: up to 4 MiB instead of 64 KiB, and with the formatting of a web page or a table where the program that you paste into takes it. ([#348](https://github.com/romnn/jetkvm-desktop-rs/pull/348))
- **Pasting a picture waits for it,** up to two seconds, instead of asking you to try again. ([#348](https://github.com/romnn/jetkvm-desktop-rs/pull/348))
- **On a TV with AirPlay, the sound is closer to the picture.** The viewer had it play 70 ms later on an Apple TV and most others, and later still on a busy computer. ([#346](https://github.com/romnn/jetkvm-desktop-rs/pull/346))
- **Breaking: stream to a TV with a button instead of a setting.** It is beside the latency in **Metrics**, and on macOS also **View → Stream to a TV…**. The viewer looks for TVs with AirPlay or Google Cast while the list is open, and one that you turn on meanwhile appears within seconds. Moonlight finds the viewer only while the list is open or a TV plays. The `tv` key in the settings file is ignored. ([#343](https://github.com/romnn/jetkvm-desktop-rs/pull/343))
- **See why 4K changes nothing.** **Settings → Direct connection** greys out **4K** and **1440p** where they would look the same as a smaller one, and says how large the other computer's display is. After a change, a small circle turns until the picture has another size, for about five seconds at most. ([#340](https://github.com/romnn/jetkvm-desktop-rs/pull/340))
- **Full screen always shows the way out.** The black bar that was empty now says that Ctrl+Esc leaves full screen, for as long as it lasts. Beside the camera of a MacBook, it still says so for the first five seconds. ([#337](https://github.com/romnn/jetkvm-desktop-rs/pull/337))
- **The windows open in the middle and at a comfortable size.** The viewer takes 1600 by 900 points, or less on a smaller screen so that the side window fits beside it. Under X11 it was 800 by 600 pixels, which is tiny on a screen with a high resolution. On Wayland, it takes 1024 by 576 points, and the desktop decides where it opens. ([#336](https://github.com/romnn/jetkvm-desktop-rs/pull/336))
- **Both versions at a glance.** **Settings** in the side window and the HUD (`--hud`) show the version of the viewer and that of OS Services on the other computer, directly and through a JetKVM. ([#334](https://github.com/romnn/jetkvm-desktop-rs/pull/334))
- **Paste a picture from one computer on the next one** when you switch computers in the viewer. Pasting there brought what that computer had copied before. ([#350](https://github.com/romnn/jetkvm-desktop-rs/pull/350))
- **A picture that could not come over when you left the viewer,** as while files were copied, comes the next time you leave it. ([#350](https://github.com/romnn/jetkvm-desktop-rs/pull/350))
- **Under X11, a shortcut right after switching to the viewer arrives,** as when a clipboard manager gives the focus back and pastes. It could get lost, or reach the computer without Ctrl. ([#361](https://github.com/romnn/jetkvm-desktop-rs/pull/361))
- **On Windows, a second viewer that reads the settings or the paired computers at the same moment does not stop them from being saved.** ([#362](https://github.com/romnn/jetkvm-desktop-rs/pull/362))
- **`lanczos` and `bicubic` take a fraction of the graphics card's time and power,** and the picture looks the same. In a large window on a GTX 1080, `lanczos` takes under 2 ms a picture instead of 8 to 12. ([#366](https://github.com/romnn/jetkvm-desktop-rs/pull/366))
- **The latency in Metrics counts the whole way of a change,** from the other screen to the finished picture here, and is higher than before for the same speed. Until now it left out the time that the graphics card takes to scale and draw the picture, which was up to 12 ms with `lanczos` on an older card. With OS Services newer than 1.1.0, it also has the waiting on a slow connection in it, and a screen that stands still no longer pulls it down. ([#367](https://github.com/romnn/jetkvm-desktop-rs/pull/367))

## v1.1.0

- The viewer, command-line help and documentation use the same names for the computer, this computer, the JetKVM and the viewer. ([#318](https://github.com/romnn/jetkvm-desktop-rs/pull/318))
- **Keys that stay here work here.** In full screen under X11, a key in `keep-shortcuts`, such as `"VolumeUp"`, now does its work on this computer and still never reaches the other one. ([#311](https://github.com/romnn/jetkvm-desktop-rs/pull/311))
- **The direct connection always comes back by itself.** The JetKVM only stands in while a program of an administrator is in front on Windows or another viewer has the place, and you no longer press **Reconnect** afterwards. After another viewer, that needs OS Services newer than 1.0.0. ([#310](https://github.com/romnn/jetkvm-desktop-rs/pull/310))
- **An older version can read the settings of a newer one.** It ignores the keys that it does not know and names them in its log, instead of not starting. ([#312](https://github.com/romnn/jetkvm-desktop-rs/pull/312))
- **Music and films sound as they do there** over a direct connection: at full volume instead of 12 dB quieter, and in twice the quality with OS Services newer than 1.0.0. Through a JetKVM the sound stays quieter. A viewer that shows the computer it runs on now plays nothing. ([#306](https://github.com/romnn/jetkvm-desktop-rs/pull/306))
- **JetKVM sound and microphone work on every output and microphone**, Bluetooth, AirPlay, USB and virtual devices included, and stay off only when the viewer shows the computer it runs on. ([#249](https://github.com/romnn/jetkvm-desktop-rs/pull/249), [#271](https://github.com/romnn/jetkvm-desktop-rs/pull/271), [#315](https://github.com/romnn/jetkvm-desktop-rs/pull/315))
- **Breaking: the viewer takes no weaker encryption than the `cipher` you choose.**
  `aes256-gcm`, the strongest, now also counts for a direct connection, and for your input, the clipboard, files
  and the shell, which stayed at AES-128 without a word.
  A computer needs a newer OS Services than 1.0.0 for it, and the viewer reminds you of that when a direct
  connection ends while the encryption is set up.
  `--cipher` now works with the `machine` commands as well. ([#203](https://github.com/romnn/jetkvm-desktop-rs/pull/203))
- **Breaking: an ambiguous name or address starts nothing.**
  The viewer says how to start each match. Previously it used the first match, which could lead to a different
  computer or use different settings.
  The exact name of a connection always means that connection.
  A computer now starts with the settings of its connection however you name it: by the address in `direct`
  beside a JetKVM, by the name under which you paired it, or by the address where you paired it.
  Until now, all three got only the settings for every connection.
  `--direct` with the address of a connection in your settings takes its settings too, and keeps the `key` of
  the connection that it is given with.
  `--direct` now needs a JetKVM before it, and no longer takes a computer in that place.
  `machine pair` with the address of a computer sends the code to that address alone. ([#203](https://github.com/romnn/jetkvm-desktop-rs/pull/203))
- Set `allow-sound = false` or `allow-microphone = false` for one connection or all of them. The side window explains why a switch is gray. ([#268](https://github.com/romnn/jetkvm-desktop-rs/pull/268))
- Switch the microphone and sound in **Metrics**, or use **View → Microphone** on macOS. A red microphone means the viewer may be recording. ([#274](https://github.com/romnn/jetkvm-desktop-rs/pull/274))
- You can mute **Audio** before sound arrives, and **Microphone** shows **Turning off** until recording ends. ([#268](https://github.com/romnn/jetkvm-desktop-rs/pull/268))
- **Sound moves to the viewer** when connected directly to OS Services newer than 1.0.0 on macOS 15 or later with audio recording permission, or on Linux with PipeWire and the two `jetkvm-desktop` sound devices. ([#253](https://github.com/romnn/jetkvm-desktop-rs/pull/253), [#309](https://github.com/romnn/jetkvm-desktop-rs/pull/309))
- On Linux with PipeWire, OS Services creates both **jetkvm-desktop** devices at startup. Select them once in the other computer’s sound settings. ([#322](https://github.com/romnn/jetkvm-desktop-rs/pull/322))
- **Direct sound and microphone** use the other computer's audio devices only while the direct connection is selected. **Settings** says when its speakers are still on. ([#288](https://github.com/romnn/jetkvm-desktop-rs/pull/288))
- **Settings** says when sound is silent because the viewer could not set up audio conversion. ([#290](https://github.com/romnn/jetkvm-desktop-rs/pull/290))
- **The pointer no longer lags behind the mouse** in a direct connection: only your own one is left, in the shape
  that it has on the other computer. It takes a newer OS Services than 1.0.0 there; an older one works as before.
  Under Wayland, a pointer that is not in the desktop's cursor theme stays in the picture.
  ([#193](https://github.com/romnn/jetkvm-desktop-rs/pull/193), [#324](https://github.com/romnn/jetkvm-desktop-rs/pull/324))
- The viewer no longer shows a second pointer when you connect or when a TV starts or stops playing. ([#275](https://github.com/romnn/jetkvm-desktop-rs/pull/275))
- When the pointer is in the picture, clicking back into the viewer only moves it. After a keyboard switch, the first click goes through. ([#275](https://github.com/romnn/jetkvm-desktop-rs/pull/275))
- On a Retina display, the pointer over the picture is as sharp as elsewhere. ([#249](https://github.com/romnn/jetkvm-desktop-rs/pull/249))
- **3D programs and games** receive raw mouse movements while they hold the pointer over a direct connection. Linux with X11 and Windows switch on their own; elsewhere, **Settings → Window → Hold the mouse** holds the pointer at the next click. Press <kbd>Ctrl</kbd>+<kbd>Escape</kbd> to get the mouse back. ([#321](https://github.com/romnn/jetkvm-desktop-rs/pull/321))
- **Scrolling glides on a computer that is connected directly,** with a touchpad and with a wheel that turns
  in fine steps, also under Wayland, and the momentum that your system gives a touchpad comes along.
  It takes a newer OS Services than 1.0.0 there; an older one, a JetKVM, and a Linux desktop on X11 scroll in
  whole steps as before. ([#248](https://github.com/romnn/jetkvm-desktop-rs/pull/248))
- Scrolling no longer pauses and jumps on long-distance connections, and waiting scrolls still add up. ([#248](https://github.com/romnn/jetkvm-desktop-rs/pull/248))
- With X11, a wheel that reports its steps as buttons no longer scrolls twice as far. ([#248](https://github.com/romnn/jetkvm-desktop-rs/pull/248))
- **Touch the picture on Linux and Windows:** tap to click, move one finger to drag, hold for a right click, or move two fingers to scroll. ([#293](https://github.com/romnn/jetkvm-desktop-rs/pull/293))
- On Windows, a touch that the system takes back, as for a gesture of its own, no longer leaves a finger down in
  the side window. ([#248](https://github.com/romnn/jetkvm-desktop-rs/pull/248))
- The viewer and its other windows stop drawing when the desktop reports them hidden. Sound and TV playback continue, and the latest picture appears as soon as the viewer returns. ([#276](https://github.com/romnn/jetkvm-desktop-rs/pull/276))
- The picture no longer stutters while the mouse moves, which on X11 with an NVIDIA card showed only every fourth one. ([#190](https://github.com/romnn/jetkvm-desktop-rs/pull/190))
- **Starts on more computers with Linux:** where Vulkan cannot draw into the window, or only with the processor,
  the viewer tries OpenGL on the graphics card and says what it needs if neither driver works. ([#249](https://github.com/romnn/jetkvm-desktop-rs/pull/249))
- **From a connection that fails back to the list:** below the reason, such as a mistyped name, the viewer
  offers **Choose Another Computer**. ([#179](https://github.com/romnn/jetkvm-desktop-rs/pull/179))
- **Switch between computers and disconnect without closing the app:** **Computers** in the menu bar on
  macOS, or the computer's name at the top of the side window, leads to every saved computer, to a new one
  and back to the list.
  The list can stay open, as it hardly uses anything then, and works with the arrow keys and Enter.
  Held keys and marked passwords stay behind, and the next window reports unfinished work even without video.
  Only the latest choice counts, and settings stay with that connection even if another reaches the same computer.
  The next window reports failed or unconfirmed file transfers if you switch before the message is fully visible.
  If the graphics device is lost, **Controls** reopens even during a switch and the list avoids a restart loop. ([#205](https://github.com/romnn/jetkvm-desktop-rs/pull/205))
- **Settings** lets you choose software decoding, open Controls at launch and change a saved JetKVM's address or MQTT broker for the next launch. ([#273](https://github.com/romnn/jetkvm-desktop-rs/pull/273))
- **MQTT broker** accepts IPv6 addresses. Clearing the field keeps the comments in your settings file. ([#273](https://github.com/romnn/jetkvm-desktop-rs/pull/273))
- **Choose a display** in the side window's settings when connected directly to OS Services newer than 1.0.0. The viewer remembers your choice for each computer and ignores clicks until the new picture appears. ([#256](https://github.com/romnn/jetkvm-desktop-rs/pull/256))
- **Choose resolution, frame rate and bitrate on a direct connection** under **Settings → Direct connection**, or with `[video.direct]` for all or one connection, including 120 pictures a second and up to 100 Mbit/s when OS Services allows it. ([#292](https://github.com/romnn/jetkvm-desktop-rs/pull/292), [#319](https://github.com/romnn/jetkvm-desktop-rs/pull/319))
- **Choose frame rate and bitrate through a JetKVM** under **Settings → JetKVM**, or with `[video.jetkvm]` for all or one connection. Choose **Automatic** for both to restore automatic adaptation. Rates left unset everywhere keep the JetKVM's setting. ([#323](https://github.com/romnn/jetkvm-desktop-rs/pull/323))
- On Windows and macOS with OS Services newer than 1.0.0, the viewer warns you when a JetKVM shows a secondary display and blocks clicks that would land on the main display. ([#256](https://github.com/romnn/jetkvm-desktop-rs/pull/256))
- **Full screen** hides the desktop bars and dock. Use the side window or the viewer's top edge on Linux and Windows, or the green button or **View** menu on macOS. Ctrl+Escape leaves full screen. Switching in or out ends a drag in place. ([#250](https://github.com/romnn/jetkvm-desktop-rs/pull/250))
- **Between two viewers in full screen,** moving the pointer onto the other viewer moves focus, the keyboard and the clipboard there without a click. This works on Linux, on macOS 14 and newer, and on Windows, where nobody has tried it yet, as on a Mac. Set `follow-mouse = false` to turn it off. ([#307](https://github.com/romnn/jetkvm-desktop-rs/pull/307), [#320](https://github.com/romnn/jetkvm-desktop-rs/pull/320))
- **Full screen bars** show the computer's name and latency where the picture leaves room and update with the video. Choose one of six themes or turn them off in Settings or with `full-screen-bars`. ([#278](https://github.com/romnn/jetkvm-desktop-rs/pull/278))
- On MacBook displays with a camera cutout, the full screen bars use the space on either side of the camera. ([#294](https://github.com/romnn/jetkvm-desktop-rs/pull/294))
- **Settings → Keyboard** and the **Keyboard** menu on macOS send shortcuts with one click, including Ctrl+Alt+Delete through a JetKVM. ([#280](https://github.com/romnn/jetkvm-desktop-rs/pull/280))
- **Media and brightness keys** now reach a directly connected computer with OS Services newer than 1.0.0 when both desktops support the key. On Windows, unsupported playback keys stay local, including **Stop** when connected to a Mac. ([#281](https://github.com/romnn/jetkvm-desktop-rs/pull/281), [#284](https://github.com/romnn/jetkvm-desktop-rs/pull/284))
- **In full screen, every key goes to the other computer,** Super and Alt+Tab included, under X11 and Wayland too. <kbd>Ctrl</kbd>+<kbd>Escape</kbd> leads out. **Send all keys** does the same for a window. List shortcuts such as `Alt+D` in `keep-shortcuts` to keep them here. ([#272](https://github.com/romnn/jetkvm-desktop-rs/pull/272))
- On Windows, held keys survive switching to full screen and keys stay in order with mouse presses and releases. ([#272](https://github.com/romnn/jetkvm-desktop-rs/pull/272))
- **On macOS, Windows and supported X11 desktops,** the viewer adjusts its height when the picture changes shape. On Windows, the viewer won't shrink just because it spans two monitors. Drag an edge or corner to keep the picture's shape, even past the screen edge. ([#266](https://github.com/romnn/jetkvm-desktop-rs/pull/266))
- **One clipboard for both computers.** A paste waits for the last text you copied. Ordinary copies are silent. Sending a marked password requires your permission and a paste shortcut for a known operating system. ([#264](https://github.com/romnn/jetkvm-desktop-rs/pull/264))
- The viewer warns you once if you drop files before the new computer appears. On Linux, it lists unreadable items under **Settings → Files** and warns you if the list fails to arrive within five seconds or you switch computers first. ([#277](https://github.com/romnn/jetkvm-desktop-rs/pull/277))
- **Paste screenshots over a direct connection.** Copy a picture on either computer, switch focus and paste as usual. ([#329](https://github.com/romnn/jetkvm-desktop-rs/pull/329))
- **Bring back files and folders** over a direct connection with **Paste here** under **Settings → Files** after copying them on the other computer. It needs `allow-file-copy = true` in OS Services newer than 1.0.0. ([#262](https://github.com/romnn/jetkvm-desktop-rs/pull/262))
- **Power** lets you restart, put to sleep or shut down a directly connected Linux computer with `allow-terminal` enabled, and wake it on the local network. JetKVM controls and confirmations show the JetKVM address. Confirmations name the computer when known. ([#263](https://github.com/romnn/jetkvm-desktop-rs/pull/263))
- On macOS, the menu bar icon shows the viewer's latency and opens a menu with the computer's name and power actions. Turn it off in **Settings → Window** or with `menu-bar-icon = false`. ([#291](https://github.com/romnn/jetkvm-desktop-rs/pull/291))
- [Sign in after a Linux restart](https://romnn.github.io/jetkvm-desktop-rs/docs/direct/sign-in-screen/) explains how to let a paired viewer reach the sign-in screen with OS Services newer than 1.0.0. ([#267](https://github.com/romnn/jetkvm-desktop-rs/pull/267))
- **Screen readers** can use the list of computers and the **Controls** window, including the menus and latency readings. The viewer masks pairing codes and TV PINs and keeps addresses out of automatic announcements. ([#270](https://github.com/romnn/jetkvm-desktop-rs/pull/270))
- **The window's title names the computer,** and the side window is called **Controls** instead of
  Statistics. ([#205](https://github.com/romnn/jetkvm-desktop-rs/pull/205))
- `jetkvm-desktop machine terminal` through a JetKVM says which two settings to look at when there is no
  shell: the JetKVM's, and `allow-terminal` of OS Services, which versions after 1.0.0 need there too. ([#192](https://github.com/romnn/jetkvm-desktop-rs/pull/192))
- **Pictures no longer wait for the display,** so they can come up to a refresh earlier.
  Fast motion can show a tear, mostly in full screen; `tearing = false` in the settings file waits as before. ([#197](https://github.com/romnn/jetkvm-desktop-rs/pull/197))
- **What you drag follows the mouse more closely** over a direct connection, which now takes 250 positions a
  second instead of 60. ([#197](https://github.com/romnn/jetkvm-desktop-rs/pull/197))
- **Programs on a Mac can hear your microphone too,** over a direct connection to OS Services
  newer than 1.0.0.
  It takes a driver there, which an administrator installs once, and the viewer says what is missing. ([#244](https://github.com/romnn/jetkvm-desktop-rs/pull/244), [#316](https://github.com/romnn/jetkvm-desktop-rs/pull/316))
- **The end-to-end latency:** the side window shows how long the other computer takes to capture and encode
  a picture, as a part of the latency and with a graph of its own, directly and through a JetKVM.
  It takes an OS Services there that is newer than 1.0.0.
  Where the time is unknown, as for a picture from HDMI, the side window now says so. ([#195](https://github.com/romnn/jetkvm-desktop-rs/pull/195))
- **Metrics** names the slow part after three consecutive latency readings over 50 ms and turns it red after three over 100 ms. ([#247](https://github.com/romnn/jetkvm-desktop-rs/pull/247))
- The latency and its warning use the same three readings. A confirmed loss of picture turns the headline red. ([#247](https://github.com/romnn/jetkvm-desktop-rs/pull/247))
- In **Metrics**, the colors for packet loss, jitter and JetKVM temperature no longer flicker near their limits. ([#265](https://github.com/romnn/jetkvm-desktop-rs/pull/265))
- **Metrics** shows the other computer's CPU usage and screen refresh rate over a direct connection to OS Services newer than 1.0.0. CPU readings expire three seconds after the viewer asks for them. ([#245](https://github.com/romnn/jetkvm-desktop-rs/pull/245))
- **The way of the picture:** the side window draws which way it takes, directly or through a JetKVM with HDMI or
  USB, over the local network or over Tailscale, there also whether through the internet or a relay. ([#202](https://github.com/romnn/jetkvm-desktop-rs/pull/202))
- **HDMI or OS Services:** when the picture through a JetKVM changes from one to the other, the viewer says briefly
  where it comes from now. ([#204](https://github.com/romnn/jetkvm-desktop-rs/pull/204))
- **The language keys of a Japanese or Korean keyboard** go to the other computer from a Mac too, such as Eisū and
  Kana, and from Linux also where a keyboard has Katakana, Hiragana or Zenkaku/Hankaku as keys of their own. ([#239](https://github.com/romnn/jetkvm-desktop-rs/pull/239))
- On a Mac, the hint about the local network fits into the side window, and no longer sends whoever uses Terminal or SSH
  to a permission that they do not need. ([#239](https://github.com/romnn/jetkvm-desktop-rs/pull/239))

## v1.0.0

- **A native window that shows another computer's screen,** directly or through a JetKVM, and sends
  your keyboard, mouse and scroll wheel there.
  On a Mac, <kbd>Command</kbd>+<kbd>C</kbd> copies on the target, since <kbd>Command</kbd> acts as
  Control, and <kbd>Control</kbd> becomes the target's Super key.
  The address may be the URL of the device's web page over plain HTTP, such as `http://jetkvm.local/`. ([#143](https://github.com/romnn/jetkvm-desktop-rs/pull/143))
- **Starts without an address:** a window lists your connections, and the JetKVMs and computers on the
  local network and on your tailnet, to pick one or type an address. ([#113](https://github.com/romnn/jetkvm-desktop-rs/pull/113), [#173](https://github.com/romnn/jetkvm-desktop-rs/pull/173))
- **A direct connection is only for those who know each other:** the first time, the viewer asks for the 8
  digits that the computer shows, and afterwards a click connects.
  Without a person, `jetkvm-desktop machine pair` takes the code, or each side has the other's public key,
  from `jetkvm-desktop --print-key`, in its settings file. ([#173](https://github.com/romnn/jetkvm-desktop-rs/pull/173))
- **Nobody is thrown out unasked:** when somebody else is connected directly, the viewer says who and asks
  before it takes over, and whoever was replaced can take the computer back. ([#173](https://github.com/romnn/jetkvm-desktop-rs/pull/173))
- **The name of a computer is enough:** `jetkvm-desktop office` finds out whether a JetKVM or OS Services
  answers there, and at which port, also when the computer starts later. ([#166](https://github.com/romnn/jetkvm-desktop-rs/pull/166))
- **A JetKVM's password from a file:** with `password-file` for a connection in the settings file, the viewer
  and the `machine` commands log in by themselves, so the JetKVM can also stand in for a direct connection
  from the start. ([#169](https://github.com/romnn/jetkvm-desktop-rs/pull/169))
- **Quick to start:** the app starts connecting before it has prepared all of its video shaders, which can
  take seconds on Windows and at the first start. ([#165](https://github.com/romnn/jetkvm-desktop-rs/pull/165))
- **A side window with live metrics, power control and settings.** It shows the latency and which
  part of it comes from the network and from this computer, with graphs of the last 30 seconds, and
  what is in trouble turns red.
  The viewer shows the picture, and otherwise only what needs you, such as a lost connection. ([#75](https://github.com/romnn/jetkvm-desktop-rs/pull/75))
- **H.265 and H.264 decoded on the GPU:** on Linux through Vulkan video, without a round trip
  through main memory, or else NVDEC or VAAPI, on Windows through Direct3D 11, and on macOS through
  VideoToolbox.
  Where no hardware decoder takes the stream, or one keeps failing, the CPU decodes it, and
  `--software-decoding` skips the hardware altogether, the way around a broken decoder. ([#6](https://github.com/romnn/jetkvm-desktop-rs/pull/6), [#7](https://github.com/romnn/jetkvm-desktop-rs/pull/7), [#28](https://github.com/romnn/jetkvm-desktop-rs/pull/28), [#57](https://github.com/romnn/jetkvm-desktop-rs/pull/57))
- **Faster video on a Mac:** a picture stays on the GPU from the decoder to the window, instead of
  going through the CPU. At 4K, it is ready after about 9 ms instead of 21 ms. ([#107](https://github.com/romnn/jetkvm-desktop-rs/pull/107))
- **Vulkan video on Windows too:** where the graphics driver has it, a picture stays on the GPU
  from the decoder to the window.
  Direct3D 11 decodes everywhere else, and on Intel's graphics, some of whose drivers get the
  pictures wrong.
  Nobody has tried either of them on a Windows GPU yet. ([#118](https://github.com/romnn/jetkvm-desktop-rs/pull/118))
- **A picture that stays current.** Lost packets are repaired where they still can be, even during
  a 4K keyframe, and a decoder that falls behind skips to a fresh keyframe rather than let the
  picture lag.
  The window redraws only when something changed, so a still screen costs next to nothing. ([#32](https://github.com/romnn/jetkvm-desktop-rs/pull/32), [#45](https://github.com/romnn/jetkvm-desktop-rs/pull/45), [#58](https://github.com/romnn/jetkvm-desktop-rs/pull/58))
- **Runs without a Vulkan driver on Linux,** as on an old computer or in a virtual machine, where it
  draws with OpenGL instead. ([#117](https://github.com/romnn/jetkvm-desktop-rs/pull/117))
- **Pointer moves go out at most 60 times a second,** the newest position each time, so the device
  does not queue fast motion and play it back late; a key, wheel or button goes out at once.
  A device too busy to take that many, as one sending 4K OS Services video over its own Tailscale,
  still falls behind. ([#49](https://github.com/romnn/jetkvm-desktop-rs/pull/49))
- **A tap stays a tap while the viewer stands still,** as on a very busy computer: the target lets go of the key
  before it would repeat it, and a key that you do hold goes down again. ([#176](https://github.com/romnn/jetkvm-desktop-rs/pull/176))
- **A direct connection to the target,** without the JetKVM in between, where
  [this fork of OS Services](https://github.com/romnn/os-services) runs there: name its address with
  `--direct` or as `direct` in the settings file.
  The JetKVM powers the target meanwhile, and takes over when the direct connection fails or does not take
  your keyboard and mouse, or when you choose it in the settings.
  While Windows is locked or asks for permission, it does so after two seconds, and gives way by itself
  once the direct connection works again.
  The settings say how to allow your keyboard and mouse where the target does not take them yet.
  A target whose screen sleeps wakes with a key or a mouse move. ([#109](https://github.com/romnn/jetkvm-desktop-rs/pull/109), [#111](https://github.com/romnn/jetkvm-desktop-rs/pull/111), [#120](https://github.com/romnn/jetkvm-desktop-rs/pull/120), [#136](https://github.com/romnn/jetkvm-desktop-rs/pull/136), [#147](https://github.com/romnn/jetkvm-desktop-rs/pull/147), [#148](https://github.com/romnn/jetkvm-desktop-rs/pull/148))
- **The viewer says what changed, and then gets out of the way:** that the connection went from the
  direct one to the JetKVM, that dropped files arrived or a copied text did not, that the microphone
  stopped, or that the target takes no mouse.
  The words and the blur of the picture behind them fade out after a few seconds, and what lasts is in the
  side window. ([#147](https://github.com/romnn/jetkvm-desktop-rs/pull/147))
- **The pointer stays on the monitor you see** when the target has several and OS Services sends one
  of them, instead of moving across all of them.
  OS Services has to say where that monitor is, which so far only
  [this fork](https://github.com/romnn/os-services) does, on Linux with Wayland, and with X11 on
  NVIDIA cards. ([#104](https://github.com/romnn/jetkvm-desktop-rs/pull/104))
- **The target's audio plays in the window**, unless you mute it in the settings;
  `--no-audio` leaves it out.
  It plays on this computer's own sound hardware, USB speakers and headsets included, unless the
  output presents a JetKVM's USB identity, and stays off while a JetKVM is attached to this
  computer, to keep it from looping back through the device.
  A target connected to directly plays in stereo, on any output. ([#40](https://github.com/romnn/jetkvm-desktop-rs/pull/40), [#53](https://github.com/romnn/jetkvm-desktop-rs/pull/53), [#75](https://github.com/romnn/jetkvm-desktop-rs/pull/75), [#111](https://github.com/romnn/jetkvm-desktop-rs/pull/111))
- **A hint when macOS may keep the video off the local network:** through a VPN such as Tailscale, it
  arrives later, so the log and the side window say what to allow before you connect again.
  Nobody has tried it on a Mac yet. ([#134](https://github.com/romnn/jetkvm-desktop-rs/pull/134))
- **Your microphone reaches the target,** for a call there, when you turn it on in the settings.
  It is off again with every new connection and once you close the side window.
  While it is on, the metrics there say so.
  It works with a direct connection to Linux.
  Through a JetKVM whose USB microphone is on, nobody has tried it on a real one yet. ([#139](https://github.com/romnn/jetkvm-desktop-rs/pull/139), [#141](https://github.com/romnn/jetkvm-desktop-rs/pull/141), [#147](https://github.com/romnn/jetkvm-desktop-rs/pull/147))
- **The clipboard and dropped files on targets that run IP-KVM OS Services,** and their shell in
  your own terminal with `jetkvm-desktop machine terminal`, with or without a JetKVM in between.
  Your terminal takes keys as before afterwards, also when the connection was cut off.
  Through a JetKVM, the settings also set the bitrate and frame rate of their video, where a lower rate can keep
  the picture and the input from falling behind over a slow path.
  That rate is the device's own setting and stays until it is changed again. ([#67](https://github.com/romnn/jetkvm-desktop-rs/pull/67), [#75](https://github.com/romnn/jetkvm-desktop-rs/pull/75), [#119](https://github.com/romnn/jetkvm-desktop-rs/pull/119), [#174](https://github.com/romnn/jetkvm-desktop-rs/pull/174))
- **The clipboard outlasts a restart of a target that is connected to directly:** when the connection
  comes back and nothing is on the target's clipboard, it gets the text again that both shared. ([#121](https://github.com/romnn/jetkvm-desktop-rs/pull/121))
- **Passwords stay on this computer:** a text that your password manager marks as secret does not reach
  the target's clipboard, unless you set `share-clipboard-passwords = true` in the settings file. ([#144](https://github.com/romnn/jetkvm-desktop-rs/pull/144))
- **Power the target on and off** through the ATX or DC power extension or Wake-on-LAN, from the
  side window, the menu bar on macOS or `jetkvm-desktop machine`, each action confirmed first. ([#24](https://github.com/romnn/jetkvm-desktop-rs/pull/24), [#75](https://github.com/romnn/jetkvm-desktop-rs/pull/75))
- **The stream on a TV:** turn on **Stream to a TV** in the settings, and choose an Apple TV,
  Chromecast or Google TV there, which needs no app, or open the free Moonlight app on the TV for less
  delay.
  A TV that shows a PIN is paired by it once, and the picture is passed on as the JetKVM sends it, with
  the sound. ([#81](https://github.com/romnn/jetkvm-desktop-rs/pull/81), [#85](https://github.com/romnn/jetkvm-desktop-rs/pull/85))
- **A settings file in TOML**, `~/.config/jetkvm-desktop/config.toml` or the one named with `-c`,
  with settings for every JetKVM and per connection.
  `jetkvm-desktop office` starts the connection of that name, and what you change in the side window
  is saved there. ([#77](https://github.com/romnn/jetkvm-desktop-rs/pull/77))
- **Reconnecting on its own** after the network fails, and at the press of a button after another
  client took the device over.
  The window says why the connection ended, in the target's own words where it has some. ([#62](https://github.com/romnn/jetkvm-desktop-rs/pull/62), [#120](https://github.com/romnn/jetkvm-desktop-rs/pull/120))
- **Devices with a password.** The window asks for it, logs in, and asks again when the device
  ends the login.
  Beside a direct connection, it asks once you choose the JetKVM in the settings. ([#23](https://github.com/romnn/jetkvm-desktop-rs/pull/23), [#143](https://github.com/romnn/jetkvm-desktop-rs/pull/143))
- **Scaling algorithms to choose from,** in the settings or with `--scaling`: `bilinear`, the
  default, `area`, `bicubic` and `lanczos`, so a 4K picture in a small window need not alias. ([#31](https://github.com/romnn/jetkvm-desktop-rs/pull/31), [#75](https://github.com/romnn/jetkvm-desktop-rs/pull/75))
- **The device encrypts media with its cheapest cipher,** AES-128 in counter mode, which cost it
  about 13% less CPU per megabit than AES-256-GCM and 10% less than AES-128-GCM; `--cipher`
  prefers another. ([#41](https://github.com/romnn/jetkvm-desktop-rs/pull/41))
- **A heads-up display with `--hud`:** the frames received, decoded and shown per second, the
  latency from a frame's first packet, the bitrate, ICE round trip, jitter, loss, and the NACKs
  and PLIs sent. ([#25](https://github.com/romnn/jetkvm-desktop-rs/pull/25), [#26](https://github.com/romnn/jetkvm-desktop-rs/pull/26), [#75](https://github.com/romnn/jetkvm-desktop-rs/pull/75))
- **The JetKVM's own temperature, load and memory,** from the reports it publishes every 15 seconds
  once MQTT is on in its settings.
  Plain MQTT only; a login from `JETKVM_MQTT_USERNAME` and `JETKVM_MQTT_PASSWORD` goes only to a
  broker named with `--mqtt-broker`, `JETKVM_MQTT_BROKER` or your own settings file, in cleartext. ([#26](https://github.com/romnn/jetkvm-desktop-rs/pull/26), [#75](https://github.com/romnn/jetkvm-desktop-rs/pull/75), [#77](https://github.com/romnn/jetkvm-desktop-rs/pull/77))
- **Prebuilt binaries for Linux, macOS and Windows, each for x86-64 and ARM,** and a Homebrew cask.
  On macOS, they run from macOS 11 on.
  Building from source on Linux and Windows compiles the static FFmpeg it links, and on Windows
  needs Rust's GNU toolchain in MSYS2. ([#5](https://github.com/romnn/jetkvm-desktop-rs/pull/5), [#57](https://github.com/romnn/jetkvm-desktop-rs/pull/57), [#126](https://github.com/romnn/jetkvm-desktop-rs/pull/126))
