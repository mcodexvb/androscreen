# Sending files

AndroScreen moves files between a paired tablet and the PC over the Wi-Fi or
hotspot they share. The screen doesn't have to be shared for it, nothing goes
through the internet, and both directions work at the same time.

## Tablet to PC

- In any app (Gallery, Files, a browser): **Share > AndroScreen: send to PC**,
  then pick the PC.
- Or in AndroScreen: **Send files to <PC>** on the first screen, or
  **Share > Send files** in the quick menu while the PC's screen is showing.

Files are saved in `Downloads\AndroScreen`. Shared text or a link arrives as a
small text file.

## PC to tablet

Open AndroScreen on the tablet (its first screen is enough). On the PC, drop
files on the AndroScreen window, or open **Files > Choose files…**. They are
saved in `Downloads/AndroScreen` on the tablet. With several tablets open, pick
one under **Send to**. Folders can't be sent; zip them first.

The Files page and the tablet's notification show progress and speed, and both
can cancel. A half-finished file is deleted. If the Wi-Fi drops while the tablet
is sending, it reconnects and starts the unfinished file over.

## Good to know

- Pair the tablet once first (connect to the PC and compare the codes).
- **Display > Accept files from the tablet** on the PC turns receiving off.
- For the best speed use 5 GHz or 6 GHz Wi-Fi. When both devices are on Wi-Fi
  every byte crosses the air twice (up to the router and down again), so a PC
  on a network cable, or on the tablet's or phone's own hotspot, is about twice
  as fast.
- Over the internet (not the same network) files still go through the screen
  connection, more slowly, and only while the screen is shared.

## How it works

Files use a connection of their own, a *file link*, next to the one that carries
the screen (`crates/host/src/filelink.rs`, `FileLink.kt`). The tablet opens it
to the same port, with the same TLS certificate check, access token and
hardware-key signature; an unpaired device can't use it, not even to ask for
pairing. The tablet keeps a link open while its first screen is showing, so the
PC can send at any time. During a screen session the PC asks for one
(`OPEN_FILE_LINK`) when it has files; older apps that don't answer get them over
the screen connection as before.

A file is `FILE_OFFER`, `FILE_DATA` in 256 KB pieces, `FILE_END`; the receiver
answers `FILE_ACK` once the file is on disk, or with the reason it wasn't saved.
