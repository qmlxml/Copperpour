# DRC: an ignored unconnected-items check is reported as unchecked

Backlog item (SES import and DRC): "Plain `run_drc` reports zero unconnected items without saying
that the project set the check to 'ignore' (found in step 2b review 3; `apply_specctra_ses` now
handles it). Closing condition: the same handling in `run_drc`, or a decision that it is intended."

## Implementation

- **The handling moves into the shared DRC runner**, `cli::run_drc_with`, so every caller gets it:
  `run_drc`, `get_drc_violations`, the design review, the manufacturing readiness check and the SES
  import's candidate check.
  - When `<board stem>.kicad_pro` sets `board.design_settings.rule_severities.unconnected_items`
    to "ignore", and kicad-cli reported the category, `unconnected_items` becomes `None`
    (changed in review 1: only an empty list).
  - A new field, `unconnected_items_diagnostic`, names the project file and says that
    connectivity was not checked.
  - `missing_categories` then lists `unconnected_items`, as it does when kicad-cli did not report
    the category.
- **`ignores_unconnected_items`** moves from `pcb_routing.rs` to `cli.rs` (made test-only in review
  2 and removed in review 3).
- **The SES import's candidate check** now takes the runner's diagnostic. It replaces the message,
  so that it names the source project's file rather than the copy beside the candidate (changed in
  review 3: it keeps the runner's text and replaces only the path).
- **The callers.**
  - `run_drc` and `get_drc_violations` add `unconnected_items_diagnostic` to their response.
  - The design review uses the diagnostic in its `drc_category_not_reported` message.
  - The manufacturing readiness check names the fix: set the severity back in Board Setup.
- **Documentation.** Migration note `docs/api-migrations/drc-ignored-unconnected-check.md`, and the
  `run_drc` row of `tool-directory.md`.

Tests:
- `an_ignored_unconnected_check_is_reported_as_unchecked` (`drc.rs`), through both MCP tools, with
  a control in the same test: with the severity at "error", the empty list is a count of 0 and no
  diagnostic is given.
- The existing `an_ignored_connectivity_check_is_not_evidence_of_routing` (`pcb_routing.rs`) now
  passes through the shared runner.
- Control: with the new check switched off, both tests failed.

## Review 1 (implementation) and fix pass 1

The reviewer measured on kicad-cli 10.0.8, on copies of the ecc83 demo, through the real server.
- **Where kicad-cli reads the severity.** Only from `<board stem>.kicad_pro`. A fully unrouted copy
  reported 14 unconnected items at "error" and at "warning", and 0 at "ignore".
- **Unknown values.** Values other than the exact "ignore" count as error, which the case-sensitive
  comparison matches.
- **Every caller reads the file kicad-cli reads.** On a partly routed board at "ignore":
  - `run_drc` and `get_drc_violations` gave `null` with the diagnostic;
  - `validate_for_manufacturing` gave NOT READY;
  - the design review gave INCOMPLETE.
- **Every consumer of `unconnected_items` handles `None`.**

Findings and fixes:
1. **The new advice led to READY on an unrouted board (medium, measured).** The readiness check
   said to set the severity "back to warning or error". But it turns only error-level DRC
   findings into issues, so at "warning" a board with three unrouted connections was READY.
   - Fixed: the advice says "error" only, and the reason is written where the advice is built.
   - That warning-level unconnected items do not block readiness predates this change; it is
     recorded in `docs/BACKLOG.md`.
   - Test: `an_ignored_unconnected_check_blocks_readiness_and_names_the_fix`, through the tool with
     a fake kicad-cli. It failed with the old advice put back.
2. **Other checks set to "ignore", and excluded items, give zeros that look checked (low,
   measured).** With every parity check ignored, `schematic_parity` read 0 instead of 6. Out of
   this item's scope; recorded in `docs/BACKLOG.md`.
3. **The excluded-items case** is covered by the same backlog entry.
4. **The list was discarded whenever the project said "ignore", even with items in it.** That can
   happen only if the file changed after kicad-cli read it. Fixed: only an empty list is treated as
   unchecked.
5. **Documentation and tests.**
   - The `get_drc_violations`, `validate_for_manufacturing` and `run_design_review` rows of
     `tool-directory.md` now say what they report.
   - The migration note covers the `output` report file, and gives the corrected advice.
   - The design review's and the readiness check's messages for a category that was not checked
     are now one function each (`missing_drc_category_message`, `missing_drc_category_issue`). The
     design review's is tested directly (`an_ignored_unconnected_check_is_named_in_the_review`).

## Review 2 (robustness) and fix pass 2

The reviewer measured on kicad-cli 10.0.8, on copies of the ecc83 demo with all 59 segments
removed, so that kicad-cli reports 14 unconnected items at "error". It drove the built server over
stdio.

Findings and fixes:
1. **A project file kicad-cli accepts but this crate's parser rejected gave a false checked zero
   (medium, measured end to end).** kicad-cli skips a UTF-8 byte-order mark and allows `//`
   comments, and still applies "ignore". serde_json rejected both forms, so a project file written
   with a byte-order mark made `run_drc` report 0 unconnected items on a board with 14.
   - Fixed: `parse_project_json` reads the file as kicad-cli does.
   - A file that exists but still cannot be read is no longer taken for "not ignored". An empty
     list is then reported as unchecked, with a diagnostic saying the severity could not be read.
     (Reversed in fix pass 3: a failed read now keeps the count, since kicad-cli then runs the
     check with its defaults.)
   - Test: `a_project_file_is_read_as_kicad_cli_reads_it`, covering:
     - a byte-order mark;
     - comments before, after and inside the JSON;
     - `//` inside a string;
     - a truncated file.
2. **The project file was read only after kicad-cli finished, so a save during the run gave a false
   checked zero (low to medium, measured with a wrapper).**
   - Fixed: the file is read before and after the run. An empty list is unchecked if either read
     says "ignore" or could not be read (the "could not be read" part was reversed in fix pass 3).
   - `ignores_unconnected_items` became test-only here, since the runner now uses
     `unconnected_severity`.
   - Test: `a_severity_changed_during_the_run_is_still_unchecked`, where a fake kicad-cli rewrites
     the project from "ignore" to "error" as it ends, with a control run in which both reads say
     "error". The test failed with the read before the run removed.
3. **The read had no file-type or size check (low, measured).** A FIFO made the call never return,
   and a link to `/dev/zero` filled memory. Since this fix pass the file is read before kicad-cli
   starts, so the type and size check is the only protection.
   - Fixed: the file is read only when it is a regular file of at most 16 MB; otherwise it counts
     as unreadable.
   - Test: `a_project_file_that_is_a_device_is_not_read`.
   - kicad-cli itself copied `/dev/zero` into a temporary file in the project folder until the disk
     was full (13.6 GB on the RAM disk in about 7 s, measured by the reviewer). That is kicad-cli's
     behaviour and outside this change.

The reviewer found nothing in these areas:
- a board path that is a symbolic link, where kicad-cli and the code read the same file;
- extensions and letter case;
- the private-copy callers, where the diagnostic never names a temporary path;
- kicad-cli writing the project file, which it does not;
- the cost of the check;
- the new fake-kicad-cli test leaving processes behind.

## Review 3 (intent and liveness), decision and fix pass 3

The reviewer measured on kicad-cli 10.0.8, on copies of the ecc83 demo's `ecc83-pp.kicad_pcb`
(the counts of 2 are on a partly routed copy with 3 segments removed). Every result listed below
was measured on 10.0.8. From KiCad master's source it read only explanations: the parse error going
to a trace log, the comment option, and master's atomic save.

Measured:
- **Per-item exclusions work on unconnected items.** Excluding one of two items gave a count of 1,
  and 2 again with `--severity-exclusions`.
- **An unreadable project file still means the check ran.** When kicad-cli cannot parse or open
  the project file, it uses its default severities and runs the check. A truncated file and one
  with mode 000 both gave 2 unconnected items; it printed nothing about the failure.
- **Block comments.** kicad-cli accepts `/* */` comments as well as `//`.
- **No override flag.** No kicad-cli flag overrides an "ignore" at run time; `--severity-all` was
  tried and still reported none.

Findings and fixes:
1. **The readiness verdict is strictest for the one waiver the project states openly.** "ignore"
   gives NOT READY for as long as the project keeps that setting. "warning" gives READY with no
   issue raised, and excluded items are not reported at all.
   - The author decided, and an independent second opinion agreed, to report the real count from a
     second DRC run with the severity forced to "error", shown as a waiver. That needs its own
     step; it is recorded in `docs/BACKLOG.md` with the points to settle, replacing the earlier
     entry on warning-level unconnected items.
   - The other-checks-and-exclusions entry stays.
2. **An unreadable project file was treated as unchecked, although kicad-cli then ran the
   check with its defaults.** Fixed: only a read that says "ignore", before or after the run,
   makes the list unchecked. A failed read leaves the count.
3. **The parser did not accept `/* */` comments.** Fixed, and added to the test.
4. **The SES candidate check replaced any runner reason with a fixed "ignore" sentence.**
   Fixed: it keeps the runner's text, with the copy's project path replaced by the source's.
5. **Documentation.**
   - The `unconnected_items` field comment now names the "ignore" case.
   - The indentation in `pcb_export.rs` is corrected.
   - After fix 2, only "ignore" makes the list unchecked, so the migration note and the
     tool-directory rows are accurate as they stand.
6. **Tests that assert an action is not taken** must say why, and name the state in which not
   acting would be wrong.
   - New test `reported_unconnected_items_are_kept_whatever_the_file_says`. A reported item is kept
     with the project at "ignore" and with a truncated project file; the test says why discarding
     would be wrong.
   - New test `an_unreadable_project_file_keeps_an_empty_count` covers fix 2: an empty list with a
     truncated project file stays a count of 0, with no diagnostic.
   - The test-only `ignores_unconnected_items` and its test are removed. The behaviour they
     asserted (an unreadable file is not "ignore") is kept, but they tested only the helper and
     gave no reason.

## As shipped, against the backlog item

Planned: "the same handling in `run_drc`". Shipped:
- **One handling in the shared DRC runner**, for every DRC caller.
- **The rule.** An empty list is unchecked only when a read before or after the run says
  "ignore". A failed read, a device or a missing file keeps the count, as kicad-cli then runs the
  check.
- **Robust against:**
  - project files kicad-cli accepts (byte-order mark, comments);
  - saves during the run;
  - a FIFO or device path in place of the project file, which no longer blocks the call or fills
    memory.
- **The SES import's candidate check** uses the same handling.

The waiver policy, to show the real count instead of blocking, is decided and recorded in
`docs/BACKLOG.md` as the next step.

Commits:
- `5edae3db`: implementation;
- `7d19793c`: review 1;
- `2461a861`: review 2;
- this commit: review 3.

## Documentation review

An independent reviewer checked the claims against the code at `92c50b2f` and re-measured part of
them on kicad-cli 10.0.8:
- 59 segments in `ecc83-pp.kicad_pcb`;
- 14 unconnected items at "error", and 0 at "ignore";
- 17 violations, and 2 with `lib_footprint_issues` ignored;
- a truncated project file giving 14;
- a byte-order mark;
- `--severity-all` not overriding "ignore".

Corrected:
- **Superseded statements.** The earlier sections now mark the statements later passes changed:
  - only an empty list is affected;
  - `ignores_unconnected_items` became test-only, then was removed;
  - the candidate's message keeps the runner's text;
  - an unreadable file is no longer treated as unchecked.
- **Fix pass 2's protection.** It now says the type and size check is the only protection, since
  the file is read before kicad-cli.
- **The `/dev/zero` case.** It now says what was observed: a temporary file in the project folder
  that filled the disk.
- **Review 3's findings.** Its labels, its compressed heading and "Rule A" are written out. The
  waiver case is stated as measured, not as "permanent". The demo board is named.
- **The backlog.**
  - It cites the right review for the other-ignored-checks entry.
  - It names the flag tried.
  - It avoids "pass silently".
  - It gives the decision's dates.
- **Code.**
  - `without_line_comments` is renamed `without_comments`.
  - Two test comments and one response comment are corrected.
- **A missing test.** A new test, `an_unreadable_project_file_keeps_an_empty_count`, covers fix
  pass 3's rule. Before it, the truncated-file case ran only with a non-empty list, which every
  version of the rule keeps.

Gate after fix pass 3 (`logs/gate-drc-ignored-unconnected.summary`): 3,862 passed, 0 failed, 120
ignored, `home-untouched` PASS.
