#!/usr/bin/env python3
"""Packs a mod folder into a DayZ .pbo (uncompressed, deterministic).

Usage: pbo_pack.py <source_folder> <prefix> <file.pbo>
Only takes .c, .cpp, .layout, .edds and .csv files (the mod's sources), sorted, zero timestamp: two
packs of the same sources give the same bytes. Atomic write.
"""
import hashlib
import os
import struct
import sys
from pathlib import Path

VERS = 0x56657273
EXTS = (".c", ".cpp", ".layout", ".edds", ".csv")


def cstr(s: str) -> bytes:
    b = s.encode("ascii")  # chemins PBO : ASCII uniquement
    if b"\0" in b:
        raise ValueError(f"nom invalide : {s!r}")
    return b + b"\0"


def main() -> int:
    if len(sys.argv) != 4:
        print(__doc__, file=sys.stderr)
        return 2
    src, prefix, out = Path(sys.argv[1]).resolve(), sys.argv[2], Path(sys.argv[3])
    if not (src / "config.cpp").is_file():
        print(f"config.cpp absent de {src}", file=sys.stderr)
        return 1
    files = sorted(p for p in src.rglob("*") if p.is_file() and not p.is_symlink() and p.suffix.lower() in EXTS)
    head = bytearray(cstr("") + struct.pack("<5I", VERS, 0, 0, 0, 0))
    head += cstr("prefix") + cstr(prefix) + cstr("")
    datas = []
    for p in files:
        data = p.read_bytes()
        name = "\\".join(p.relative_to(src).parts)
        head += cstr(name) + struct.pack("<5I", 0, len(data), 0, 0, len(data))
        datas.append(data)
    head += cstr("") + struct.pack("<5I", 0, 0, 0, 0, 0)
    body = bytes(head) + b"".join(datas)
    body += b"\0" + hashlib.sha1(body).digest()
    out.parent.mkdir(parents=True, exist_ok=True)
    tmp = out.with_name(out.name + ".tmp")
    with open(tmp, "wb") as f:
        f.write(body)
        f.flush()
        os.fsync(f.fileno())
    os.replace(tmp, out)
    print(f"{out} : {len(files)} fichiers, {len(body)} octets")
    return 0


if __name__ == "__main__":
    sys.exit(main())
