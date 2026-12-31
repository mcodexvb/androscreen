# AndroScreen

Use an Android phone or tablet as a touch screen for your Windows PC. Mirror
one of your monitors, or add the tablet as a real second (or third) monitor,
and control the PC by touching it. Everything is encrypted, works over Wi-Fi
or a USB cable, and can reach your PC over the internet.

Current version: **0.3.35**. Windows 10 and 11 today; Linux is planned.

**New here? Read the [user guide](docs/GUIDE.md).**

## What it does

- **Second screen or mirror.** Second screen adds a virtual monitor with the
  tablet's exact resolution (landscape or portrait); drag windows onto it like
  any monitor. Mirror shows the same picture as one of your monitors.
- **Touch, pen and trackpad.** Fingers become Windows multi-touch, an S Pen or
  other active stylus becomes a Windows pen with pressure, hover and eraser, or
  use the tablet as a trackpad with gestures and pinch zoom.
- **Quick menu** on the tablet: keyboard, shortcuts, media keys, presentation
  remote, drawing and handwriting, file and clipboard sharing, screenshots,
  recording, privacy mode.
- **Sound and camera.** Play the PC's sound on the tablet; use the tablet's
  camera and microphone as a webcam and mic for Teams, Zoom and other PC apps.
- **Connect anywhere.** USB, Wi-Fi, phone hotspots, a QR code to connect in
  seconds, and optional access from the internet for tablets you paired.
- **Safe by default.** One-time pairing with a 6-digit code on both screens,
  TLS encryption, a hardware-held key on the tablet, per-tablet permissions.
- **Fast.** Uses the graphics card's H.264 encoder when there is one and
  adapts to slow networks.

## Requirements

| | |
|---|---|
| PC | Windows 10 or 11 (64-bit) |
| Phone or tablet | Android 8.0 or newer |
| Second-screen mode | The free [Virtual Display Driver](https://github.com/VirtualDrivers/Virtual-Display-Driver) (mirror works without it) |
| Tablet as microphone | The free [VB-CABLE](https://vb-audio.com/Cable/) driver |
| USB connection | USB debugging on the tablet and `adb` on the PC |

## Quick start

1. **PC:** download `AndroScreen-setup.exe` from the
   [Releases](https://github.com/mcodexvb/androscreen/releases) page (the newest
   one is at the top) and run it.
   AndroScreen starts and sits in the system tray.
2. **Tablet:** download `androscreen.apk` from the same release and install it
   (allow installing from your browser or file manager when Android asks).
3. Put both on the same Wi-Fi. In AndroScreen on the tablet tap **Scan QR
   code** and point it at the code on the PC app's **Home** page.
4. Check that both screens show the same 6-digit code, then accept on both.
5. Choose **Second screen** or **Mirror** on the PC app's Home page.

The [user guide](docs/GUIDE.md) covers USB, hotspots, the internet, every
quick-menu feature and troubleshooting.

## "Second screen needs the Virtual Display Driver"

You see this when Second screen is chosen but Windows doesn't have the virtual
monitor driver. AndroScreen can't ship it, but it's free and signed.

1. On the PC app's Home page click **Install it** (uses winget), or click
   **Download page** and run the installer from GitHub.
2. If winget only added an app called **Virtual Driver Control**, open it and
   click **Install** there.
3. Connect the tablet again.

If it still says so, open **Device Manager > Display adapters** and check that
**Virtual Display Driver** is listed and enabled (if it is, disable and enable
it once). Meanwhile, **Mirror** works without the driver. More in the
[troubleshooting section](docs/GUIDE.md#troubleshooting).

## Status and roadmap

| Area | State |
|---|---|
| Mirror and second screen, touch, pen, trackpad | done |
| Desktop app (installer, tray, pairing, settings) and tablet app | done |
| Wi-Fi, USB, hotspot, QR code, internet (direct, hole punching, optional relay) | done |
| Sound, camera, microphone, files, clipboard, recording, presenter tools | done |
| Unlocking a locked PC from the tablet | done, not yet tested widely |
| Several tablets at once (third screen and beyond) | planned |
| Linux host (PipeWire capture, uinput touch) | planned |

Known limitations: one tablet at a time; touch injection is Windows-only;
Windows doesn't let a normal app control windows running as administrator
(run AndroScreen as administrator to control those).

## For developers

```
crates/protocol   wire protocol shared by host and tablet (Rust, mirrored in Kotlin)
crates/host       PC host library + `androscreen` command-line tool: capture, encoding,
                  TLS server, touch injection, virtual monitor, sound, unlock service
crates/desktop    AndroScreen desktop app (Tauri 2): tray, settings, pairing dialog
crates/camshare   shared memory between the host and the virtual camera
crates/vcam       virtual camera (Windows 11 Media Foundation, Windows 10 DirectShow)
crates/punch      hole punching and relay client (also the Android app's native library)
relay/            optional Cloudflare Worker relay
android/          tablet app (Kotlin): decoding, input, quick menu
```

How connections, security, encoding and unlocking work:
[docs/HOW-IT-WORKS.md](docs/HOW-IT-WORKS.md).

### Building

PC (stable Rust):

```
cargo build --release          # target/release/androscreen(.exe)
cargo test
```

Desktop app and installer (also needs Node.js; on Linux the WebKitGTK and
appindicator development packages):

```
cargo build -p androscreen-desktop
cd crates/desktop && npx @tauri-apps/cli@2 build --bundles nsis
```

Screen capture is Windows-only for now; on Linux the host runs with
`--source test-pattern`, which is handy for testing the tablet app.

Tablet app (JDK 17 and the Android SDK, or open `android/` in Android Studio).
Build the hole-punching library first with the Android NDK and
[cargo-ndk](https://github.com/bbqsrc/cargo-ndk); without it the app works,
minus hole punching:

```
cargo ndk -t arm64-v8a -t armeabi-v7a -t x86_64 -P 26 \
  -o android/app/src/main/jniLibs build --release -p androscreen-punch --features jni
cd android
./gradlew assembleDebug        # app/build/outputs/apk/debug/app-debug.apk
```

CI builds the installer, the command-line tool and the APK for every pull
request and publishes them as a test pre-release.
