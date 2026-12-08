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
| `device/telegram/` | `app.conf` and `start.sh` for the launcher's menu |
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
| `column` (default) | 720x540 | 1440x1080 | centred, 240 px black margins |
| `small` | 640x405 | 1280x810 | centred, out of the way |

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
`helper/xreal-fb` maps that file and blits the rows into the OSD layer at the
origin the header gives — that is the only process that touches
`libdisplayservice`, and it runs a plain `dlopen`, so the Rust side stays a
static binary.

Input comes back the same way: `helper/xreal-fb` writes one command per line into
`/tmp/xreal-tg.keys` (`key`, `enter`, `scroll dx dy`, `click x y`, …) and
`device/input.rs` turns those into Slint events. Gestures are not implemented
yet; the FIFO already speaks in logical coordinates, which is what a swipe will
need.

## The keyboard

There is none on the glasses, but the launcher has one: it draws it with the
temple buttons and offers it to any process through a file,

```text
/usrdata/opt/var/kb.req      "TITLE|initial|/usrdata/.../answer"
```

Two things had to be arranged for the client to use it:

* the launcher only serves that file from its own event loop, and it blocks in
  `launch_app` waiting for the process it started — so `start.sh` detaches and
  exits at once, and the two processes keep running behind it;
* the keyboard is drawn on the same OSD layers the helper owns, so the helper
  accepts `pause`/`resume`/`quit` on `/tmp/xreal-fb.ctl` and the client pauses it
  while the keyboard is up (`device/keyboard.rs`).

Every field that takes focus calls `DeviceKeyboard.want()` (a global in
`app.slint`); the answer is typed back into that field as key events, which is
exactly what a physical keyboard would produce. The launcher caps the answer at
95 characters (`out[96]` in `main.c`), so long messages need more than one go.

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
├── app.conf           # name=Telegram, args=..., for the launcher's scan_apps.sh
└── fonts/             # nothing: the fonts are inside the binary
```

`OXIGRAM_HOME=/usrdata/opt/packages/telegram/home` keeps the session and SQLite
cache on the flash; point `XREAL_TG_FB`/`XREAL_TG_IN` at `/tmp` (defaults) so
nothing writes to eMMC per frame.
