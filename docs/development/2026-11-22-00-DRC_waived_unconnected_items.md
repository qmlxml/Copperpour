# DRC: unconnected items the project waives are counted and shown

Backlog item (SES import and DRC), from review 3 of
`docs/development/2026-11-21-05-DRC_ignored_unconnected_check.md`: "A project's DRC waivers should
be shown, not hidden or blocking". Measured there on kicad-cli 10.0.8, the same board with
deliberately unrouted nets was:
- NOT READY for as long as the project set unconnected items to "ignore";
- READY with no issue at "warning";
- READY with nothing reported when the items were in `drc_exclusions`.

The author and an independent second opinion agreed on the approach: count the waived items with a
second DRC run with the check at "error", and show them as a waiver to review.

## Implementation

- **The second run.** In `cli::run_drc_with`, when a read of the project file before or after the
  run says "ignore", and kicad-cli reported no unconnected items, `forced_unconnected_items` runs a
  second DRC.
  - It runs on a private copy of the board, beside a copy of the project file with only that
    severity set to "error".
  - Only the unconnected list is taken from that run. Connectivity comes from the board file
    alone, so the copy's count is the project's. The second opinion's concern about copies does
    not apply, because the copy differs from the project in one value.
- **How the items are reported.** As warnings, with `unconnected_items_waiver` saying the project
  waives them and where the count comes from.
- **A failed second run.** The category stays unchecked (`null`, with the diagnostic). It never
  becomes a zero.
- **Readiness.** `validate_for_manufacturing` raises a warning-level issue for unconnected items
  that are not errors, whether waived or at "warning", so the verdict is NEEDS REVIEW. This is the
  first producer of that verdict.
- **The responses.** `run_drc`, `get_drc_violations` and the SES import's evidence carry
  `unconnected_items_waiver`.
- **Not changed.** Items in the project's `drc_exclusions` are still not reported; they remain in
  the backlog entry on other ignored checks and exclusions. Other ignored rules are not raised by
  the second run.
- **Documentation.**
  - The migration note `docs/api-migrations/drc-ignored-unconnected-check.md` is rewritten for the
    final behaviour, which supersedes the unchecked-only version of the previous step.
  - The tool-directory rows are updated.

Tests:
- `a_severity_changed_during_the_run_still_gets_the_real_count` (was
  `a_severity_changed_during_the_run_is_still_unchecked`). It uses a fake kicad-cli that, like the
  real one, reports the unconnected item unless the project beside its input says "ignore"
  (`test_support::severity_aware_drc_cli`), with a control.
- `a_failed_second_run_leaves_the_category_unchecked`.
- `waived_unconnected_items_give_needs_review_with_the_count` (manufacturing): NEEDS REVIEW at
  "ignore" and at "warning", and NOT READY at "error".
- `a_waived_connectivity_check_reports_the_real_count` (SES import; was
  `an_ignored_connectivity_check_is_not_evidence_of_routing`).
- The ignored live test `live_waived_unconnected_items_are_counted`, on the ecc83 demo board with
  every track removed, on kicad-cli 10.0.8. At "ignore" the count equals kicad-cli's count at
  "error" (14), all as warnings, and nothing is written beside the board. With the second run's
  severity left at "ignore", it failed (0 against 14).
- The existing `an_ignored_unconnected_check_is_reported_as_unchecked` (`drc.rs`) now covers the
  failed second run, since its fake kicad-cli cannot answer it; its comment says so.
