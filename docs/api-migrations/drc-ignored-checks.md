### DRC names the checks a project sets to "ignore" (minor release)

kicad-cli reports nothing for a DRC check whose severity is "ignore", so a zero in that check looked
checked. Every DRC response (`run_drc`, `get_drc_violations`, `validate_for_manufacturing`,
`run_design_review`, `apply_specctra_ses`, `check_specctra_candidate`) now gives `ignored_checks`:
the checks kicad-cli skipped, each with `key` and `description`, as kicad-cli lists them. The list
includes checks KiCad 10 ignores by default (`track_not_centered_on_via`,
`tuning_profile_track_geometries`), not only those the project sets. It is `null` when kicad-cli's
report has no such list.

`validate_for_manufacturing` gives NEEDS REVIEW, with one issue naming them, when an ignored check
is one that finds connections differing from the schematic: `shorting_items`, `net_conflict`,
`missing_footprint`, `extra_footprint` or `duplicate_footprints`. Other ignored checks do not change
the verdict. Unconnected items set to "ignore" keep their own handling (a second DRC run counts
them).
