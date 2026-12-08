#!/usr/bin/env python3
"""Cross-builds helper/xreal-fb for the XREAL One Pro (aarch64, glibc 2.25).

zig ships glibc headers and stub libraries for a pinned version, so asking for
`aarch64-linux-gnu.2.17` produces a binary that runs on the device's 2.25 without
the hand-made stub libraries the C portal builds use.
"""
import shutil
import subprocess
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parent
OUT = ROOT.parent / "dist" / "xreal-fb"
GLIBC = "2.17"


def main() -> int:
    zig = shutil.which("zig")
    if zig is None:
        print("zig is not installed", file=sys.stderr)
        return 1
    OUT.parent.mkdir(parents=True, exist_ok=True)
    cmd = [
        zig, "cc",
        "-target", f"aarch64-linux-gnu.{GLIBC}",
        "-O2", "-std=gnu17",
        "-mcpu=cortex_a53",
        "-fno-stack-protector",
        "-Wall", "-Wextra",
        str(ROOT / "xreal-fb.c"),
        "-o", str(OUT),
        "-ldl", "-lm",
    ]
    print(" ".join(cmd))
    subprocess.run(cmd, check=True)
    print(f"{OUT}  {OUT.stat().st_size} bytes")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
