#!/usr/bin/env python3
"""Cross-builds helper/xreal-fb for the XREAL One Pro (aarch64, glibc 2.25).

zig ships glibc headers and stub libraries for a pinned version, so asking for
`aarch64-linux-gnu.2.17` produces a binary that runs on the device's 2.25 without
the hand-made stub libraries the C portal builds use.

Three pieces go in: our frame blitter, the OSD/keys layer the glasses need for
any drawing at all (`osd/`, taken from xreal-plex where the vendor ABI was first
worked out) and the shared keyboard (`third_party/xreal-kbd`, a submodule — one
keyboard for the launcher, the player, the file manager and this client).
"""
import shutil
import subprocess
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parent
OUT = ROOT.parent / "dist" / "xreal-fb"
GLIBC = "2.17"

SOURCES = [
    ROOT / "xreal-fb.c",
    ROOT / "osd" / "osd.c",
    ROOT / "osd" / "keys.c",
    ROOT / "third_party" / "xreal-kbd" / "kbd.c",
]

INCLUDES = [ROOT, ROOT / "osd", ROOT / "third_party" / "xreal-kbd"]


def main() -> int:
    zig = shutil.which("zig")
    if zig is None:
        print("zig is not installed", file=sys.stderr)
        return 1
    for source in SOURCES:
        if not source.is_file():
            print(f"missing {source} — is the xreal-kbd submodule checked out?", file=sys.stderr)
            return 1
    OUT.parent.mkdir(parents=True, exist_ok=True)
    cmd = [
        zig, "cc",
        "-target", f"aarch64-linux-gnu.{GLIBC}",
        "-O2", "-std=gnu17",
        "-mcpu=cortex_a53",
        "-fno-stack-protector",
        "-Wall", "-Wextra",
        *[f"-I{path}" for path in INCLUDES],
        *[str(source) for source in SOURCES],
        "-o", str(OUT),
        "-ldl", "-lm", "-lpthread",
    ]
    print(" ".join(cmd))
    subprocess.run(cmd, check=True)
    print(f"{OUT}  {OUT.stat().st_size} bytes")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
