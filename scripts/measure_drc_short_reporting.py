"""Measure which DRC check reports a short, and which "ignore" settings hide it.

Copperpour's readiness check gives NEEDS REVIEW when a check that can report a
short is set to "ignore" (`CIRCUIT_CHECKS`, `IGNORED_CIRCUIT_CHECKS` and
`SHORT_CHECKS` in crates/copperpour-core/src/tools/cli.rs). Those lists are
right only while they name every check through which kicad-cli reports a
short. Review 3 of docs/development/2026-11-22-02-DRC_ignored_checks.md
measured on kicad-cli 10.0.8 that the check depends on the shape of the
short; this script covers the first two shapes:
- a track joining a track of another net: `tracks_crossing` only;
- a track over a zone of another net: `clearance` (actual 0) and
  `tracks_crossing`;
- a track over a pad of another net: `shorting_items` (not built here).
Run this after a KiCad upgrade to see whether that still holds.

    uv run --no-project scripts/measure_drc_short_reporting.py ECC83_DEMO_FOLDER

ECC83_DEMO_FOLDER is KiCad's `demos/ecc83` folder; it is copied, never changed.
For each shape and each set of ignored checks, one added B.Cu track makes the
short; the script prints the findings whose rule can report a short. A line
reading "NOTHING REPORTED" is a setting that hides the short. kicad-cli gets a
scratch XDG_CONFIG_HOME. Exit status 2 when kicad-cli fails on any variant.
"""

import json
import os
import shutil
import subprocess
import sys
import tempfile

BOARD = "ecc83-pp.kicad_pcb"
PROJECT = "ecc83-pp.kicad_pro"
# Coordinates and nets from review 3; KiCad gives a track the net of what it
# touches when it loads the board, so these were chosen to join two nets.
SHAPES = {
    "track joining a track of another net": ((137.16, 117.7925), (135.509, 119.38), 4),
    "track over a zone of another net": ((139.573, 99.695), (132.08, 114.4224), 2),
}
IGNORED = [
    [],
    ["shorting_items"],
    ["tracks_crossing"],
    ["clearance"],
    ["shorting_items", "clearance"],
    ["shorting_items", "clearance", "tracks_crossing"],
]
SHORT_RULES = ("shorting_items", "tracks_crossing", "clearance")


def variant(source, folder, shape, ignored):
    shutil.copytree(source, folder)
    (start, end, net) = shape
    board = os.path.join(folder, BOARD)
    with open(board) as f:
        text = f.read()
    segment = (
        f"\t(segment\n\t\t(start {start[0]} {start[1]})\n\t\t(end {end[0]} {end[1]})\n"
        f"\t\t(width 0.8)\n\t\t(layer \"B.Cu\")\n\t\t(net {net})\n"
        "\t\t(uuid \"00000000-0000-4000-8000-000000000001\")\n\t)\n"
    )
    at = text.index("\t(segment")
    with open(board, "w") as f:
        f.write(text[:at] + segment + text[at:])
    project = os.path.join(folder, PROJECT)
    with open(project) as f:
        data = json.load(f)
    severities = data["board"]["design_settings"]["rule_severities"]
    for key in ignored:
        severities[key] = "ignore"
    with open(project, "w") as f:
        json.dump(data, f, indent=2)
    return board


def main():
    if len(sys.argv) != 2 or not os.path.isfile(os.path.join(sys.argv[1], BOARD)):
        print(__doc__)
        return 2
    status = 0
    with tempfile.TemporaryDirectory(prefix="drc-short-") as tmp:
        env = dict(os.environ, XDG_CONFIG_HOME=os.path.join(tmp, "config"))
        for name, shape in SHAPES.items():
            print(name)
            for n, ignored in enumerate(IGNORED):
                folder = os.path.join(tmp, f"{len(name)}-{n}")
                board = variant(sys.argv[1], folder, shape, ignored)
                out = os.path.join(folder, "drc.json")
                done = subprocess.run(
                    ["kicad-cli", "pcb", "drc", "--format", "json", "--output", out, board],
                    capture_output=True, text=True, env=env, check=False,
                )
                if done.returncode != 0 or not os.path.isfile(out):
                    print(f"  ignore {ignored or 'none'}: NOT MEASURED (kicad-cli exit {done.returncode})")
                    status = 2
                    continue
                with open(out) as f:
                    report = json.load(f)
                found = sorted(
                    f"{v['type']} ({v['description'][:60]})"
                    for v in report.get("violations", [])
                    if v.get("type") in SHORT_RULES
                )
                print(f"  ignore {ignored or 'none'}: " + ("; ".join(found) or "NOTHING REPORTED"))
    return status


if __name__ == "__main__":
    sys.exit(main())
