# How AndroScreen works

Background for the curious and for security reviewers. For everyday use, see
the [user guide](GUIDE.md).

## Internet connections

By default there are no relay servers: the tablet connects straight to the PC. Turn on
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

### When nothing gets in: hole punching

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

### Last resort: your own relay

For those networks you can run your own small relay on Cloudflare (the
`relay/` folder: a Worker with one room per PC). Set its `https://` address as
`relay` in `%APPDATA%\AndroScreen\settings.json` (or pass `--relay URL`
together with `--internet`). The tablet learns the address the next time it
connects and tries the relay only after hole punching fails. The relay only
forwards the already encrypted TLS stream, so it can't see the screen or the
input; it sees only a room name derived from the pairing.

## Security and pairing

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

## Unlocking a locked PC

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
