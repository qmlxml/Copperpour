# DRC reports the findings a project excludes

Backlog item: "Other DRC checks set to 'ignore', or excluded items, give zeros that look checked",
the part about excluded items (the entry has since been split into two). The part about other ignored checks stays open in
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
  separate `drc_exclusions_comments` map gave an empty comment `""`, as does a key given without a
  comment. The first version of the parser stored `""` then; since fix pass 3 item 7 it stores no
  comment.
- **With the project at "ignore" for unconnected items**, the first run reports no unconnected
  items, excluded or not. So the second run's excluded unconnected items are not counted twice
  (except when the project file is saved during the run; fix pass 1 item 8).

Copperpour supports KiCad 10 only (README). The flags were measured on 10.0.8 only; other 10.x
releases are assumed to have them, because they are already in KiCad 8's documentation (read, not
measured). They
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
  - (Fix pass 1 made every response use one listing, `DrcReport::excluded_json`, which fix pass 2
    replaced by the bounded `DrcReport::excluded_summary`.)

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

(Both reasons were restated in review 3, below: an exclusion is not always a per-item review,
since KiCad can exclude every finding of a rule at once; and after fix pass 2 capped the listing,
"listing them" became "counting them and listing up to a limit". The exception for shorts was
added there too.)

The readiness fix text for waived unconnected items now says that excluded items do not change the
verdict and are listed. It used to say they were not reported yet. (Fix pass 3 item 6 rewrote it
again: it now says they are reported in `excluded_items`, where at most 20 are listed.)

Test: `an_excluded_error_is_listed_and_does_not_block`. It failed with the parser counting
excluded findings as open.

## Review 1 (implementation) and fix pass 1

The reviewer measured on kicad-cli 10.0.8 that the open counts with the three flags equal the
counts without flags, by (type, severity), on five demos: cm5_minima, ecc83, video, pic_programmer
and complex_hierarchy. cm5_minima's project carries 5 real exclusions, which are now reported.
`included_severities` in kicad-cli's report reads `["error","warning","exclusion"]` with the flags.
The comparison is saved as `scripts/measure_drc_exclusion_flags.py`, to run after a KiCad upgrade;
its first run gave equal counts on cm5_minima and ecc83, on a copy that, as review 2 item 3 found,
lacked the footprint library table and the sub-sheets.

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
     asserts an ownership status on every excluded item. ("The unavailable marking" above is the
     pass that marks ownership as unavailable when the board cannot be read.)
4. **The listings could not tell excluded unconnected items apart.**
   - Their description is always the same, and the readiness listing had no position or items.
   - Fixed: one listing, `DrcReport::excluded_json`, used by every response, gives rule, severity,
     description, comment, position and items. (Replaced in fix pass 2 by
     `DrcReport::excluded_summary`, which is bounded.)
5. **An exclusion without a comment was `""` in three responses and `null` in one.** Fixed:
   `null` in every tool response, through the shared listing. The report file kept `""` until fix
   pass 3 item 7.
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
11. **The excluded list has no `limit`.** (Superseded by fix pass 2 item 1, which bounds it.) It
    is documented as complete. Projects carry few
    exclusions, and a reader who cannot see all of them could not check the READY that rests on
    them.
12. **The design review gave only a count.** Fixed by the shared listing.
13. **The Implementation section said readiness gives a count.** Corrected.

## Review 2 (robustness) and fix pass 2

The reviewer measured on kicad-cli 10.0.8 with a copy of cm5_minima with every track and zone
removed: 499 unconnected items and 371 violations, with 499 exclusions added. kicad-cli excluded
487 of them (item 6), plus 2 of the project's own 5 exclusions, the courtyard errors: 489 excluded
findings in all. The tools were called
through the real MCP server.

Findings and fixes:
1. **The excluded list had no bound and could fill most of a response.**
   - Measured: each entry was 600 bytes with its items and ownership details. With 489 excluded
     findings, `excluded_items` was 293 KB in every tool.
   - `run_drc` with `limit: 1` returned 294 KB, and `run_design_review` returned 492 KB, estimated
     at about 120k tokens (bytes divided by four).
   - A client that cuts tool output at about 25,000 tokens would, by the same estimate, cut the
     responses past roughly 100 to 170 exclusions, and with them the verdict of the readiness check
     and the findings of the design review. Fix pass 1 item 11 had assumed projects carry few exclusions; a partly
     routed board or bulk-excluded silkscreen findings carry hundreds.
   - Decided by the author and an independent second opinion, which agreed on the same option and
     the same limit of 20. `excluded_items` is now an object (`DrcReport::excluded_summary`):
     - every excluded finding counted;
     - every waiver reason shown by group (rule, severity, comment), largest first (superseded by
       fix pass 3 item 2: one group per rule and severity, errors first, never cut);
     - up to a limit listed one by one, errors first, then by rule and position, with `shown` and
       `truncated`.
   - The limit is the call's `limit` for `run_drc`, 50 for `get_drc_violations`, and 20 (about
     12 KB) for the readiness check, the design review and the SES evidence. The report file
     written to `output` stays complete, and its path is given as `full_report`.
   - The second opinion added the order and the grouping. It also proposed putting the verdict
     before the lists, because JSON keys come out sorted. Not done: with the lists bounded the
     response is not cut, and keeping keys in insertion order would change every response in the
     workspace.
   - The groups are capped at 50, with `groups_truncated`, because exclusions that each have
     their own comment form one group each. (Superseded by fix pass 3 item 2, which removed the
     cap and `groups_truncated`.)
   - Test: `the_excluded_listing_is_bounded_and_counts_every_finding`, which failed with the
     limit removed.
2. **The measurement script treated a kicad-cli failure as a difference.**
   - It ignored kicad-cli's exit status, discarded its error output, and stopped at the first
     failing board.
   - Fixed: a board that cannot be measured is reported with kicad-cli's error output (without its
     debug lines), the remaining boards are still measured, and the exit status is 2.
3. **The script's copy did not reproduce the project's counts.** It copied neither the footprint
   library table nor the sub-sheets.
   - Fixed: it copies the whole project folder. cm5_minima now gives the project's 171 violations
     and 5 parity findings.
   - It also fails when kicad-cli's report does not list "exclusion" in `included_severities`, or
     when the project has exclusions but none came back excluded.
4. **When the second run failed, the first run's excluded unconnected items stayed at the copy's
   "error"**, beside a diagnostic saying connectivity was not checked. Fixed: they are dropped
   before the outcome is known, so a failed second run leaves no partial list.
5. **The comparison of the two runs ignored excluded findings.** Fixed: it counts excluded
   violations too, separately from open ones.
   - Excluded unconnected items differ by design. The copy has no schematic, so excluded parity
     findings are also left out.
   - Each excluded finding now records the category it came from (`excluded_from`, not
     serialised), in place of the rule name `unconnected_items`.
   - Test: `the_run_comparison_sees_excluded_violations`, which failed with excluded findings left
     out of the comparison.
6. **The exclusion key built in the live test matched 487 of 499 items on cm5_minima.** The cause
   was not established. Production code builds no keys. The test comment says the key is checked
   only on ecc83's items. The migration note says that an entry's `pos` is its first item's
   position, not the one in the exclusion's key, so entries are matched to exclusions by UUID.
7. **A board with only excluded findings now reads the board file once more, for the ownership
   pass.** This is
   intended, by fix pass 1 item 3; it is one read per call.
8. **An `"excluded"` value that is not a boolean leaves the finding open.** The parser accepts
   only the boolean true, which errs toward counting the finding; the code comment says so. The
   script now tests `is True`, as the parser does.

## Review 3 (intent and liveness) and fix pass 3

The reviewer called the server through MCP, on a copy of cm5_minima prepared to have no open
errors and 59 excluded findings, 56 of them errors: the project's own 5, plus 54 text-size errors
excluded one by one with their own comments.

1. **READY rested on excluded errors that appeared nowhere in the response.**
   - Measured: READY with "0 issues found". 36 excluded errors were in no listed item; 6 were in
     neither items nor groups, because the groups were cut at 50. No field counted excluded
     errors.
   - So the recorded reason for the decision ("each one is listed") stopped being true at fix
     pass 2, which nobody went back to check.
   - Decided by the author and an independent second opinion, which agreed: keep the verdict, and
     make every excluded error announced and reachable. Making the verdict depend on the listing
     limit was rejected, because a display constant would then flip READY on an unchanged board.
   - Fixed:
     - the `summary` sentence counts the excluded findings and their errors, and names `run_drc`
       with a sufficient `limit` when some are not listed;
     - `excluded_items` gains `errors`;
     - the tool description says excluded findings do not change the verdict.
   - Test: `many_excluded_errors_are_counted_in_the_summary` (25 excluded errors). It failed with
     the sentence removed.
   - The reasons are restated:
     - KiCad can exclude every finding of a rule at once, so an exclusion is not always a review of
       one item. It still ranks below a project-wide "ignore", because it is keyed to the
       finding's items, so later findings stay open.
     - Nothing excluded is hidden: everything is counted, every rule and severity is grouped, and
       `run_drc` lists all of them.
2. **Grouping by comment did not keep the groups bounded.**
   - With one comment per exclusion, as the fix text recommends, there is one group per finding.
   - Groups were sorted by count, not with errors first, and items were sorted by rule name, so
     one rule could take every listed place.
   - Fixed:
     - groups are one per rule and severity, errors first, with `commented` and
       `distinct_comments`, and are never cut (KiCad's rule set bounds them);
     - items are chosen round by round, so within the limit each group has one listed before any
       has two. The limit is not stretched: past 20 groups, the findings of the later groups are
       counted in `groups`, but none of them is in `items`.
   - Comment text now appears only on listed items. This narrows the earlier second opinion's
     point that a visible comment is part of "not hidden"; `run_drc` shows every comment.
   - Test: `the_excluded_listing_is_bounded_and_counts_every_finding`, rewritten. It failed with
     the round-by-round choice removed.
3. **`get_drc_violations` wrote the complete report but returned `full_report: null`.** Fixed.
4. **The tool descriptions did not mention exclusions.** `validate_for_manufacturing`'s
   description is fixed (item 1). `run_drc`'s `limit` and `severity` say how they apply to
   `excluded_items`.
5. **A stale exclusion is reported nowhere** (measured). Recorded in `docs/BACKLOG.md`.
6. **The fix text for waived unconnected items could not be followed while the check is at
   "ignore"**, since KiCad's DRC dialog then shows no items. Fixed: it says to set the severity to
   warning or error first, then run DRC and exclude each item.
7. **The report file wrote `""` for an exclusion without a comment.** Fixed: the parser stores no
   comment, and marks a finding excluded by kicad-cli's `excluded` flag, not by the comment. The
   report file still does not carry the category; it can be read from the rule name.
8. **An excluded short gave READY.**
   - Decided by the author and an independent second opinion, which agreed: an excluded
     `shorting_items` finding gives NEEDS REVIEW, with an issue naming the net tie footprint as the
     way to make an intended short.
   - The criterion is the kind of finding, not whether an alternative exists. A short builds a
     different circuit from the schematic, and no fabricator checks net identity. Clearance,
     drill, courtyard and silkscreen are tolerances the designer may judge per item, and the
     fabricator checks them again.
   - Parity findings that change which pins connect may belong with shorts; that is to be decided
     deliberately, not added here.
   - Test: `an_excluded_short_needs_review`. It failed with the issue removed.
   - As required for a test asserting that no corrective action is taken, the READY test's
     comment now states when not blocking would be wrong: for a short, or for an exclusion that is
     not shown.

Found outside the step and recorded in the backlog: open warning-level design-rule violations give
READY with no issue, while warning-level unconnected items give NEEDS REVIEW.

## As shipped, against the backlog item

Planned (backlog closing condition): the response gives the count of excluded items. Shipped:
- excluded findings, from every category, are reported apart from the open ones, which keep their
  counts;
- counts in total and of errors, groups by rule and severity, and up to a limit listed with their
  comments, items and ownership details;
- named in the readiness summary sentence;
- the complete list in the report file and in `run_drc` with a large enough `limit`;
- an excluded short gives NEEDS REVIEW;
- a script to re-check the kicad-cli flags after an upgrade.

Not shipped, recorded in `docs/BACKLOG.md`:
- other checks set to "ignore";
- confirming exclusions through `included_severities`;
- stale exclusions;
- warning-level design-rule violations at READY.

Commits:
- `391c71ec`: implementation;
- `fdfc83b5`: review 1;
- `45994055`: review 2;
- `196b215a`: review 3;
- this record.

## Documentation review

An independent reviewer checked the documents against the code at `aeb5e4b7`. No number or
attribution was wrong, and no product names appear. The tool-directory rows, the contract entry,
the script and the code comments were accurate apart from a few phrases.

Corrected:
- **Superseded statements, now marked.** The old listing function, the groups keyed by comment and
  their cap, `""` against `null`, the comment as the marker of an excluded finding, and the
  earlier fix text.
- **Claims that said more than was measured.** The flags are measured on 10.0.8 only. The first run
  of the script was on an incomplete copy. The token figures are estimates. The 489 excluded
  findings are now explained as 487 matched keys plus 2 of the project's own exclusions.
- **Compressed phrases**, rewritten, and the reference to a rule kept outside the repository
  replaced by the rule's content.
- **The backlog.** The stale cross-reference, and `excluded_items.count` in place of an "empty
  list".
- **`tool-directory.md`.** It says the items are chosen at least one per rule and severity.
- **The contract.** It says the comparison covers design-rule violations, open and excluded.
- **The migration note.** It names both tools that write the report file, and says the comment key
  is absent when there is no comment.
- **Code.**
  - The `exclusion_comment` and `comparable_findings` comments are corrected.
  - `get_drc_violations`' `severity` description says it applies to open findings.
  - The excluded-short fix text says the shorts are listed up to the limit.

Gate after fix pass 3 (`logs/gate-drc-excluded.summary`): 3,879 passed, 0 failed, 121 ignored,
`home-untouched` PASS.

## Later change

The next step (`2026-11-22-02-DRC_ignored_checks.md`) changed three things recorded here:
- Its fix pass 1 extended the shorts exception to excluded findings of all the checks that find
  connections differing from the schematic: `shorting_items`, `net_conflict`, `missing_footprint`,
  `extra_footprint` and `duplicate_footprints`. Its review 3 added `tracks_crossing`. This was the
  deliberate addition the second opinion had advised in review 3 of this step.
- The excluded-short fix text was replaced by per-check fix texts.
- "Other checks set to 'ignore'", listed above as not shipped, was shipped by that step. Its
  review 3 also revised the reason given here for leaving clearance out ("tolerances the
  fabricator checks again"): an ignored clearance check now gives NEEDS REVIEW, because a
  clearance at distance 0 is copper of two nets touching.
