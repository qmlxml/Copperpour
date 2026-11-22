"""Check that Copperpour's DRC severity flags leave the open counts unchanged.

Copperpour passes `--severity-error --severity-warning --severity-exclusions` to
`kicad-cli pcb drc` so that findings excluded in the project come back marked
`"excluded": true` (docs/development/2026-11-22-01-DRC_excluded_items.md). The
parser keeps them out of the open lists, which is correct only while the open
findings with these flags equal the findings kicad-cli reports with no flags.
Run this after a KiCad upgrade: it runs both forms on a copy of each board given
and prints, per category, the count without flags, the open and excluded counts
with them, and whether the open findings match by (type, severity).

    uv run --no-project scripts/measure_drc_exclusion_flags.py BOARD.kicad_pcb [...]

Each board is copied with its project file into a temporary folder, and
kicad-cli gets a scratch XDG_CONFIG_HOME, so nothing is written beside the
board or into the user's KiCad settings. Exit status 1 when any category
differs.
"""

import collections
import json
import os
import shutil
import subprocess
import sys
import tempfile

FLAGS = ["--severity-error", "--severity-warning", "--severity-exclusions"]
CATEGORIES = ("violations", "unconnected_items", "schematic_parity")


def run(board, extra, out, env):
    subprocess.run(
        ["kicad-cli", "pcb", "drc", "--output", out, "--format", "json",
         "--schematic-parity", *extra, board],
        capture_output=True, text=True, env=env, check=False,
    )
    with open(out) as f:
        return json.load(f)


def counts(report, excluded):
    return collections.Counter(
        (v.get("type"), v.get("severity"))
        for cat in [report]
        for v in cat
        if bool(v.get("excluded")) == excluded
    )


def measure(board):
    differs = False
    with tempfile.TemporaryDirectory(prefix="drc-flags-") as tmp:
        stem = os.path.splitext(os.path.basename(board))[0]
        folder = os.path.dirname(os.path.abspath(board))
        for ext in (".kicad_pcb", ".kicad_pro", ".kicad_dru", ".kicad_sch"):
            source = os.path.join(folder, stem + ext)
            if os.path.isfile(source):
                shutil.copy(source, tmp)
        env = dict(os.environ, XDG_CONFIG_HOME=os.path.join(tmp, "config"))
        copy = os.path.join(tmp, stem + ".kicad_pcb")
        plain = run(copy, [], os.path.join(tmp, "plain.json"), env)
        flagged = run(copy, FLAGS, os.path.join(tmp, "flagged.json"), env)
        print(f"{board}: included_severities {flagged.get('included_severities')}")
        for cat in CATEGORIES:
            before = counts(plain.get(cat, []), False)
            open_now = counts(flagged.get(cat, []), False)
            excluded = sum(counts(flagged.get(cat, []), True).values())
            same = before == open_now
            differs |= not same
            print(f"  {cat}: without flags {sum(before.values())}, open "
                  f"{sum(open_now.values())}, excluded {excluded}, equal {same}")
    return differs


def main():
    if len(sys.argv) < 2:
        print(__doc__)
        return 2
    return 1 if any([measure(board) for board in sys.argv[1:]]) else 0


if __name__ == "__main__":
    sys.exit(main())
