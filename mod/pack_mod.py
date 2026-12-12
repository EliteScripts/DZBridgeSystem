#!/usr/bin/env python3
"""Packs the @DZBridgeSystem mod with the addresses `[client] ips`, the name
`[cluster] hostname` and the description `[cluster] description` from the Pi's config.

Usage: pack_mod.py <config.toml> <mod_source_folder> <file.pbo>
The sources stay intact (config.cpp keeps `ips[] = {};`, `name = "";` and
`description = "";`): temporary copy, the list, name and description are written into it, then mod/pbo_pack.py packs the copy.
"""
import re
import shutil
import subprocess
import sys
import tempfile
import tomllib
from pathlib import Path

PLACEHOLDER = "    ips[] = {};"
NAME_PLACEHOLDER = '    name = "";'
DESC_PLACEHOLDER = '    description = "";'
HOST = re.compile(r"^[A-Za-z0-9.-]{1,253}$")  # same rule as config.rs and the mod


def main() -> int:
    if len(sys.argv) != 4:
        print(__doc__, file=sys.stderr)
        return 2
    cfg, src, out = Path(sys.argv[1]), Path(sys.argv[2]).resolve(), Path(sys.argv[3]).resolve()
    with cfg.open("rb") as f:
        conf = tomllib.load(f)
    ips = conf.get("client", {}).get("ips", [])
    name = conf.get("cluster", {}).get("hostname", "")
    desc = conf.get("cluster", {}).get("description", "")
    if not isinstance(ips, list) or not all(isinstance(h, str) and HOST.match(h) for h in ips):
        print("[client] ips: list of IPs or host names, without port", file=sys.stderr)
        return 1
    # Same rules as config.rs: no quote, semicolon or control character.
    for key, val, most in (("hostname", name, 100), ("description", desc, 500)):
        if not isinstance(val, str) or len(val) > most or (val and not val.strip()) \
                or any(c in '";' or ord(c) < 32 or ord(c) == 127 for c in val):
            print(f"[cluster] {key}: 1 to {most} characters, no quote, semicolon or line break", file=sys.stderr)
            return 1
    text = (src / "config.cpp").read_text(encoding="utf-8")
    for ph in (PLACEHOLDER, NAME_PLACEHOLDER, DESC_PLACEHOLDER):
        if text.count(ph) != 1:
            print(f"config.cpp : il faut exactement une ligne {ph.strip()!r}", file=sys.stderr)
            return 1
    text = text.replace(NAME_PLACEHOLDER, f'    name = "{name}";').replace(DESC_PLACEHOLDER, f'    description = "{desc}";')
    listed = ", ".join(f'"{h}"' for h in ips)
    with tempfile.TemporaryDirectory(prefix="dzbs-pack-") as tmp:
        copy = Path(tmp) / src.name
        shutil.copytree(src, copy)
        (copy / "config.cpp").write_text(text.replace(PLACEHOLDER, f"    ips[] = {{{listed}}};"), encoding="utf-8")
        packer = Path(__file__).resolve().parent / "pbo_pack.py"
        r = subprocess.run([sys.executable, "-I", str(packer), str(copy), src.name, str(out)])
        if r.returncode != 0:
            return r.returncode
    print(f"{out} : {len(ips)} adresse(s) inscrite(s), nom {name!r}")
    return 0


if __name__ == "__main__":
    sys.exit(main())
