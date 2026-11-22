# DRC: an ignored unconnected-items check is reported as unchecked

Backlog item (SES import and DRC): "Plain `run_drc` reports zero unconnected items without saying
that the project set the check to 'ignore' (found in step 2b review 3; `apply_specctra_ses` now
handles it). Closing condition: the same handling in `run_drc`, or a decision that it is intended."

## Implementation

- **The handling moves into the shared DRC runner**, `cli::run_drc_with`, so every caller gets it:
  `run_drc`, `get_drc_violations`, the design review, the manufacturing readiness check and the SES
  import's candidate check.
  - When `<board stem>.kicad_pro` sets `board.design_settings.rule_severities.unconnected_items`
    to "ignore", and kicad-cli reported the category, `unconnected_items` becomes `None`.
  - A new field, `unconnected_items_diagnostic`, names the project file and says that
    connectivity was not checked.
  - `missing_categories` then lists `unconnected_items`, as it does when kicad-cli did not report
    the category.
- **`ignores_unconnected_items`** moves from `pcb_routing.rs` to `cli.rs`.
- **The SES import's candidate check** now takes the runner's diagnostic. It replaces the message,
  so that it names the source project's file rather than the copy beside the candidate.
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
   - Test: `a_project_file_is_read_as_kicad_cli_reads_it`, covering:
     - a byte-order mark;
     - comments before, after and inside the JSON;
     - `//` inside a string;
     - a truncated file.
2. **The project file was read only after kicad-cli finished, so a save during the run gave a false
   checked zero (low to medium, measured with a wrapper).**
   - Fixed: the file is read before and after the run. An empty list is unchecked if either read
     says "ignore" or could not be read.
   - Test: `a_severity_changed_during_the_run_is_still_unchecked`, where a fake kicad-cli rewrites
     the project from "ignore" to "error" as it ends, with a control run in which both reads say
     "error". The test failed with the read before the run removed.
3. **The read had no file-type or size check (low, measured).** A FIFO made the call never return,
   and a link to `/dev/zero` filled memory; kicad-cli reads the same file first, which limits when
   this is reached.
   - Fixed: the file is read only when it is a regular file of at most 16 MB; otherwise it counts
     as unreadable.
   - Test: `a_project_file_that_is_a_device_is_not_read`.
   - kicad-cli itself filling the disk from a project file that links to `/dev/zero` is outside
     this change.

The reviewer found nothing in these areas:
- a board path that is a symbolic link, where kicad-cli and the code read the same file;
- extensions and letter case;
- the private-copy callers, where the diagnostic never names a temporary path;
- kicad-cli writing the project file, which it does not;
- the cost of the check;
- the new fake-kicad-cli test leaving processes behind.
