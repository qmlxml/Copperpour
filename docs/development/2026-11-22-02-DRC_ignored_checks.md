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
  `extra_footprint`, `duplicate_footprints`. Its tool description says so. (Six after review 3,
  which added `tracks_crossing` and the ignored `clearance` check.)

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
  silkscreen) are repeated by the fabricator's own checks. (Revised in review 3: an ignored
  clearance check gives NEEDS REVIEW, because a clearance at distance 0 is copper of two nets
  touching, which the fabricator does not check; and courtyards are not in fabrication data.) Library and footprint-filter checks do
  not change the circuit.

Options considered:
- **Show only, never change the verdict.** Rejected. An excluded short gives NEEDS REVIEW (step
  `2026-11-22-01`). Under this option, ignoring the whole short check would give a better verdict
  (READY) than waiving one short finding (NEEDS REVIEW). The decision of that step was the
  opposite: a project-wide "ignore" must never give a better verdict than a per-finding
  exclusion.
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
- **The clearance checks.** Tolerances the fabricator checks again. (Revised in review 3 for an
  ignored `clearance` check.)

The issue gives no count of findings. Counting them would need a second DRC run with the ignored
checks set back to error, on a copy that includes the schematic; the private copy used for
unconnected items has no schematic.

## Review 1 (implementation) and fix pass 1

The reviewer measured on kicad-cli 10.0.8:
- **The keys are right.** With all 58 severities set to "ignore", `ignored_checks` listed 58 keys,
  including the five then in `CIRCUIT_CHECKS` (six after review 3).
- **A short is still reported with `shorting_items` ignored.** A track joining two nets gave
  `shorting_items` plus two `tracks_crossing`. With `shorting_items` ignored, it showed as a
  `clearance` error (actual 0), so leaving `tracks_crossing` out of the set hides no short.
  (Wrong, as review 3 measured: that track also crossed a zone and a pad. A track joining a track
  of another net is reported only as `tracks_crossing`, which is now in the set.)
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
     an intended short. (Superseded in review 3 by per-check fix texts. The ignored case says
     "set each to warning or error" again, which is right since fix pass 1: a finding at warning
     now gives NEEDS REVIEW, so "warning" no longer leads to READY.)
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
6. **The tests covered one of the five keys** (six after review 3). Fixed by the loop in item 1.

Readiness at the end of this pass, for findings of the five checks (six after review 3):

| Finding | Verdict |
|---|---|
| Open, at error | NOT READY |
| Open, at warning | NEEDS REVIEW |
| Excluded | NEEDS REVIEW |
| Check set to "ignore" | NEEDS REVIEW |
| Skipped checks not known | NEEDS REVIEW |

## Review 2 (robustness) and fix pass 2

The reviewer measured on kicad-cli 10.0.8. Apart from item 4, none of the findings changes a
verdict for a real project: the fallback is not reached on 10.0.8, which wrote the list in every
run measured. Item 4, the design review giving LOOKS GOOD where readiness gives NEEDS REVIEW, does
change a verdict; it was fixed in review 3.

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

## Review 3 (intent and liveness) and fix pass 3

The reviewer measured on kicad-cli 10.0.8 with a track added to ecc83 that joins two nets. The
measurement is saved as `scripts/measure_drc_short_reporting.py`; its first run reproduced the
first two rows below, the shapes it builds. The pad row is the reviewer's measurement of review 1.

| Shape of the short | Reported as | Hidden when these are ignored |
|---|---|---|
| A track joining a track of another net | `tracks_crossing` only | `tracks_crossing`; or `shorting_items` and `clearance` together |
| A track over a zone of another net | `clearance` ("actual 0.0000 mm") and `tracks_crossing` | `shorting_items` and `clearance` together |
| A track over a pad of another net | `shorting_items` | not measured |

Decided by the author and an independent second opinion, which agreed on all four points:
1. **`tracks_crossing` joins the circuit checks.**
   - With only `tracks_crossing` ignored, a short was reported nowhere, and readiness gave READY.
   - Review 1's record that leaving it out "hides no short" was measured on a track that also
     crossed a zone and a pad. It is marked as wrong above.
2. **An ignored `clearance` gives NEEDS REVIEW, in the ignored case only.**
   - A clearance finding at distance 0 is copper of two nets touching, which a fabricator working
     from Gerbers, with no net information, does not check. The step's reason for leaving
     clearance out, "tolerances the fabricator checks again", does not hold for that case.
   - In the measured zone short, `tracks_crossing` is reported too, so ignoring `clearance` alone
     does not hide it; a short reported only through `clearance` has not been measured. The reason
     for the issue is the distance-0 case above, not a measured hidden short. (An earlier version
     of this record and of the code comments said "reported only as clearance", which was wrong;
     the documentation review corrected it.)
   - None of the KiCad demo projects checked (ecc83, cm5_minima) ignores clearance, so the
     verdict is not expected to become routine; this is a judgement, not a survey.
   - Open or excluded clearance findings are mostly real tolerances. Telling the distance-0 ones
     apart needs KiCad's description text, so that is recorded in the backlog.
   - `copper_edge_clearance` stays out, because the board edge is not a net. `hole_clearance`
     stays out until it is measured, which is also recorded in the backlog.
3. **The design review and the SES evidence follow the same rules.**
   - The circuit issues are built in one place, `DrcReport::circuit_issues` in `cli.rs`. Readiness
     reports them as warning issues; the design review reports them as warning findings, giving
     NEEDS ATTENTION where it gave LOOKS GOOD. The tool described as the one to call for "is my
     board ready?" no longer disagrees with readiness.
   - The SES evidence gives `short_checks_skipped`. `routing_clean` and `import_clean` are false
     when a check that reports shorts (`SHORT_CHECKS`: `shorting_items`, `tracks_crossing`,
     `clearance`) was skipped, or when the skipped checks are not known. With `tracks_crossing`
     ignored, an imported route that shorted two nets had been called clean.
4. **An excluded `net_conflict` for a pin without a pad stays at NEEDS REVIEW.**
   - The schematic promises a connection the board does not make. The finding is reported and
     does not block, and the way out is to edit the library part.
   - The fix text is now per check (`circuit_exit`): a pin without a pad is told to make the pins
     and pads agree, not to use a net tie. An ignored check keeps the "set it to warning or error"
     text, the only case where that is the way out.
   - The per-error fix text says that waiving a circuit finding still gives NEEDS REVIEW.

Other findings:
5. **Tests that assert no action is taken must say why not acting is correct, and in which state
   it would be wrong.**
   - The READY test for an excluded error used a clearance error, which can be a short. It now
     uses a text-size error, and names clearance at distance 0 as a state in which not blocking
     would be wrong.
   - The ignored-tolerance test defined its wrong state by membership of the set. It now states
     the property: a check through which a short or a missing part is reported.
6. **Readability**, measured on cm5_minima: three issues, one sentence on exclusions, seven
   ignored checks listed. The repeated fix text is gone with the per-check texts.
7. **Documents.** The migration notes, the tool-directory rows, the backlog and the tool
   description give the final set and the SES change.

Tests, each of which failed with its fix switched off:
- `circuit_issues_name_checks_that_can_hide_a_short` (shared issues, ignored clearance, per-check
  exit);
- `an_ignored_check_that_can_hide_a_short_needs_attention` (design review, through the handler);
- `routing_is_not_clean_when_a_check_that_reports_shorts_was_skipped` (SES evidence);
- the readiness test for ignored checks, which now also covers `clearance`.

Switching the design review fix off by a scripted text replacement did not apply at first, because
rustfmt had rewrapped the line the replacement searched for. It was redone by line number, and the
test then failed as it should. The design review test asserts the circuit finding, and that the
ignored `tracks_crossing` case has exactly one more warning than the ignored `missing_courtyard`
case. It cannot assert NEEDS ATTENTION itself: its fixture's review is INCOMPLETE for reasons
unrelated to DRC, which a verdict assertion added in the documentation review showed.

## As shipped, against the backlog item

Planned (closing condition): the response lists the checks the project ignores. Shipped:
- `ignored_checks` in every DRC response, from kicad-cli's own list, with a project-file fallback
  that says when the list is not known;
- six circuit checks, plus ignored clearance, giving NEEDS REVIEW in readiness and NEEDS ATTENTION
  in the design review wherever they do not block;
- `routing_clean` and `import_clean` false when a check that reports shorts was skipped, or the
  skipped checks are not known;
- per-check fix texts;
- a script to measure short reporting after a KiCad upgrade.

Not shipped, recorded in `docs/BACKLOG.md`:
- clearance findings at distance 0;
- `hole_clearance`;
- stale exclusions;
- warning-level design-rule violations at READY.

Commits:
- `62bf99bb`: implementation;
- `c7d299b3`: review 1;
- `707c7d8b`: review 2;
- this commit: review 3 and this record.

## Documentation review

An independent reviewer checked the documents against the code at `26e3f2e0`. It re-ran
`scripts/measure_drc_short_reporting.py` on kicad-cli 10.0.8, and both shapes came out as in the
review 3 table. The set contents, the numbers and the test names were accurate.

Corrected:
- **"Reported only as `clearance`".** This was written in the code comments, a test comment, the
  backlog, the migration note, the tool description and the script. In the measured zone short,
  `tracks_crossing` is reported too, and both disappear only with `shorting_items` and
  `clearance` ignored together. The texts now say what was measured, and give the reason for the
  ignored-clearance issue: a clearance at distance 0 is copper of two nets touching. The backlog
  entry no longer says such findings "therefore give READY".
- **The script docstring.** It named the wrong file for the check lists, and listed a pad shape
  the script does not build.
- **The SES descriptions.** `routing_clean` in the `specctra_drc_evidence` comment and the
  tool-directory row, and `import_clean` in the `apply_specctra_ses` description, now include the
  condition on the checks that report shorts; a null `short_checks_skipped` is explained.
  `check_specctra_candidate`'s description refers to `apply_specctra_ses`' and needed no change.
- **Superseded statements, now marked:**
  - the five-check lists;
  - clearance as a tolerance;
  - the fix-text sentence of fix pass 1;
  - review 2's "none changes a verdict";
  - the six-check count in a test comment;
  - the backlog entry on warnings;
  - the earlier step's "Later change".
- **The migration note.**
  - The fallback adds only the defaults the file sets nothing for.
  - `null` is given in four cases.
  - The ignored-check issue has one fix text.
  - The design review gives NEEDS ATTENTION when the skipped checks are not known.
- **Code comments and descriptions.**
  - "Open below error" replaces "at warning".
  - NEEDS ATTENTION is named for the design review.
  - The readiness description gives its exclusion exception where it first mentions exclusions,
    and mentions the unknown case. So does the tool-directory row.
- **The design review test** now asserts the warning count that gives NEEDS ATTENTION; the
  verdict itself is INCOMPLETE for this fixture, for reasons unrelated to DRC.
- **Compressed phrases rewritten:**
  - the verdict ranking;
  - "gated on";
  - the count that would need a schematic;
  - the scripted control;
  - the reference to a rule kept outside the repository.

Gate after fix pass 3 (`logs/gate-drc-ignored.summary`): 3,887 passed, 0 failed, 121 ignored,
`home-untouched` PASS.
