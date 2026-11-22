### DRC reports an ignored unconnected-items check as unchecked (minor release)

When the board's project sets the unconnected-items check to "ignore", kicad-cli reports an empty
list of unconnected items whether or not the board is routed. `run_drc` and `get_drc_violations`
now report `unconnected_items: null` instead of `0`, add `unconnected_items_diagnostic` naming the
project file, and list `unconnected_items` in `categories_not_reported`. The report file written to
`output` holds the same: `"unconnected_items": null` and the new key. The design review and the
manufacturing readiness check report the same as a category that was not checked, and the
readiness check names the fix: set the severity to error. `apply_specctra_ses`
already did this for its candidate board.
