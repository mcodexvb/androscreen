# AndroScreen

Use an Android phone as a touch screen for your PC: mirror a monitor, or (soon)
extend the desktop onto the phone as a second or third display, and control the
PC by touching the phone. Windows first, Linux later.

## Status

| Milestone | What works | State |
|---|---|---|
| 1. Mirror over USB | PC monitor streamed to the phone (H.264), also over Wi-Fi | done |
| 2. Touch back | Phone touches become real Windows multi-touch / pen input (pressure, hover, barrel button, eraser) | done |
| 3. Extend | Phone becomes a new monitor via [Virtual Display Driver](https://github.com/VirtualDrivers/Virtual-Display-Driver) | done |
| 4. Secure Wi-Fi | TLS encryption, one-time pairing with a 6-digit code, LAN discovery | done |
| Desktop app | Windows installer, tray icon, pairing dialog, settings, start with Windows | done |
| Tablet app | Mouse and trackpad modes, keyboard, picture-in-picture, stays connected in the background, auto-reconnect | **this release** |
| 5. Several phones | Third screen and beyond | planned |
| 6. Linux host | PipeWire capture, uinput touch | planned |

## Layout

```
crates/protocol   wire protocol shared by host and phone (Rust, mirrored in Kotlin)
crates/host       PC host library + `androscreen` command-line tool: capture (DXGI Desktop
                  Duplication), H.264 encode, TLS server, touch injection, virtual monitor
crates/camshare   shared-memory layout between the host and the virtual camera
crates/vcam       Windows 11 virtual camera (Media Foundation media source DLL)
crates/desktop    AndroScreen desktop app (Tauri 2): tray icon, settings window, pairing dialog
crates/punch      hole punching for internet connections: DHT rendezvous, UDP stream
                  (also built as the Android app's native library)
android/          phone app: connects, decodes with MediaCodec, sends touch events
```

## Desktop app (Windows)

Install `AndroScreen-setup.exe` (from a release or the `androscreen-desktop` CI
artifact). AndroScreen starts sharing right away and lives in the system tray:

- **Closing the window** keeps it running in the tray; **Quit** in the tray menu exits.
- **Display**: second screen (needs the Virtual Display Driver) or mirror, frame rate,
  quality, and whether touch and pen on the phone control the PC.
- **Connection**: Wi-Fi, LAN discovery, USB (keeps `adb reverse` set up and picks up a
  phone as soon as it is plugged in), and **Start with Windows** (starts in the tray).
- **Paired phones**: see and remove phones. A new phone gets a pairing dialog with the
  6-digit code; after 3 refused requests in 2 minutes new requests are ignored for a minute.
- **Activity**: the log, also saved to `%APPDATA%\AndroScreen\androscreen.log`.

Settings live in `%APPDATA%\AndroScreen\settings.json`, next to the PC's identity and
paired phones, which the command-line tool shares.

## Try it from the command line (Windows + USB)

1. On the phone, enable **Developer options → USB debugging** and plug it in.
   `adb devices` should list it.
2. Install the phone app: build it (below) or download the `androscreen-android`
   artifact from the latest CI run, then `adb install app-debug.apk`.
3. On the PC, run:
   ```
   androscreen --adb
   ```
   This sets up `adb reverse tcp:27183 tcp:27183` and waits for the phone.
   Use `androscreen --list-displays` and `--display N` to pick a monitor.
4. Open **AndroScreen** on the phone, keep `127.0.0.1`, tap **Connect**.

### As a second monitor (extend mode)

1. Install the free, open-source [Virtual Display Driver](https://github.com/VirtualDrivers/Virtual-Display-Driver)
   once (it is signed; Windows 10/11):
   ```
   winget install --id=VirtualDrivers.Virtual-Display-Driver -e
   ```
2. Run `androscreen --adb --extend` and connect from the phone.

AndroScreen adds a monitor with the phone's exact resolution, streams it, and
removes it again when the phone disconnects (`--keep-display` keeps it). Arrange
it next to your main screen in **Settings → System → Display** like any monitor;
Windows remembers the position.

Adding a resolution the driver doesn't list yet (such as a tablet's 2000x1200)
writes to `C:\VirtualDisplayDriver\vdd_settings.xml`, which needs administrator
rights the first time. Without them the closest listed size is used.

### Over Wi-Fi

Run `androscreen` (it listens on all networks by default; allow it through
Windows Firewall when asked). Open the app on the phone: PCs on the same Wi-Fi
appear in a list. Tap one.

### From anywhere over the internet

No relay servers: the tablet connects straight to the PC. Turn on
**Connection > Allow paired tablets from the internet** in the desktop app
(or pass `--internet`). The PC then:

- listens on IPv6 as well, which many home and mobile networks route directly;
- asks the router to forward its port with UPnP, and learns the public IPv4 address
  (from the router, or a public STUN server if UPnP is off).

Scan the QR code on Home once while the tablet is on the same network; the code
carries these addresses. Later, "Connect to <PC>" tries the local network first
and then the internet addresses.

Only tablets that already paired (and have a device key) can log in from the
internet. Pairing a new tablet works only on the local network, so strangers
can't even start it. If the router has no UPnP and the network has no IPv6,
forward the port by hand or use a VPN such as Tailscale. Mobile carriers that put
the PC behind their own NAT (CGNAT) block incoming IPv4; IPv6 usually still works.

#### When nothing gets in: hole punching

When neither the local network nor the addresses above answer, the tablet
punches through both routers, still without any server of ours:

1. The PC and the tablet each leave an encrypted note in the public BitTorrent
   DHT saying where they can be reached right now. The notes are signed and
   encrypted with keys derived from the pairing, so nobody else can read them,
   write them or even tell they belong together.
2. Both send UDP packets to each other at the same time, so each router sees
   outgoing traffic and lets the other side's packets in. Every packet carries a
   MAC from the pairing; anything else is dropped.
3. A reliable stream over that UDP path carries the usual TLS session, with
   the PC's pinned certificate and the tablet's device key. The PC treats it as
   an internet connection: login only, never pairing.

This needs internet access allowed on the PC (it publishes its note only then),
and it takes 10 to 40 seconds to connect. It works with most home routers and
mobile hotspots; two networks that both give every destination a different
port (some carriers and company firewalls) still can't reach each other.

### Security and pairing

Every connection, USB or Wi-Fi, is encrypted with TLS. The first time a phone
connects, the PC and the phone both show the same 6-digit code; accept on both
(type `y` in the PC window). After that the phone reconnects without asking,
and nobody else can connect without being approved at the PC.

The code is derived so that a device sitting between the phone and the PC
can't make the two codes match (a commit-then-reveal exchange; see
`crates/protocol/src/pairing.rs`). The PC stores only a hash of each phone's
access token, in `%APPDATA%\AndroScreen`.

Each tablet also makes a device key inside Android's Keystore (its secure
hardware; the private half can't be copied out, even by the app). The PC
saves the public half at pairing and asks for a signature on every
connection, so a token copied off the tablet is useless on its own. Tablets
paired by an older app version have no device key; pair them again to add one.

Phones log in and pair on their own connections, so someone who connects
and stalls can't keep a paired tablet out; only one new pairing runs at a time.
Pairing the same tablet again replaces its old pairing, and pairings unused
for 180 days are forgotten.

Optionally, set a pairing password (desktop app: Connection page; command
line: `--pair-password` or `ANDROSCREEN_PAIR_PASSWORD`). A new phone must then
type it as well; the phone proves it knows the password without sending it,
and the PC only shows its pairing prompt after a correct password. After 5
wrong passwords in 10 minutes, pairing is refused for a while.

```
androscreen --list-paired     show paired phones
androscreen --forget-paired   unpair all phones
androscreen --bind 127.0.0.1  USB only, not reachable over Wi-Fi
```

### Useful options

```
--fps 60              target frame rate (default 30)
--bitrate-kbps 12000  video bitrate (default 8000)
--max-size 1280       cap the longer side of the video
--source test-pattern stream a moving test image instead of the screen
--no-input            view only: ignore touches from the phone
```

## Touch and pen

Fingers become Windows multi-touch (up to 10 fingers, so pinch-zoom, two-finger
scroll and edge swipes work like on a touchscreen laptop). An active stylus such
as the S Pen becomes a Windows pen, with pressure, hover, the side button
(right-click in most apps) and the eraser end.

## The tablet app

- **Quick menu**: a floating bubble you can drag anywhere. Tap it for Trackpad /
  Touch, Keyboard, Lock touch (view only), shortcuts (copy, paste, undo, Start,
  switch app, Task View, desktop, snip, Task Manager, close window), Minimize,
  Settings and Disconnect.
- **Trackpad** (default): the pointer doesn't jump to your finger. Slide to
  move, tap to click, press and hold then move to drag (or tap then drag), two
  fingers to scroll, two-finger tap to right-click. Three fingers left/right
  switch windows, up opens Task View, down shows the desktop; four fingers
  left/right switch virtual desktops. **Touch** acts like a touchscreen.
- **S Pen**: always a pen, with pressure and hover; your palm is ignored while
  the pen is down. Settings choose what the side button does while touching
  (right-click, eraser) and when clicked while hovering (right-click, undo,
  middle-click).
- **Share** (quick menu): the clipboard syncs both ways (text), Screenshot
  saves the PC's shared screen in Pictures\AndroScreen on the PC, and Send
  files puts files in Downloads\AndroScreen on the PC. To send from the PC,
  drop files on the AndroScreen window or use "Send files to the phone" on its
  Display tab; they land in Downloads/AndroScreen on the tablet.
- **Draw** (quick menu, or the pen's side button if you choose that): draw over
  the PC's picture with the S Pen; pressure sets the width, the side button or
  eraser end erases strokes, and Save to PC stores picture plus drawing as a
  PNG on the PC. The drawing stays on the tablet; the PC is not changed.
- **Write**: a box where S Pen handwriting turns into text (Samsung's
  handwriting-to-text works there); Type on PC sends it.
- **Switch screen** (mirror mode with several monitors): pick which PC monitor
  the tablet shows.
- **Keyboard** types on the PC, including Backspace, Enter, Tab and arrows. A
  keyboard attached to the tablet works too.
- **Minimize** shrinks the PC's screen to a floating window (picture-in-picture),
  also when you press Home. The connection stays up in the background with a
  notification that has a Disconnect button; swiping the app away disconnects.
- If Wi-Fi or USB drops, the app reconnects by itself for up to two minutes.
  When the PC ends the session it says why.
- If the PC's resolution changes, the picture follows without stretching.
- **Data use**: Settings > Picture quality offers Data saver (about 1.5 Mbit/s),
  Balanced (about 4 Mbit/s, default) and Best. A still screen sends almost
  nothing, video stops entirely while the app is minimized, and bursts of
  touch and mouse input are merged before sending.
- **Slow networks**: the PC adapts on its own. It notices when the network
  can't keep up (sending starts to wait) and lowers the bitrate within a
  second, then the frame rate, down to about 0.3 Mbit/s and 8 fps; when the
  network recovers it climbs back to your settings. The picture stays live
  rather than lagging seconds behind. Only changed screens are encoded, with
  an encoder tuned for text and UI.
- **Mobile hotspot**: works with a phone's hotspot (tablet and PC both joined)
  and with this tablet's or the PC's own hotspot. The app uses the Wi-Fi that
  reaches the PC even when that Wi-Fi has no internet. If Windows blocks it on
  the hotspot network, click **Allow on all networks** on the PC app's
  Connection tab.

Windows does not let a normal app send input into windows running as
administrator. To control those, run `androscreen` as administrator too.

### Connect with a QR code

The PC app's **Home** page shows a QR code. On the tablet tap **Scan QR code** and point it at it. The code holds the PC's addresses and its security fingerprint, so the tablet finds the PC even where searching doesn't work (phone hotspots) and knows it reached the right PC; you only accept the tablet on the PC. Scanning uses Google Play services (no camera permission needed).

### Tools for the app you're using

The tablet knows which app is in front on the PC (only the program's name and type are sent, never window titles) and puts tools for it at the top of the quick menu: PowerPoint, browsers (back, tabs, zoom), Word and Notepad (bold, italic, find), Excel (sheets, fill down), drawing apps (brush, eraser, undo, zoom), PDF readers (pages, annotate), video players (play/pause, seek), code editors and File Explorer. When a PowerPoint slide show starts, the presenter bar opens by itself and closes when the show ends. Turn this off in Settings ("Show tools for the app I'm using on the PC").

### PC sound on the tablet

Quick menu > **PC sound** plays what the PC plays on the tablet (handy for
videos and presentations). The PC records its own output (nothing to install)
and sends AAC at 128 kbit/s; the tablet drops sound that falls behind so it
stays in step with the picture. The setting is remembered. With **Sound only
here** on (the default), the PC's own speakers are muted while the sound plays
on the tablet and turned back on when it stops or the tablet disconnects. (A
few audio drivers also silence the recording when muted; then turn Sound only
here off.)

### Portrait

Quick menu > **Screen**: **Landscape** (default), **Portrait**, or
**Auto-rotate**. In second-screen mode the PC turns the virtual monitor with
the tablet, so it becomes a tall monitor when held upright; in mirror mode
the picture just fits the new shape.

### Zoom (trackpad mode)

Pinch on the tablet to zoom into the PC's picture (up to 4×) and move the
fingers while pinching to pan. A two-finger slide without pinching still
scrolls. Quick menu > Input > **Reset zoom** goes back to the whole screen.

### Drivers

Two features need free drivers that AndroScreen can't include: **Second
screen** needs the Virtual Display Driver, and the tablet as a **microphone**
needs VB-CABLE. The PC app checks for them and, when one is missing, shows a
button to install it (winget) or open its official download page.

### Media keys and volume buttons

Quick menu > **Media** has the PC's volume (down, mute, up) and its player
keys (previous, play/pause, next); they work with any player that reacts to
keyboard media keys. While the app is open, the tablet's own **volume
buttons** turn the PC's volume, unless the PC's sound plays only on the
tablet: then they change the tablet's volume as usual. **Volume buttons → PC**
turns that off. In presentation mode they still change slides.

### Privacy mode

Quick menu > **Privacy mode** turns the PC's own monitors black while the
tablet keeps showing and controlling the desktop (the black windows are left
out of the screen capture; needs Windows 10 2004 or newer). It ends when you
turn it off, disconnect, or someone at the PC presses **Ctrl+Alt+P**. It is
refused when the PC only allows viewing.

### What a tablet may do

In the PC app (Display tab) you choose whether the tablet may control the PC,
share the clipboard, send files, and play the PC's sound. The switches apply
right away, also in the middle of a session (`--no-input`, `--no-clipboard`,
`--no-files`, `--no-sound` on the command line).

### Record a session

Quick menu > **Record** saves the session as an MP4 in Movies/AndroScreen on
the tablet, with the PC's sound when PC sound is on. It stores the video the
PC already sends, so it costs no extra data or CPU on the PC. Tap Record again
to stop; recording also stops (and saves) when the session ends or the
picture size changes.

### Wake the PC

After connecting once, the tablet knows the PC's network card addresses and
shows **Wake <PC>** under "Last used". It sends a Wake-on-LAN packet on the
local network. The PC needs Wake-on-LAN turned on in its firmware and network
card settings; most PCs only wake this way over a network cable.

### Tablet camera and microphone for PC apps

Open the menu on the tablet and tap **Share > Camera to PC** or **Mic to PC**.
They only start from a tap on the tablet; the PC can't turn them on.

- **Camera:** apps on the PC (Teams, Zoom, the Camera app, OBS) see
  **AndroScreen Camera**. It needs a one-time setup: in the PC app, open
  **Display** and click **Set up camera** (one admin prompt). On Windows 11 it is
  a system virtual camera that every app sees, including the Camera app. On
  Windows 10 it is a DirectShow camera, which Zoom, Teams, Chrome, Edge, OBS and
  most desktop apps see; the built-in Camera app and other Store apps don't, and
  neither do 32-bit apps. The
  camera part is installed in `C:\Program Files\AndroScreen`, so ordinary
  programs can't replace what Windows' camera service loads. When the tablet
  camera is off, the camera shows a dark picture.
- **Microphone:** install the free [VB-CABLE](https://vb-audio.com/Cable/)
  driver once. AndroScreen plays the tablet microphone into **CABLE Input**;
  pick **CABLE Output** as the microphone in your app.

If the PC or the network falls behind, camera frames and audio are dropped
rather than delayed, and a problem with either never stops the screen.

### Presentation mode

Open the quick menu and tap **Present**. The laptop can stay at the projector while you walk around with the tablet (Wi-Fi or a phone hotspot).

- **Next / Back**: the big buttons, a swipe left or right on the slide, a tap on the slide, the S Pen side button, or the tablet's volume keys (down = next, up = back).
- **Start** (F5), **From here** (Shift+F5), **Black** (B), **End show** (Esc), and a timer (tap it to restart).
- **Draw (any app)**: the S Pen draws on top of whatever the PC shows, so everyone sees it on the projector. **Colour** cycles the ink colour, **Undo ink** removes the last stroke, **Erase ink** clears it all; closing the presenter bar or disconnecting clears it too. Clicks pass through the ink to the apps underneath.
- **Pen tools** for PowerPoint's slide show: **Laser** (the red dot follows the S Pen, hovering or touching), **Ink** and **Highlight** (draw on the slide for everyone; **Erase ink** clears it), **Pointer** (touching clicks, for links and videos).
- Tip: in second-screen mode, put PowerPoint's Presenter View (notes, next slide, timer) on the tablet and the slide show on the projector.

The arrows, B and Esc also work in Google Slides and most PDF viewers; the pen tools are PowerPoint's.

## Building

PC app (stable Rust):

```
cargo build --release          # target/release/androscreen(.exe)
cargo test
```

Desktop app (also needs Node.js for the installer; on Linux the WebKitGTK and
appindicator development packages):

```
cargo build -p androscreen-desktop
cd crates/desktop && npx @tauri-apps/cli@2 build --bundles nsis   # Windows installer
```

Screen capture is Windows-only for now; on Linux the host runs with
`--source test-pattern`, which is handy for testing the phone app.

Phone app (JDK 17 and the Android SDK, or just open `android/` in Android Studio).
The hole-punching library is Rust; build it first with the Android NDK and
[cargo-ndk](https://github.com/bbqsrc/cargo-ndk) (without it the app works, minus
hole punching):

```
cargo ndk -t arm64-v8a -t armeabi-v7a -t x86_64 -P 26 \
  -o android/app/src/main/jniLibs build --release -p androscreen-punch --features jni
cd android
./gradlew assembleDebug        # app/build/outputs/apk/debug/app-debug.apk
```

## Video encoding

On Windows, AndroScreen uses the graphics card's own H.264 encoder (AMD,
Intel or NVIDIA, through Media Foundation) when there is one. It uses far less
CPU than software encoding and gives a sharper picture at the same bitrate.
It is set up for low delay: no B-frames, constant bitrate, and the bitrate
follows the network. If the hardware encoder is missing or fails, the app
switches to OpenH264 (software) by itself. Choose it in the PC app under
**Display > Encoder**, or with `--encoder auto|hardware|software`. The
Activity page shows which one is in use.

When the hardware encoder sits on the same graphics card as the monitor, the
picture never leaves the card: the card's video processor scales it and
converts it to NV12 (BT.601, studio range), the pointer is drawn in by
touching only the small area under it, and the encoder reads the result
directly. That saves copying about 8 MB per frame to the CPU and back. If any
step isn't supported (older drivers, a monitor on another GPU), the CPU path
below is used by itself; `--cpu-convert` forces it. The log line every five
seconds shows how long capture and encoding take per frame.

Only what changes is processed: Windows reports which parts of the screen
changed, and only those rows are read back from the graphics card and
converted (on several CPU cores, straight into the encoder's NV12 format). A
still screen sends nothing but a refresh now and then, and typing or a moving
pointer costs a small part of a full frame.

## Locked PC (Win+L)

Windows shows the lock screen on a protected desktop that normal apps can't
see. When the PC locks, the tablet stays connected and says so, and the
picture comes back by itself after you unlock.

To unlock from the tablet, set it up once in the PC app (Settings > Unlock
from the tablet, one admin prompt). That installs a small Windows service,
`AndroScreenUnlock`, running as SYSTEM from `Program Files\AndroScreen`, and
writes the public keys of the tablets paired at that moment into
`%ProgramData%\AndroScreen\unlock-keys.json`, a folder only administrators
and SYSTEM can change. Then, on a locked PC, tap **Unlock** on the tablet:

1. The PC app asks the service over a local pipe. The service only answers
   apps in the console session, and the app only trusts a pipe served from
   session 0, so other programs can't pose as either side.
2. The service sends a random challenge; the tablet signs it with its
   hardware-held key (only within a minute of the tap). Unknown keys, bad
   signatures and sessions that aren't really locked are refused; five
   failures lock it out for ten minutes. A UAC prompt is never answered,
   because it isn't a locked session.
3. A helper then runs as SYSTEM on the lock screen, sends it to the tablet
   and types only pointer and keyboard input. It quits once the PC is
   unlocked, when the tablet goes, or after ten minutes.

Residual risks: the keys are taken from `paired.json` (which this user can
write) at the moment of setup, so set it up when you trust what runs on the
PC; anything already running as this user can still ask the tablet's
signed-in user to tap Unlock. Turn it off with **Turn off** in the same place.

## Known limitations

- Encoding is software (OpenH264). Fine for 1080p30 on most CPUs; hardware
  encoding (NVENC / Quick Sync / AMF via Media Foundation) is planned.
- Touch and pen injection are Windows-only; on Linux they are logged.
- Rotated (portrait) monitors are streamed unrotated.
- One phone at a time.
