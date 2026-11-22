# DRC names the checks a project sets to "ignore"

Backlog item: "Other DRC checks set to 'ignore' give zeros that look checked" (review 1 of
`2026-11-21-05`).

## Before this step

kicad-cli reports no findings for a check whose severity is "ignore". Measured on kicad-cli 10.0.8
in review 1 of `2026-11-21-05`:
- with every parity check set to "ignore", `schematic_parity` read 0 for ecc83 (6 before);
- with `lib_footprint_issues` ignored, violations dropped from 17 to 2.

Nothing in Copperpour's responses said so. Unconnected items at "ignore" were handled by the waiver
step (`2026-11-22-00`).

## Measured on kicad-cli 10.0.8

- **The report lists what it skipped.** kicad-cli's JSON report has `ignored_checks`, a list of
  `{key, description}`.
- **cm5_minima.** It lists seven: the five the project sets to "ignore" (`missing_courtyard`,
  `pth_inside_courtyard`, `npth_inside_courtyard`, `footprint_filters_mismatch`,
  `footprint_type_mismatch`), and two that KiCad ignores by default and the project file does not
  name (`track_not_centered_on_via`, `tuning_profile_track_geometries`). So the report, not the
  project file, is the complete source.
- **ecc83 with every parity check and `unconnected_items` set to "ignore".** The list names all
  of them, `unconnected_items` included, and `schematic_parity` reads 0.

## Implementation

- **`cli::parse_drc_report`** reads `ignored_checks` into `DrcReport::ignored_checks`
  (`IgnoredCheck {key, description}`). It is `None` when the report has no such key, so a missing
  list is not shown as an empty one.
- **Every DRC response gives `ignored_checks`:** `run_drc`, `get_drc_violations`, the readiness
  check's and the design review's DRC summaries, and the SES evidence.
- **`validate_for_manufacturing`** gives NEEDS REVIEW, with one issue naming them, when an ignored
  check is in `CIRCUIT_CHECKS`: `shorting_items`, `net_conflict`, `missing_footprint`,
  `extra_footprint`, `duplicate_footprints`. Its tool description says so.

Tests:
- `ignored_checks_are_kept_from_the_report` (parser).
- `an_ignored_circuit_check_needs_review_and_others_are_shown` (readiness). It failed with the
  issue removed.
- `live_waived_unconnected_items_are_counted` now also asserts that the real report lists
  `track_not_centered_on_via`.

## Verdict policy

Decided by the author and an independent second opinion, which agreed, including on the set of
checks:
- **Every ignored check is shown.**
- **An ignored check whose findings would mean the board builds a different circuit from the
  schematic gives NEEDS REVIEW.** No fabricator checks net identity.
- **Other ignored checks do not change the verdict.** Tolerance checks (clearances, courtyards,
  silkscreen) are repeated by the fabricator's own checks. Library and footprint-filter checks do
  not change the circuit.

Options considered:
- **Show only, never change the verdict.** Rejected. An excluded short gives NEEDS REVIEW (step
  `2026-11-22-01`), so an ignored short check giving READY would rank the project-wide waiver below
  the per-finding one. The decided ranking is the reverse.
- **Any ignored check the project sets gives NEEDS REVIEW.** Rejected: ordinary projects ignore a
  few tolerance checks, so NEEDS REVIEW would become routine. cm5_minima's ignored checks are all
  tolerance or library checks.
- **When every parity check is ignored, report `schematic_parity` as unchecked.** Rejected. An
  unchecked category means the check could not run, and it gives NOT READY, a block whose only
  exit is re-enabling the check. Ignoring a check is the designer's decision, which by the
  unconnected-items precedent is NEEDS REVIEW. The option would also miss a single ignored
  `net_conflict`.

Left out of the set:
- **`footprint_symbol_mismatch`.** A package difference: pads take their nets from the netlist by
  pad number, so a wrong net shows as `net_conflict`, and a wrong package fails at assembly.
- **The clearance checks.** Tolerances the fabricator checks again.

The issue gives no count of findings: the private copy used for unconnected items has no
schematic, so counting the parity findings would need a copy of the whole project.
