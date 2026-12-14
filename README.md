# foobar 2001 — a Music Odyssey

A native Linux audio player with a foobar2000-style layout, written in Rust.

![foobar 2001 playing an album, with the album list, cover art and playlist](docs/screenshot.png)

## No Wine required

foobar 2001 is **not** foobar2000 running under Wine, and it doesn't wrap, bundle or
depend on Wine in any way. It's a separate player written from scratch in Rust that
runs natively on Linux (X11 and Wayland) and talks to your desktop directly: native
audio output, native drag & drop, your system font and theme, and media keys through MPRIS.

No Wine, no snap, no runtime downloads: one self-contained AppImage.

> foobar 2001 is an independent project. It is not affiliated with or endorsed by
> foobar2000 or its author; the layout is simply a tribute to that player's classic look.

## Features
- Playlist tabs with the classic columns (Artist / album, #, Title, Duration; optional Codec, Bitrate, Date, Genre), sorting, multi-select, search
- Album List (library tree by artist → album) with filter; sends to "Library Selection" like foobar
- Album art panel (embedded art, or cover/folder/front.jpg next to the files)
- Gapless playback; plays each file at its native sample rate (no resampling)
- ReplayGain (track / album) with preamp
- Playback orders: Default, Repeat (playlist), Repeat (track), Random, Shuffle (tracks)
- Spectrum analyser, seekbar, dB volume, status bar with codec/bitrate/rate/channels
- Formats: FLAC, MP1/MP2/MP3, AAC/M4A, ALAC, Ogg Vorbis, WAV, AIFF, CAF, MKA/WebM,
  tracker modules, MIDI, SPC and RSN; M3U/M3U8 playlists
- Drag & drop files and folders onto the window (X11 and Wayland), or open from the command line / file manager
- Visualizer panel (View → Visualizer panel): Spectrum, Oscilloscope or Peak meter.
  Double-click it (or the toolbar spectrum, or press F11) for a full-screen visualizer with now-playing info;
  `M` switches mode, double-click or Esc exits. `--visualizer` starts straight into it.
- **MPRIS**: media keys, the desktop's media widget / lock screen, and `playerctl` control playback
  (play/pause, next/previous, seek, volume, repeat/shuffle, open file); shows title, artist and cover art
- Light / dark / follow-system theme, interface zoom, uses your desktop's UI font
- **Desktop shortcut**: offered on first start, also *File → Create desktop shortcut*,
  or `foobar2001-*.AppImage --install-desktop` (`--install-menu`, `--uninstall-desktop`)
- Application icon is installed for the desktop menu and taskbar when the desktop entry is installed.

## Audio formats

Regular audio decoding uses Symphonia. Tracker modules use the native OpenMPT library
and include MOD, XM, S3M, IT, MPTM, MTM, 669, AMF, AMS, DBM, DMF, DSM, FAR, GDM,
MED, OKT, PTM, STM, ULT and UMX.

MIDI (`.mid` and `.midi`) is synthesized in process with RustySynth. It needs an SF2
SoundFont at `~/.local/share/foobar2001/soundfont.sf2`, or at the path set by
`FOOBAR2001_SOUNDFONT`. SPC files use the in-process SNES audio core. RSN soundtrack
archives are read with libarchive and added to playlists as their individual SPC tracks.

## Build
```
cargo build --release          # binary: target/release/foobar2001
./build-appimage.sh            # AppImage (needs linuxdeploy)
```
For maximum distro compatibility install `zig` and `cargo install cargo-zigbuild`;
the script then links against glibc 2.28 automatically.

## Data
- Settings: `~/.config/foobar2001/settings.json`
- Playlists & library cache: `~/.local/share/foobar2001/`
- `FOOBAR2001_DEBUG=1` prints audio engine transitions to stderr.

## Credits
Mabec

## License
MIT — see [LICENSE](LICENSE).

## Radio

The Radio tab browses Radio Browser by country, supports typing to find a country,
and saves favorite stations with the star button. The country picker calls Great
Britain the United Kingdom and finds it when you type England. Station lists are checked by
opening and decoding their streams; unchecked or unavailable stations stay hidden
by default. Use **Show unavailable** to reveal them and **Refresh checks** to retry.
Direct MP3 and AAC streams use the normal audio output and visualizer. Directory
and stream requests require curl on PATH and an internet connection.

## Song identification

The **Identify** button first checks for a song title supplied by a radio station.
Otherwise, it fingerprints twelve seconds of the audio and sends the fingerprint
to Shazam's unofficial recognition endpoint. It requires an internet connection
and uses the MIT-licensed ShazamIO core algorithm in `src/fingerprinting`. No API
key or paid account is required. The
recognition endpoint is an external service and may change or become unavailable.

## Not yet

Opus and APE/WavPack decoding, tag editing, single-instance "enqueue" from the file
manager, DSP/equalizer, converter.
