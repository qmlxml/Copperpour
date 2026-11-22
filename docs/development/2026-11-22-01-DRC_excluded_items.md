# DRC reports the findings a project excludes

Backlog item: "Other DRC checks set to 'ignore', or excluded items, give zeros that look checked",
the part about excluded items. The part about other ignored checks stays open in
`docs/BACKLOG.md`.

## Before this step

KiCad's DRC exclusions waive single findings. In the DRC dialog the user excludes one finding,
optionally with a comment, and KiCad stores it in the project file under
`board.design_settings.drc_exclusions`. kicad-cli leaves excluded findings out of its report
unless it is asked for them. So an excluded error vanished from every Copperpour response, and
`validate_for_manufacturing` could give READY with nothing reported. Since the waiver step
(`2026-11-22-00`) this was the only waiver of unconnected items that did so, and the readiness
fix text recommends exclusions as the way to record a reviewed connection.

## Measured on kicad-cli 10.0.8

The board is the ecc83 demo with every track removed, which gives 14 unconnected items and 17
violations. Three unconnected items were excluded in the project file.

| Flags passed | Unconnected items reported | Of which excluded | Violations |
|---|---|---|---|
| none | 11 | 0 | 17 |
| `--severity-exclusions` | 3 | 3 | 0 |
| `--severity-error --severity-warning --severity-exclusions` | 14 | 3 | 17 |
| `--severity-all` | 14 | 3 | 17 |

- **The excluded findings.** Each carries `"excluded": true` and a `comment` key. Its severity is
  its rule's severity ("error" here).
- **The comment.** KiCad's own form `[key, comment]` in `drc_exclusions` gives the comment text. A
  separate `drc_exclusions_comments` map gave an empty comment, so a plain key string has no
  comment, and the parser uses "" when none is given.
- **With the project at "ignore" for unconnected items**, the first run reports no unconnected
  items, excluded or not. So the second run's excluded unconnected items are not counted twice.

Copperpour supports KiCad 10 only (README), and every KiCad 10 kicad-cli has these flags
(measured on 10.0.8; the flags are in KiCad 8's documentation, which is read, not measured). They
are therefore passed unconditionally.

## Implementation

- **`cli::drc_args`** passes `--severity-error --severity-warning --severity-exclusions`. The
  first two keep what kicad-cli reported without flags; the third adds the excluded findings.
- **`cli::parse_drc_report`** moves every finding marked `"excluded": true`, from any category,
  into `DrcReport::excluded`, with the comment in `DrcViolation::exclusion_comment`. So the
  existing lists and counts hold only open findings, as KiCad's DRC dialog shows them, and do not
  change for callers.
- **The second run.** When the project sets unconnected items to "ignore", the second run's
  excluded unconnected items are added to `excluded`.
- **Responses.**
  - `run_drc`, `get_drc_violations` and the report file list the excluded findings with rule,
    severity, description, comment and position.
  - The readiness check lists them, and the design review gives a count.
  - The SES import's DRC evidence lists rule, severity and comment.
  - (Fix pass 1 made every response use one listing, `DrcReport::excluded_json`.)

Tests:
- `excluded_findings_are_split_out_with_their_comment` (unit). It failed with the parser
  never setting the comment.
- `live_waived_unconnected_items_are_counted` gains a case: three of the stripped board's items
  excluded with a comment give three excluded findings with that comment, and three fewer open
  ones. It failed with `--severity-exclusions` removed from `drc_args`.

## Verdict policy

Decided by the author and an independent second opinion, which agreed: **excluded findings never
change the verdict, and the readiness response lists each one**, with rule, severity, description
and comment (`null` when there is none). Excluded unconnected items are treated like any other
excluded finding.

Options considered:
- **A, the decision.** The verdict is unchanged, and the excluded findings are shown.
- **B.** Exclusions without a comment give NEEDS REVIEW. Rejected: KiCad does not ask for a
  comment, and any one-letter comment defeats the rule.
- **C.** Any exclusion gives NEEDS REVIEW. Rejected: it leaves no way to reach READY.

Why A:
- A project-wide "ignore" gives NEEDS REVIEW because it waives findings that no one reviewed one
  by one. An exclusion is that per-item review, so a stricter verdict for it would rank the two
  waivers the wrong way round.
- The rule that READY must not rest on findings hidden from the reader is met by listing them. The
  listing was the second opinion's addition: a count alone is close to hidden.

The readiness fix text for waived unconnected items now says that excluded items do not change the
verdict and are listed. It used to say they were not reported yet.

Test: `an_excluded_error_is_listed_and_does_not_block`. It failed with the parser counting
excluded findings as open.

## Review 1 (implementation) and fix pass 1

The reviewer measured on kicad-cli 10.0.8 that the open counts with the three flags equal the
counts without flags, by (type, severity), on five demos: cm5_minima, ecc83, video, pic_programmer
and complex_hierarchy. cm5_minima's project carries 5 real exclusions, which are now reported.
`included_severities` in kicad-cli's report reads `["error","warning","exclusion"]` with the flags.
The comparison is saved as `scripts/measure_drc_exclusion_flags.py`, to run after a KiCad upgrade;
its first run gave equal counts on cm5_minima and ecc83.

Findings and fixes:
1. **The unit test checked only `--severity-exclusions`.**
   - With that flag alone, kicad-cli reports only the excluded findings (measured), so every
     board would look clean, and only an ignored live test would notice.
   - Fixed: the test checks all three flags and says why.
2. **The readiness test accepted NEEDS REVIEW**, so it did not hold the decision. Fixed: it
   asserts READY.
3. **Excluded findings got no ownership details.**
   - `DrcReport::all_mut`, which the ownership pass and the unavailable marking walk, left out
     `excluded`.
   - The check that skips the board read when no finding has items looked at open findings only.
   - Fixed: both include excluded findings; `all()`, used for counts, still does not. The live test
     asserts an ownership status on every excluded item.
4. **The listings could not tell excluded unconnected items apart.**
   - Their description is always the same, and the readiness listing had no position or items.
   - Fixed: one listing, `DrcReport::excluded_json`, used by every response, gives rule, severity,
     description, comment, position and items.
5. **An exclusion without a comment was `""` in three responses and `null` in one.** Fixed:
   `null` everywhere, in the shared listing.
6. **The migration note named the wrong keys for the report file, and did not name
   `excluded_unconnected_items`.** Fixed, in the note and in `tool-directory.md`.
7. **The second run's excluded items had no test.** Added
   `excluded_items_at_ignore_are_listed_once`. It failed with the filter to unconnected items
   removed (the clearance finding was listed twice), and failed again with fix 8 removed.
8. **Excluded unconnected items could be counted twice.**
   - This happened when the project was saved at "ignore" during the run, so that kicad-cli
     applied "error" and every item was excluded: both runs listed them.
   - Fixed: the second run's list replaces the first run's excluded unconnected items.
9. **Excluded unconnected items from the second run kept the copy's "error".** Fixed: they get
   "warning", as the open ones from that run do.
10. **An empty excluded list is not confirmed by kicad-cli's `included_severities`.** Not changed.
    - An unknown flag makes kicad-cli fail outright, so the only remaining case is a release that
      accepts the flag and reports nothing.
    - Copperpour supports KiCad 10, and the saved script checks that after an upgrade.
    - Recorded in `docs/BACKLOG.md`.
11. **The excluded list has no `limit`.** It is documented as complete. Projects carry few
    exclusions, and a reader who cannot see all of them could not check the READY that rests on
    them.
12. **The design review gave only a count.** Fixed by the shared listing.
13. **The Implementation section said readiness gives a count.** Corrected.
