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

## Review 1 (implementation) and fix pass 1

The reviewer compared the unconnected count of the project at "error" with the forced copy's on
kicad-cli 10.0.8:
- ecc83, routed and with its tracks removed;
- video and tiny_tapeout with their tracks removed, the second with net ties;
- royalblue54L_feather with its tracks removed and net ties, with and without refill;
- openair-max, with net ties;
- vme-wren, which has a `.kicad_dru`.

All counts matched. Re-serialising the project file changed nothing kicad-cli reads.

Findings and fixes:
1. **With zones refilled, a custom rules file changes the count, and it was not copied
   (medium-high, measured).** A zone-connection rule in `.kicad_dru` (pads not connected to zones)
   gave 6 unconnected items on the project with `--refill-zones`, and 0 on the copy.
   - Exposed: `run_drc` and `get_drc_violations` with `refill_zones` and without the live sync.
     The readiness check, the design review and the SES import pass no refill.
   - Fixed: the board's `.kicad_dru` is copied beside the private copy, when it is a regular file
     of at most 16 MB. The code comment and this log no longer say the copy differs from the
     project in one value only.
   - Tests:
     - `the_second_run_gets_the_refill_flag_and_the_rules_file`;
     - a second case in the live test: the routed ecc83 board with that rule, refilled. It failed
       without the rules copy (0 against 6).
2. **The SES import's evidence named the deleted temporary project file in the waiver text.**
   Fixed: the waiver text, like the diagnostic, names the source project's file.
3. **A routed board at "ignore" gave READY with nothing saying the check is waived**, where the
   decision said "READY with a note". Fixed: the readiness check's `drc` summary carries
   `unconnected_items_waiver`.
4. **The design review did not say where waived items come from.** Fixed: its DRC summary carries
   the waiver text.
5. **Comments out of date** in `manufacturing.rs`, `design_review.rs`, `verification.rs` and
   `pcb_export.rs`: they now say the count is null only when the second run failed.
6. **Test gaps.**
   - New test `a_waived_count_is_reported_with_its_waiver` checks the waiver field through both
     DRC tools.
   - The refill test above checks that the flag reaches the second run.
   - The backlog entry now says which cases the live tests cover.
7. **The second run doubles DRC time on projects at "ignore"** (about 5 minutes in all on vme-wren
   with refill). Not changed: it runs only on such projects, and each run has its own limit.

## Review 2 (robustness) and fix pass 2

The reviewer measured on kicad-cli 10.0.8. On vme-wren (a 70 MB board with a `.kicad_dru`), the
second run took 44 s and 53 s in two runs, using 1.4 GB of memory.

Findings and fixes:
1. **A rules file that was not a regular file was skipped without notice, while the project file
   failed the run.** Fixed: a rules file that exists but cannot be copied fails the second run,
   which leaves the category unchecked and names the file.
   - The size limit is renamed `MAX_SETTINGS_FILE_BYTES`, since it limits both files.
   - Test: `a_rules_file_that_cannot_be_copied_leaves_the_category_unchecked`.
2. **The fake kicad-cli reported the item when the copy had no project file, and matched only
   compact JSON.** So removing the second run's project file would have passed every test that
   uses the fake.
   - Fixed: the fake fails with no project file beside its input, and matches "ignore" with any
     spacing.
   - The refill test now also checks the count.
   - Control: with the second run's project write removed, 5 tests failed.
3. **Rewriting the severity could panic** on a project file replaced between reads by one of
   another shape. Fixed: the severities object is found with `pointer_mut` and `as_object_mut`.
   Test: `a_project_of_another_shape_fails_the_second_run_without_a_panic`.
4. **The board, rules and project files were checked by path and then opened.** A FIFO in their
   place blocked a blocking-pool thread with no way out (measured with a FIFO board), and a swap to
   a device link in between would read without limit.
   - Fixed: each file is opened once, without blocking on a FIFO (`O_NONBLOCK` on Unix), and checked
     through the open handle to be a regular file within its limit. It is then read or copied from
     that handle, with a limit (`open_regular_file`, `read_regular_file`, `copy_regular_file`). The
     board's limit is 1 GB.
   - Test: `a_fifo_is_refused_without_blocking`.
5. **Time.** The second run adds about 45 to 55 s per DRC on a large project at "ignore", and as
   much on each SES import; the worst case per call is two 600 s limits. No routing loop runs DRC
   per candidate. Not changed: the second run happens only on projects at "ignore", and each run is
   limited. A timeout of the second run is reported as a diagnostic, not as a DRC timeout. The
   import then reads "ran", with connectivity unchecked, which is accurate.
6. **A real zero was labelled as waived.** When the project changed from "error" to "ignore"
   during the run, kicad-cli had run the check.
   - Fixed: only the read made before the run decides, since kicad-cli reads the project file when
     it starts. The read after the run is removed.
   - The change from "ignore" to "error" during a run is still counted by the second run
     (`a_severity_changed_during_the_run_still_gets_the_real_count`).
7. **A transient failure of the second run's project read gives unchecked.** This fails in the
   safe direction; the error now names the file.
8. **The failure text embedded all of kicad-cli's output, and named no file.** Fixed: the
   diagnostic carries the error's first line, cut to 300 characters (`short_error`), and each step
   of the second run names the file it was working on.
9. **Without the live sync, a save in KiCad between the two runs could mix two versions of the
   board in one report.** Not changed; with `sync_live_board` the board comparison after the run
   covers both runs. This is the same window the first run already had, made longer.

The reviewer found nothing in these areas:
- concurrency;
- recursion;
- a full disk;
- symbolic-link rules files;
- cancellation, which is the same as for the other private-copy callers;
- Windows paths;
- other panic paths.
