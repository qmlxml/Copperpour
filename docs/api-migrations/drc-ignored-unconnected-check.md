### DRC counts unconnected items the project waives, and readiness shows them (minor release)

When the board's project sets the unconnected-items check to "ignore", kicad-cli reports an empty
list of unconnected items whether or not the board is routed. The DRC tools now run a second DRC
on a private copy of the board, with the project's custom rules file and that check at "error", and
report what it finds:
- `run_drc` and `get_drc_violations` report those items as warnings, and add
  `unconnected_items_waiver`, saying the project waives them and where the count comes from. The
  report file written to `output` holds the same.
- If the second run fails, `unconnected_items` is `null` (not `0`), `unconnected_items_diagnostic`
  says why, and `categories_not_reported` lists `unconnected_items`.
- `validate_for_manufacturing` gives NEEDS REVIEW, with an issue counting the waived items, when
  there are any. When the second run finds none, the verdict can be READY, and its `drc` summary
  carries `unconnected_items_waiver` as the note that the project waives the check. Unconnected items at "warning" severity give the same. This is the first issue
  that produces NEEDS REVIEW; before, both cases gave READY with no issue. If the count could not
  be made, the verdict is NOT READY, as for any category that was not checked.
- The design review lists waived items among its DRC findings, as warnings, and its DRC summary
  carries `unconnected_items_waiver`.
- `apply_specctra_ses` uses the second run for its candidate board too, and its evidence carries
  `unconnected_items_waiver`.

Items listed in the project's `drc_exclusions` are still not reported.
