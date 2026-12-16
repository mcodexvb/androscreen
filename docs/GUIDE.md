# AndroScreen user guide

This guide covers version 0.3.35 on Windows 10 and 11. AndroScreen has two
parts: the **PC app** (a window plus a tray icon) and the **tablet app** on
your Android phone or tablet. "Tablet" below means either.

- [1. Install on the PC](#1-install-on-the-pc)
- [2. Install on the tablet](#2-install-on-the-tablet)
- [3. Connect and pair](#3-connect-and-pair)
- [4. Second screen or mirror](#4-second-screen-or-mirror)
- [5. Touch, pen and trackpad](#5-touch-pen-and-trackpad)
- [6. The quick menu](#6-the-quick-menu)
- [7. Sound, camera and microphone](#7-sound-camera-and-microphone)
- [8. Settings on the PC](#8-settings-on-the-pc)
- [9. Settings on the tablet](#9-settings-on-the-tablet)
- [10. Troubleshooting](#troubleshooting)
- [11. Command line](#11-command-line)

## 1. Install on the PC

1. Download **AndroScreen-setup.exe** from the
   [Releases](https://github.com/mcodexvb/androscreen/releases) page.
2. Run it. If Windows SmartScreen warns about an unknown publisher, click
   **More info > Run anyway**.
3. AndroScreen opens and starts sharing right away. When Windows Firewall asks,
   allow it, so tablets on Wi-Fi can reach the PC.

Closing the window keeps AndroScreen running in the tray (next to the clock).
Use **Quit** in the tray menu to exit, and **Stop sharing** in the window to
pause without quitting.

### Optional drivers

AndroScreen can't include these, but the PC app checks for them and offers a
button to install each one when a feature needs it:

| Feature | Driver |
|---|---|
| Second screen | [Virtual Display Driver](https://github.com/VirtualDrivers/Virtual-Display-Driver/releases/latest) (free, signed) |
| Tablet as a microphone | [VB-CABLE](https://vb-audio.com/Cable/) (free) |

Mirror mode, touch, sound to the tablet and the camera need no extra driver.

## 2. Install on the tablet

1. On the tablet, download **androscreen.apk** from the same release.
2. Open it. Android asks to allow installing apps from your browser or file
   manager; allow it for this install.
3. Open **AndroScreen**.

Android 8.0 or newer is needed. A tablet with an S Pen gets pen pressure and
hover; any phone works with touch and trackpad.

## 3. Connect and pair

### On the same Wi-Fi (easiest)

1. Make sure the PC and the tablet are on the same Wi-Fi (or the tablet is on
   the PC's hotspot, or both on a phone's hotspot).
2. On the tablet tap **Scan QR code** and point it at the code on the PC app's
   **Home** page. Or pick the PC from the list the tablet shows (tap **Search
   again** if it's empty).
3. The first time, both screens show a **6-digit code**. If they match, tap
   **Codes match** on the tablet and **Pair** on the PC.

After that the tablet connects without asking. Next time tap **Connect to
&lt;your PC&gt;** under "Last used", or turn on "Connect to the last PC when the
app opens" in the tablet's settings.

Only accept a pairing you started yourself. If a PC owner set a pairing
password, the tablet asks for it too.

### Over a USB cable

USB is the most stable connection and doesn't need Wi-Fi.

1. On the tablet, turn on **Developer options > USB debugging**
   (Developer options appear after tapping *Build number* in *About* seven
   times).
2. Install Android's platform-tools on the PC so `adb` works, and plug the
   tablet in. Accept the "Allow USB debugging?" prompt on the tablet.
3. In the PC app's **Connection** page, turn on **Allow tablets on a USB
   cable**. If adb isn't on your PATH, enter its location there.
4. On the tablet, type `127.0.0.1` as the PC's address and connect.

AndroScreen keeps the cable connection set up and picks the tablet up again as
soon as it's plugged in.

### From another network (internet)

You can reach your PC from anywhere with a tablet you already paired:

1. On the PC app's **Connection** page, turn on **Allow paired tablets from the
   internet**.
2. While the tablet is still on the same network as the PC, scan the QR code
   on Home again, so it learns the PC's internet addresses.
3. Away from home, tap **Connect to &lt;your PC&gt;**. The tablet tries the local
   network first, then the internet, then punches through both routers.
   This can take up to a minute.

New tablets can only pair on the local network, so strangers can't even start
pairing from the internet. Details: [How it works](HOW-IT-WORKS.md#internet-connections).

### Wake the PC

After connecting once, the tablet shows **Wake &lt;your PC&gt;** under "Last
used". It sends a Wake-on-LAN packet on the local network. The PC needs
Wake-on-LAN turned on in its firmware and network card settings; most PCs only
wake this way over a network cable.

## 4. Second screen or mirror

Choose on the PC app's **Home** page, under "What the tablet shows":

- **Second screen**: Windows gets an extra monitor with the tablet's exact
  resolution. Drag windows onto it. Arrange it next to your main screen in
  **Windows Settings > System > Display** like any monitor; Windows remembers
  where you put it. The monitor goes away when the tablet disconnects. Needs
  the Virtual Display Driver (see [Troubleshooting](#second-screen-needs-the-virtual-display-driver)).
- **Mirror**: the tablet shows the same picture as one of your monitors. Pick
  which one under **Display > Monitor to mirror**, or from the tablet with
  quick menu **Share > Switch screen**.

Change the mode, then connect the tablet again for it to apply.

### Portrait

Quick menu **Screen**: **Landscape** (default), **Portrait** or
**Auto-rotate**. In second-screen mode the virtual monitor turns with the
tablet and becomes a tall monitor; in mirror mode the picture fits the new
shape.

### Picture quality

On the PC: **Display > Frame rate**, **Quality** and **Encoder** (Automatic
uses the graphics card when it can). On the tablet: **Settings > Picture
quality** (Data saver, Balanced, Best). On a slow network the PC lowers the
quality by itself and raises it again when the network recovers.

## 5. Touch, pen and trackpad

Switch between the two input modes in quick menu **Input**.

**Trackpad** (default): the pointer doesn't jump to your finger.

| Gesture | Does |
|---|---|
| Slide one finger | move the pointer |
| Tap | click |
| Press and hold, then move (or tap then drag) | drag |
| Two fingers slide | scroll |
| Two-finger tap | right-click |
| Pinch | zoom into the picture (up to 4x); move while pinching to pan. **Input > Reset zoom** goes back |
| Three fingers left / right | switch windows |
| Three fingers up / down | Task View / show the desktop |
| Four fingers left / right | switch virtual desktops |

**Touch**: the tablet acts like a touchscreen on the PC, with up to 10 fingers,
so pinch-zoom, two-finger scroll and edge swipes work as on a touchscreen
laptop.

**S Pen** (or another active stylus): always a Windows pen, with pressure,
hover, the side button and the eraser end. Your palm is ignored while the pen
is down. In the tablet's settings choose what the side button does.

**Keyboard**: quick menu **Input > Keyboard** types on the PC, including
Backspace, Enter, Tab and the arrows. A keyboard attached to the tablet works
too.

**Lock touch** (Input) makes the tablet view-only until you turn it off.

Windows doesn't let a normal app control windows that run as administrator.
To control those, run AndroScreen as administrator too.

## 6. The quick menu

The floating bubble on the tablet opens the quick menu. Drag it anywhere.

- **Tools for the app you're using** (top): the tablet knows which app is in
  front on the PC (only its name and type, never window titles) and offers
  matching tools: PowerPoint, browsers, Word, Excel, drawing apps, PDF readers,
  video players, code editors and File Explorer.
- **Input**: Trackpad, Touch, Keyboard, Draw, Write, Present, Reset zoom, Lock
  touch.
  - **Draw**: draw over the PC's picture with the S Pen; **Save to PC** stores
    picture plus drawing as a PNG on the PC. The PC itself isn't changed.
  - **Write**: handwriting turns into text; **Type on PC** sends it.
  - **Present**: a presentation remote with big Next/Back buttons, Start,
    From here, Black, End show, a timer, a laser pointer and ink for
    PowerPoint, and drawing over any app. Volume keys and the pen's side button
    change slides. It opens by itself when a PowerPoint slide show starts.
- **Shortcuts**: copy, paste, cut, undo, redo, select all, save, find, Escape,
  Start, switch app, Task View, desktop, snip, Task Manager, close window.
- **Media**: PC volume down, mute, up; previous, play/pause, next; **Volume
  buttons → PC** (the tablet's volume buttons turn the PC's volume).
- **Share**: Send clipboard, Screenshot (saved in Pictures\AndroScreen on the
  PC), Send files (to Downloads\AndroScreen on the PC), Camera to PC, Mic to
  PC, PC sound, Sound only here, Privacy mode, Record, Switch screen.
  - **Privacy mode** turns the PC's own monitors black while the tablet keeps
    working. Pressing **Ctrl+Alt+P** at the PC ends it.
  - **Record** saves the session as an MP4 in Movies/AndroScreen on the
    tablet.
- **Screen**: Landscape, Portrait, Auto-rotate.
- **Session**: Minimize (a floating picture-in-picture window; the connection
  stays up in the background), Settings, Disconnect.

To send files from the PC to the tablet, drop them on the AndroScreen window
or use **Display > Send files…**. They land in Downloads/AndroScreen on the
tablet. Text you copy is shared both ways when the clipboard is allowed.

### Locked PC

When the PC locks (Win+L), the tablet stays connected and the picture comes
back after you unlock. To unlock from the tablet, click **Set up unlocking**
on the PC app's Display page once (one admin prompt). On a locked PC, tap
**Unlock** on the tablet and type your PIN or password there. Set it up again
after pairing another tablet.

## 7. Sound, camera and microphone

- **PC sound on the tablet**: quick menu **Share > PC sound**. With **Sound
  only here** on, the PC's speakers are muted meanwhile and come back when it
  stops.
- **Tablet camera as a webcam**: on the PC, click **Display > Set up camera**
  once (one admin prompt). Then tap **Share > Camera to PC** on the tablet.
  PC apps see **AndroScreen Camera**. On Windows 11 every app sees it; on
  Windows 10 Zoom, Teams, Chrome, Edge, OBS and most desktop apps do, but the
  built-in Camera app, other Store apps and 32-bit apps don't.
- **Tablet microphone**: install VB-CABLE once, then tap **Share > Mic to PC**.
  In your app pick **CABLE Output** as the microphone.

Camera and mic only start from a tap on the tablet; the PC can't turn them on.

## 8. Settings on the PC

| Page | What's there |
|---|---|
| Home | status, QR code, Second screen or Mirror, driver check |
| Display | monitor, frame rate, quality, encoder; what the tablet may do (control, clipboard, files, sound; applies immediately); camera setup; unlock setup; send files |
| Connection | Wi-Fi, discovery, internet, **Allow on all networks**, USB and adb location, pairing password, Start with Windows |
| Phones | paired tablets (remove one to make it pair again) and the PC's security code |
| Activity | the log, also saved to `%APPDATA%\AndroScreen\androscreen.log` |

Settings and pairings are stored in `%APPDATA%\AndroScreen`.

## 9. Settings on the tablet

Open with quick menu **Session > Settings**: what fingers do (trackpad or
touch), picture quality and data use, trackpad speed, pen side button,
picture-in-picture when leaving the app, size and delay overlay, reconnect by
itself, clipboard sharing, tools for the app in front, and connecting to the
last PC when the app opens.

## Troubleshooting

### "Second screen needs the Virtual Display Driver"

Windows doesn't have the virtual monitor driver yet.

1. On the PC app's **Home** page click **Install it** (uses winget) and follow
   the window that opens. Or click **Download page** and run the installer
   from the driver's GitHub releases.
2. If winget only added an app called **Virtual Driver Control**, open it and
   click **Install** there.
3. Connect the tablet again.

Mirror mode works without the driver in the meantime.

### "The virtual monitor did not appear" or "The display driver has stopped"

Open **Device Manager > Display adapters > Virtual Display Driver**. If it's
disabled, enable it. If it's there but not working, right-click it, choose
**Disable device**, then **Enable device**, and connect again.

### The tablet doesn't find the PC

- Check both are on the same network, and that AndroScreen runs on the PC (tray
  icon) and isn't stopped.
- Use **Scan QR code** instead of the list; it also works where searching
  doesn't (phone hotspots, guest networks).
- On a hotspot or a network Windows calls *Public*, click **Connection > Allow
  on all networks** in the PC app.
- Still nothing: use a USB cable.

### "That isn't an AndroScreen code"

Scan the code from the PC app's **Home** page, not another QR code.

### "A different PC used to answer at this address"

The tablet remembers each PC's security code (shown on the PC app's Phones
page) and warns when another one answers, in case something pretends to be
your PC. Continue only if you reinstalled Windows or AndroScreen on that PC;
then pair again.

### USB doesn't connect

- The Connection page says "adb was not found": install Android
  platform-tools, or enter the full path to `adb.exe` under **adb location**.
- Run `adb devices` on the PC; the tablet should show as *device*, not
  *unauthorized*. Accept the USB debugging prompt on the tablet.
- On the tablet use the address `127.0.0.1`.

### Touch doesn't control the PC

- **Display > Let touch and pen on the tablet control this PC** must be on.
- **Input > Lock touch** on the tablet must be off.
- Windows running as administrator (Task Manager, installers) ignore it unless
  AndroScreen runs as administrator too. UAC prompts can't be controlled.

### Laggy or blurry picture

- Prefer a USB cable or 5 GHz Wi-Fi.
- Lower **Display > Frame rate** or **Quality**, or choose Data saver on the
  tablet.
- Check **Display > Encoder** is Automatic; the Activity log says whether the
  graphics card's encoder is in use.

### No sound on the tablet

- **Display > Let the tablet play this PC's sound** must be on, and **PC
  sound** on in the quick menu.
- A few audio drivers also silence the recording when the speakers are muted:
  turn **Sound only here** off.

### The camera doesn't show up in an app

Click **Set up camera** again on the PC (after updating AndroScreen, too), then
restart the app that uses it. On Windows 10 the built-in Camera app and Store
apps can't see it; use Zoom, Teams, a browser or OBS.

### Internet connection fails

- Turn on **Allow paired tablets from the internet** and rescan the QR code on
  the same network first.
- Some mobile carriers and company networks block both direct connections and
  hole punching. A VPN such as Tailscale, a forwarded router port, or your own
  relay (see [How it works](HOW-IT-WORKS.md#last-resort-your-own-relay)) gets
  around that.

### Still stuck

Look at the PC app's **Activity** page or `%APPDATA%\AndroScreen\androscreen.log`;
the reason a connection ended is logged on both sides. Include it when you
report a problem.

## 11. Command line

Each release also has `androscreen.exe`, the same host without a window.
Run `androscreen --help` for all options. Common ones:

```
androscreen                     share over Wi-Fi (and USB with --adb)
androscreen --adb --extend      USB, as a second screen
androscreen --list-displays     list monitors; mirror one with --display N
androscreen --fps 60 --bitrate-kbps 12000
androscreen --no-input          view only
androscreen --internet          allow paired tablets from the internet
androscreen --list-paired       show paired tablets (--forget-paired unpairs all)
androscreen --bind 127.0.0.1    USB only, not reachable over Wi-Fi
```

Close the PC app before running the command-line tool; both use the same port
and the same pairings.
