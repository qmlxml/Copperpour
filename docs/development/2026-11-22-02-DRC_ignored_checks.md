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
  project file, is the complete source. (KiCad's defaults ignore five checks, not two: cm5_minima's
  project names the other three itself; review 2.)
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

## Review 1 (implementation) and fix pass 1

The reviewer measured on kicad-cli 10.0.8:
- **The keys are right.** With all 58 severities set to "ignore", `ignored_checks` listed 58 keys,
  including the five in `CIRCUIT_CHECKS`.
- **A short is still reported with `shorting_items` ignored.** A track joining two nets gave
  `shorting_items` plus two `tracks_crossing`. With `shorting_items` ignored, it showed as a
  `clearance` error (actual 0), so leaving `tracks_crossing` out of the set hides no short.
- **The report file round trip** keeps the list.

Findings and fixes:
1. **A real net conflict at warning severity gave READY, while ignoring the check gave NEEDS
   REVIEW.**
   - KiCad's default severity for `net_conflict` is "warning" (measured), and readiness raised
     issues only for errors. So ignoring the check ranked stricter than having a real conflict.
     The new fix text, "set each to warning or error", could lead to READY over a conflict.
   - An excluded `net_conflict` or `missing_footprint` raised no issue either, because the
     preceding step had kept its exclusion exception to `shorting_items`. Its second opinion had
     advised adding further checks deliberately.
   - Fixed by applying the criterion this step decided to every way of not blocking on these
     findings. Each gives NEEDS REVIEW with an issue counting the findings by rule:
     - a finding at warning severity;
     - an excluded finding (this replaces the shorts-only issue);
     - the check set to "ignore".
   - Errors still give NOT READY. The fix text says "error", and names the net tie footprint for
     an intended short.
   - Test: `every_circuit_finding_that_does_not_block_needs_review` loops over every entry of
     `CIRCUIT_CHECKS`, both at warning and excluded, so a misspelt key fails it (review 1 item 6).
     It failed with the warning-severity issue removed.
2. **A report without `ignored_checks` gave READY, even for a project that ignores shorts.**
   - Fixed: the runner fills the list from the project file's "ignore" settings
     (`cli::project_ignored_checks`). No project file gives an empty list, since KiCad's defaults
     ignore only two checks, neither of which changes the circuit. (Wrong: they ignore five, and
     fix pass 2 adds them to the fallback list.)
   - When the file cannot be read, the list stays `None`, and readiness gives NEEDS REVIEW saying
     the skipped checks are not known.
   - Test: `unknown_ignored_checks_need_review`, with an unreadable and with a readable project
     file. It failed with the fallback removed.
3. **`ignored_checks` still names `unconnected_items` after a second run counted them.**
   - This is the first run's list, which is the project's real setting, and it is kept.
   - The field comment, the response comments and the migration note now say so.
4. **New comments had been inserted between an existing comment and its field.** Moved.
5. **Malformed entries are dropped.** The field comment says so; the list is kicad-cli's own
   format.
6. **The tests covered one of the five keys.** Fixed by the loop in item 1.

Readiness at the end of this pass, for findings of the five checks:

| Finding | Verdict |
|---|---|
| Open, at error | NOT READY |
| Open, at warning | NEEDS REVIEW |
| Excluded | NEEDS REVIEW |
| Check set to "ignore" | NEEDS REVIEW |
| Skipped checks not known | NEEDS REVIEW |

## Review 2 (robustness) and fix pass 2

The reviewer measured on kicad-cli 10.0.8. None of the findings changes a verdict for a real
project: the fallback is never reached on 10.0.8, which always writes the list.

1. **The summary sentence contradicted the verdict.**
   - It said excluded findings "do not change the verdict" beside a NEEDS REVIEW caused by an
     excluded circuit finding.
   - Fixed: the sentence gives the number of excluded circuit findings, taken from the groups,
     which are never cut, and says those do change the verdict. The comments that said "only
     shorts" are corrected.
   - The loop test asserts the sentence for every excluded circuit finding. It failed with the
     exception removed from the sentence.
2. **The fallback did not apply severities as kicad-cli does.**
   - Measured: one non-string value in `rule_severities` makes kicad-cli apply the file's values
     only to the checks before that key in its own order, and give the rest their defaults.
   - The fallback could therefore name checks that had run, so it could only over-report.
   - Fixed: a non-string value makes the list unknown (`None`), and readiness then says so.
3. **KiCad's defaults ignore five checks, not two.**
   - Measured with `rule_severities` empty, absent, or not an object: `missing_courtyard`,
     `track_not_centered_on_via`, `tuning_profile_track_geometries`, `footprint_filters_mismatch`
     and `footprint_type_mismatch`.
   - Fixed: the fallback adds the defaults the project file sets nothing for
     (`KICAD_DEFAULT_IGNORES`), and the documents are corrected. None of the five is a circuit
     check.
   - Test: `the_project_file_fallback_matches_kicad_defaults_or_says_unknown`. It failed with the
     non-string check removed.
4. **The design review and the SES evidence do not use the new rules.**
   - An ignored circuit check gives LOOKS GOOD in the design review, while readiness gives NEEDS
     REVIEW for the same board.
   - Left for review 3, which asks whether the intent is right for those tools.
5. **Size and repeats.**
   - Fixed: repeated keys are listed once.
   - The fallback list is capped at 200 entries (KiCad 10.0.8 has 58 checks). Beyond the cap it is
     unknown.
6. **A report list whose entries all lacked a key read as "nothing skipped".** Fixed: a list with
   any entry without a string key is replaced by the fallback.
7. **The fallback reads the project file once, after the run.** Recorded in its comment as a
   known limit; it is not reached on 10.0.8.
