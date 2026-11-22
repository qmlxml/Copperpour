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

Each board's whole project folder is copied into a temporary folder, so the
footprint library table, sub-sheets and rules file are there as in the project,
and kicad-cli gets a scratch XDG_CONFIG_HOME, so nothing is written beside the
board and its settings are not written into the user's KiCad configuration.

Exit status: 0 when every board matches; 1 when a category differs, when the
report does not list "exclusion" in `included_severities`, or when the project
has `drc_exclusions` but kicad-cli reported none excluded (a kicad-cli that
accepts the flag and reports nothing); 2 when a board could not be measured
(kicad-cli failed or wrote no report; its stderr is printed). Every board is
measured even if an earlier one fails.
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


class NotMeasured(Exception):
    pass


def run(board, extra, out, env):
    done = subprocess.run(
        ["kicad-cli", "pcb", "drc", "--output", out, "--format", "json",
         "--schematic-parity", *extra, board],
        capture_output=True, text=True, env=env, check=False,
    )
    if done.returncode not in (0, 5) or not os.path.isfile(out):
        raise NotMeasured(
            f"kicad-cli exit {done.returncode}, report {'present' if os.path.isfile(out) else 'missing'}: "
            # kicad-cli prints many "Debug:" lines about image handlers.
            + "\n".join(line for line in done.stderr.splitlines() if "Debug:" not in line)[:2000]
        )
    with open(out) as f:
        return json.load(f)


def counts(findings, excluded):
    """Counts by (type, severity) of the findings that are, or are not, excluded."""
    return collections.Counter(
        (v.get("type"), v.get("severity"))
        for v in findings
        if (v.get("excluded") is True) == excluded
    )


def project_exclusions(project):
    try:
        with open(project) as f:
            data = json.load(f)
        return len(data["board"]["design_settings"].get("drc_exclusions", []))
    except (OSError, ValueError, KeyError, TypeError):
        return 0


def measure(board):
    """0 when the board matches, 1 when it does not, 2 when it could not be measured."""
    status = 0
    if not os.path.isfile(board):
        print(f"{board}: NOT MEASURED: no such board file")
        return 2
    with tempfile.TemporaryDirectory(prefix="drc-flags-") as tmp:
        folder = os.path.dirname(os.path.abspath(board))
        project_copy = os.path.join(tmp, "project")
        env = dict(os.environ, XDG_CONFIG_HOME=os.path.join(tmp, "config"))
        copy = os.path.join(project_copy, os.path.basename(board))
        try:
            try:
                shutil.copytree(folder, project_copy, symlinks=True)
            except OSError as error:
                raise NotMeasured(f"cannot copy the project folder: {error}") from error
            plain = run(copy, [], os.path.join(tmp, "plain.json"), env)
            flagged = run(copy, FLAGS, os.path.join(tmp, "flagged.json"), env)
        except NotMeasured as error:
            print(f"{board}: NOT MEASURED: {error}")
            return 2
        included = flagged.get("included_severities")
        print(f"{board}: included_severities {included}")
        if not isinstance(included, list) or "exclusion" not in included:
            print("  FAIL: the report does not include excluded findings")
            status = 1
        total_excluded = 0
        for cat in CATEGORIES:
            if cat not in flagged:
                print(f"  {cat}: not reported (check did not run)")
                continue
            before = counts(plain.get(cat, []), False)
            open_now = counts(flagged.get(cat, []), False)
            excluded = sum(counts(flagged.get(cat, []), True).values())
            total_excluded += excluded
            same = before == open_now
            if not same:
                status = 1
            print(f"  {cat}: without flags {sum(before.values())}, open "
                  f"{sum(open_now.values())}, excluded {excluded}, equal {same}")
        listed = project_exclusions(os.path.splitext(copy)[0] + ".kicad_pro")
        print(f"  drc_exclusions in the project: {listed}")
        if listed and not total_excluded:
            print("  FAIL: the project excludes findings but none came back excluded")
            status = 1
    return status


def main():
    if len(sys.argv) < 2:
        print(__doc__)
        return 2
    # A list, so every board is measured before the worst status is taken.
    return max([measure(board) for board in sys.argv[1:]])


if __name__ == "__main__":
    sys.exit(main())
