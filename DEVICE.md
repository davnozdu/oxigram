# XREAL One Pro build (device)

This fork carries one thing on top of upstream Oxigram: a backend for the XREAL
One Pro glasses, where there is no display server, no GPU and no fontconfig. The
upstream desktop build is untouched and still builds as before.

Everything of ours is either a **new file** or a **small marked hunk** in an
upstream file, so moving to the next upstream release is a rebase, not a rewrite.

## What is ours

| Path | What |
|---|---|
| `native/src/device/` | the platform: Slint software renderer → RGB565, frame file, input FIFO, layout modes |
| `helper/` | `xreal-fb`, the C program that owns the vendor display stack and blits frames into the OSD video layer |
| `device/telegram/` | the package: `app.conf`, `start.sh`, `play.sh`, `fonts/` |
| `tools/zig-cc`, `tools/rustlld`, `tools/build-device.sh`, `tools/deploy.sh` | aarch64 cross build and upload |
| `tools/sync-upstream.sh` | rebase onto a new upstream tag |
| `.github/workflows/device.yml` | CI build (GitHub, not a laptop) |

Marked hunks in upstream files, all of them `#[cfg(feature = "device")]` or
`#[cfg(feature = "desktop")]` and all prefixed with an `XREAL:` comment:

* `native/Cargo.toml` — features; winit, GTK, ALSA and the tray become the
  `desktop` feature (on by default), so a device build links none of them;
* `native/src/main.rs` — `mod tray`/`mod device` gating, the backend choice and
  the tray/autostart block;
* `native/src/single.rs`, `files.rs`, `sending.rs` — the two `with_winit_window`
  calls and the tray call;
* `native/src/audio.rs` — `worker_main` returns "no audio output" instead of
  opening ALSA.

## Why 2x

The panel is 1920x1080 per eye and fills the field of view, so a glyph that the
layout asks for at 15 px is unreadable and its thin strokes fringe into colour.
Scaling a finished 1x picture up would only blur it, so the *layout* runs at
Slint scale factor 2: everything is rasterised at 30 px and the buffer is
already 2x. `XREAL_TG_MODE` then decides how much of the panel that 2x picture
covers:

| Mode | Logical | Physical | Placement on 1920x1080 |
|---|---|---|---|
| `full` | 960x540 | 1920x1080 | whole panel, list + chat |
| `medium` (default) | 560x420 | 1120x840 | centred, one pane, hint bar at the bottom |
| `compact` | 480x360 | 960x720 | the same, smaller |
| `glasses` | 800x480 | 1600x960 | the same, most of the panel |
| `column` | 720x540 | 1440x1080 | centred, 240 px black margins |
| `small` | 640x405 | 1280x810 | centred, out of the way |

The size is picked in the side menu ("Размер окна": compact, medium, glasses),
applied at once and kept in the settings as `deviceWindow`; the message field
shows only while it holds something, since the shared keyboard sends by itself; `XREAL_TG_MODE`
forces one. The panel is about 34 pixels per degree, so the default is some 33
degrees wide: a line is read without looking at the edges of the lenses.

Text size inside the mode is upstream's own "Размер текста" setting
(`scale()` in `settings.rs`) multiplied by `XREAL_TG_TEXT` (default 1.25): the
2x layout gives 30 px glyphs, the boost takes them to ~37 px, which is the size
that reads without the colour fringing thin strokes get on this panel. Both are
runtime knobs, so nothing has to be rebuilt to change them.

`column` and `small` also switch the interface to one pane at a time: the chat
list gives way to the open chat and the chat header grows a back arrow
(`narrow` in `app.slint`), because 340 px of list out of 720 px leaves too
little room for text.

## Build

```sh
tools/build-device.sh          # client + helper
tools/build-device.sh client   # only the Rust binary
```

The binary is static musl (the glasses run glibc 2.25, upstream wants 2.31+).
`ring` and bundled SQLite are C, so `zig cc` is the compiler; `tools/zig-cc` and
`tools/zig-link` rewrite the three flags zig spells differently. On a laptop a
cold build takes minutes, which is why CI does it — see the `device` workflow and
its `oxigram-native-aarch64-musl` artifact.

## Frames and input

The Rust process renders into an RGB565 buffer and writes it to
`/tmp/xreal-tg.fb` (header: magic, sequence, size, stride, origin; a frame is
published with an even sequence, so the reader never shows a torn image).
The header also names the rows that changed, and only those are written, copied
and flushed (the helper keeps what each of its buffers still lacks). The client
is built with `opt-level=3`, not upstream's `s`: the CPU draws every pixel.
`helper/xreal-fb` maps that file and blits the rows into the OSD layer at the
origin the header gives — that is the only process that touches
`libdisplayservice`, and it runs a plain `dlopen`, so the Rust side stays a
static binary.

Input comes back the same way: `helper/xreal-fb` writes one command per line into
`/tmp/xreal-tg.keys` (`nav up`, `nav ok_long`, `key`, `click x y`, ...);
`device/input.rs` and `device/nav.rs` act on them.

## Buttons and the remote

| Temples | Remote | Command | Does |
|---|---|---|---|
| + / - (hold repeats) | up / down | `up` `down` | list; reads a post by 70 % of a screen, then the next post |
| | left / right | `left` `right` | side menu / next unread channel; previous / next picture |
| X | OK | `ok` | open; photo full screen; video to the player |
| X held 0.55 s | OK held | `ok_long` | menu of the chat or message |
| ALT | Back | `back` | one level up; twice in the list quits |
| ALT held 0.65 s | Back held | `next` | next unread channel; in the list, next folder |
| ALT twice | Menu | `menu` | side menu |

`xreal_rc_glass` sends left/right as they are only while
`/tmp/xreal_kbd.active` exists, so the helper keeps that file while it has the
screen. The bridge also sends the four button codes twice (event0 and UDP): the
helper ignores the UDP copy when it has event0 open.

The hint bar at the bottom always names what the buttons do now
(`nav::update_hint`).

## Video

A video is not downloaded first: `device/stream.rs` serves it on
`127.0.0.1` with HTTP Range, and the helper gives up the screen and runs
`play.sh` -> `xreal_miniplay --hwdecode URL`. The player keeps its own buttons:
ALT is pause, ALT held leaves it, and the same post is on screen again.

## The keyboard

`helper/third_party/xreal-kbd` is compiled into the helper. The client asks for it
with a `keyboard TITLE` line on `/tmp/xreal-fb.ctl` and reads the answer from
`/tmp/xreal-tg.kb` (`device/keyboard.rs`); it is typed into the field as key
events.

## start.sh

It must **not** detach: the launcher gives up the display only while it waits for
the program it started. It stops both processes when either ends. The helper
leaves with `_exit`: the vendor display library hangs in its exit destructor.

* Language: `XREAL_TG_LANG` (default `ru_RU.UTF-8`).
* Time zone: a POSIX rule in `/usrdata/opt/var/timezone`, default Central Europe
  (there is no zoneinfo on the glasses).
* `XREAL_FB_KEYLOG=1` logs the buttons to `/tmp/xreal-fb.log`;
  `XREAL_TG_NOREAD=1` never marks anything read (tests).

## Updating to a new upstream release

```sh
tools/sync-upstream.sh              # list tags newer than the base we sit on
tools/sync-upstream.sh v0.5.0       # fetch, rebase our commits onto that tag
```

The rebase touches only the hunks listed above. Then `tools/build-device.sh` (or
the CI) and, on the glasses, replace the two binaries. `git format-patch
v0.4.0..device -o patches/` exports the same thing as files, for applying
elsewhere.

## Install on the glasses

```text
/usrdata/opt/packages/telegram/
├── oxigram-native     # this build
├── xreal-fb           # helper
├── start.sh, play.sh  # what the menu runs; the player with its libraries
├── app.conf           # for the launcher's scan_apps.sh
├── fonts/             # DejaVu Sans (symbols), Twemoji (emoji); licences inside
└── home/              # the account: session and cache, never overwrite
```

`OXIGRAM_HOME=/usrdata/opt/packages/telegram/home` keeps the session and SQLite
cache on the flash; point `XREAL_TG_FB`/`XREAL_TG_IN` at `/tmp` (defaults) so
nothing writes to eMMC per frame.
