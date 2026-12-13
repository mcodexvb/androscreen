# AndroScreen

Use an Android phone as a touch screen for your PC: mirror a monitor, or (soon)
extend the desktop onto the phone as a second or third display, and control the
PC by touching the phone. Windows first, Linux later.

## Status

| Milestone | What works | State |
|---|---|---|
| 1. Mirror over USB | PC monitor streamed to the phone (H.264), also over Wi-Fi | done |
| 2. Touch back | Phone touches become real Windows multi-touch / pen input (pressure, hover, barrel button, eraser) | done |
| 3. Extend | Phone becomes a new monitor via [Virtual Display Driver](https://github.com/VirtualDrivers/Virtual-Display-Driver) | **this release** |
| 4. Wi-Fi polish | Discovery, pairing PIN, encryption | planned |
| 5. Several phones | Third screen and beyond | planned |
| 6. Linux host | PipeWire capture, uinput touch | planned |

## Layout

```
crates/protocol   wire protocol shared by host and phone (Rust, mirrored in Kotlin)
crates/host       PC app: capture (DXGI Desktop Duplication), H.264 encode, TCP server
android/          phone app: connects, decodes with MediaCodec, sends touch events
```

## Try it (Windows + USB)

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

Run `androscreen --bind 0.0.0.0` (allow it through Windows Firewall when asked)
and type the PC's IP address in the app. Wi-Fi traffic is not encrypted yet, so
only do this on a network you trust.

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

Windows does not let a normal app send input into windows running as
administrator. To control those, run `androscreen` as administrator too.

## Building

PC app (stable Rust):

```
cargo build --release          # target/release/androscreen(.exe)
cargo test
```

Screen capture is Windows-only for now; on Linux the host runs with
`--source test-pattern`, which is handy for testing the phone app.

Phone app (JDK 17 and the Android SDK, or just open `android/` in Android Studio):

```
cd android
./gradlew assembleDebug        # app/build/outputs/apk/debug/app-debug.apk
```

## Known limitations

- The mouse cursor is not drawn into the video.
- Encoding is software (OpenH264). Fine for 1080p30 on most CPUs; hardware
  encoding (NVENC / Quick Sync / AMF via Media Foundation) is planned.
- Touch and pen injection are Windows-only; on Linux they are logged.
- Rotated (portrait) monitors are streamed unrotated.
- One phone at a time.
