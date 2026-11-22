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
  run says "ignore", and kicad-cli reported no unconnected items, `forced_unconnected_items` (renamed
  `forced_drc` in fix pass 3, when it came to return the whole report) runs a second DRC.
  - It runs on a private copy of the board, beside a copy of the project file with only that
    severity set to "error".
  - Only the unconnected list is taken from that run. This commit held that connectivity comes from
    the board file alone, so that the copy, differing from the project in one value, gives the
    project's count. Both were corrected later: fix pass 1 found that the custom rules file changes
    the count when zones are refilled, and fix pass 3 added a comparison on each call.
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
     of at most 16 MB. The code comment no longer says the copy differs from the project in one
     value only; this log's Implementation section is marked as corrected.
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
second run took 44 s and 53 s in two runs without zone refill, using 1.4 GB of memory. With refill,
review 1 measured about 5 minutes for the two runs together.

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
   diagnostic carries the error's first line, cut to 300 characters (`short_error`). The board, rules
   and project-file steps name the file they were working on; writing the copy's project file and
   reading the second run's report do not.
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

## Review 3 (intent and liveness) and fix pass 3

The reviewer read the final behaviour of every tool for each waiver and for "error". The tools
agree with each other and with the recorded decision, except for per-item exclusions, which this
step deferred.

Measured on kicad-cli 10.0.8:
- **When kicad-cli reads the project file.** With strace on vme-wren, kicad-cli opens the project
  file 0.72 s after it starts.
- **The copy's other findings.** On a copy without the footprint library table, the
  footprint-library checks differ: on ecc83, 15 on the copy against 0 on the project. On video,
  this reviewer counted 189 `lib_footprint_issues` on the copy against 129 `lib_footprint_mismatch`
  on the project. The documentation reviewer counted 0 against 28 on video, with another global
  footprint library table and board state, so these counts depend on the setup. In both runs every
  other kind of finding matched.
- **Exclusions.** With `--severity-exclusions` kicad-cli reports excluded items with
  `"excluded": true` and the user's comment.

Findings and fixes:
1. **The second run is a copy, and the contract's rule for copies was not met or written down.**
   There was no check on each call, and the first run still writes into the project.
   - Fixed in two ways:
     - Each call now compares the second run's other findings with the first run's, leaving out
       the footprint-library checks, and leaves the category unchecked when they differ
       (`comparable_findings`). The check is indirect: it compares the count of each other kind of
       finding, not the unconnected count that is used. It catches a save between the runs that
       changes those counts; a save that changes only connectivity is not detected.
     - The copy is written into `docs/RELIABILITY_CONTRACT.md` as a third entry of the named
       exception, saying what is copied, what is not, and why the second condition does not apply.
   - This log's earlier sentence, that the second opinion's concern about copies "does not
     apply", was wrong: fix pass 1 found the missing rules file. The comparison is the answer to
     that concern.
   - Test: `a_second_run_that_saw_something_else_is_not_used`, which failed with the comparison
     switched off.
2. **Per-item exclusions are now the only waiver that gives READY with nothing reported.** Not
   changed in this step. The backlog entry on other ignored checks and exclusions now says so, with
   the measured way to report them (`--severity-exclusions`).
3. **The fix text named no way back to READY for a deliberate waiver.** Fixed: it names KiCad's
   DRC exclusions, with a comment, as the way to record a connection as reviewed, and says that
   this check does not report excluded items yet.
4. **Fix pass 2 removed the read after the run, which reopened a window where a real count was
   reported as a checked zero.** If the user saved "ignore" in the 0.7 s before kicad-cli read the
   file, kicad-cli applied "ignore", and the code reported a checked 0.
   - Fixed: the second run is made when either read says "ignore". The four cases are:
     - "ignore" to "error", saved before kicad-cli reads the file: kicad-cli applies "error" and
       reports the items itself;
     - "ignore" to "error", saved after: kicad-cli applies "ignore", and the second run counts the
       items;
     - "error" to "ignore", saved before: kicad-cli applies "ignore", and the second run counts the
       items (the case fix pass 2 had left reported as a checked zero);
     - "error" to "ignore", saved after: kicad-cli applies "error" and reports a real count. If
       that count is zero, it is reported with a waiver. That undoes fix pass 2's item 6 for this
       one case, which is accepted: by the end of the run the project does waive the check, and the
       count is right.
   - Test: `a_save_to_ignore_during_the_run_does_not_hide_items`, which failed with the read after
     the run left out.
5. **The tool description of `validate_for_manufacturing` did not mention NEEDS REVIEW.** It now
   says when it is given.
6. **The migration note and tool directory.**
   - The warning-level sentence is next to NEEDS REVIEW.
   - `check_specctra_candidate` is named.
   - The comparison and the doubled run time are stated.
   - The `apply_specctra_ses` and `check_specctra_candidate` rows name `unconnected_items_waiver`.
7. **Stale test comments are corrected.** The live parity test's comment, which had ended up above
   the new live test, is back above its own test.
8. **Tests that assert an action is not taken** now name the state in which not acting would be
   wrong.
   - `a_waived_count_that_could_not_be_made_is_not_ready` (was
     `an_ignored_unconnected_check_blocks_readiness_and_names_the_fix`, rewritten): a failed
     second run gives NOT READY. It no longer checks the fix text.

The live tests (`drc_parse_tests::live`, both cases) were run again after the comparison was added,
before this pass was committed, and passed on kicad-cli 10.0.8.

## As shipped, against the backlog item

Planned: count unconnected items the project waives with a second DRC run, show them as a waiver
(NEEDS REVIEW above zero, READY with a note at zero), and give warning-level unconnected items NEEDS
REVIEW. Shipped as planned, with:
- the custom rules file copied;
- a per-call comparison of the two runs;
- both reads of the project file deciding;
- files opened once and checked through the handle.

Not shipped, recorded in `docs/BACKLOG.md`: reporting excluded items, and other ignored checks.

Commits:
- `87aabd3a`: implementation;
- `985f8ce9`: review 1;
- `2795b7a3`: review 2;
- this commit: review 3.

## Documentation review

An independent reviewer checked the documents against the code at `4b6c540c`, with kicad-cli
10.0.8 runs on ecc83 and video. Confirmed:
- all sixteen test names cited, and the renames;
- the limits and the timings' consistency;
- the attributions;
- the contract's third entry, which matches `forced_drc`.

Corrected:
- **Superseded statements.**
  - The Implementation section's old function name and its two claims (connectivity from the
    board alone; the copy differing in one value) are marked as corrected by fix passes 1 and 3.
  - Fix pass 1's note says so.
- **Fix pass 3's four cases** are written out, including the one where it accepts again what fix
  pass 2 had changed.
- **The comparison is stated as indirect.** It compares the other findings, not the count used, so
  a save that changes only connectivity is not detected.
- **Measurements.**
  - The video footprint counts are given with the documentation reviewer's different result and
    the reason they depend on the setup.
  - The timings say they were without refill, with the refill figure added.
  - Review 2's claim that every step names its file is narrowed to the steps that do.
- **Tests.** The rewritten readiness test is named as rewritten, and the re-run of the live tests
  after fix pass 3 is recorded.
- **The backlog.** The closed entry says it was closed on a reduced condition, by the author.
- **The migration note.** It says what "before" means (v0.15.0) and gives the refill time.
- **`tool-directory.md`.** The `run_design_review` row describes the second run, and the
  `validate_for_manufacturing` row gives the NOT READY case.
- **Code comments.**
  - The `DrcReport` field comments now include the second run.
  - A stale claim about a routing loop is removed.
  - A test comment that described the wrong outcome is corrected.
  - A wrong date is fixed.
  - Two repeated comments are merged.

Gate after fix pass 3 (`logs/gate-drc-waiver.summary`): 3,872 passed, 0 failed, 121 ignored,
`home-untouched` PASS.
