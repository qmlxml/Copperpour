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
