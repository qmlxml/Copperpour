### DRC names the checks a project sets to "ignore" (minor release)

kicad-cli reports nothing for a DRC check whose severity is "ignore", so a zero in that check looked
checked. Every DRC response (`run_drc`, `get_drc_violations`, `validate_for_manufacturing`,
`run_design_review`, `apply_specctra_ses`, `check_specctra_candidate`) now gives `ignored_checks`:
the checks kicad-cli skipped, each with `key` and `description`, as kicad-cli lists them. The list
includes checks KiCad 10 ignores by default when the project sets nothing for them (five on
kicad-cli 10.0.8: `missing_courtyard`, `track_not_centered_on_via`,
`tuning_profile_track_geometries`, `footprint_filters_mismatch`, `footprint_type_mismatch`), not only
those the project sets. When kicad-cli's report has no such list, or its list has an entry without a
key, the checks the project file sets to "ignore" are given instead, with those of the five
defaults the file sets nothing for (all five when there is no project file). It is `null` when the
file cannot be read or parsed, when a severity in it is not a string, or when the list would have
more than 200 entries. `unconnected_items` stays listed when a second DRC run counted those items.
The report file written to `output` carries the list as `ignored_checks`, and leaves the key out
when it is `null`.

`validate_for_manufacturing` and `run_design_review` treat the checks that find connections
differing from the schematic, `shorting_items`, `tracks_crossing`, `net_conflict`,
`missing_footprint`, `extra_footprint` and `duplicate_footprints`, alike in every way of not blocking
on them. Readiness gives NEEDS REVIEW, and the design review NEEDS ATTENTION, in each of these
cases, with an issue naming the checks; the issues for open and excluded findings say how to fix
each check. The cases:
- such a check set to "ignore", or `clearance` set to "ignore", since a clearance at distance 0 is
  copper of two nets touching;
- an open finding of one at warning severity, which is KiCad's default for `net_conflict` and which
  gave READY before;
- an excluded finding of one, which before gave NEEDS REVIEW only for `shorting_items`.

At error severity these findings give NOT READY, as before. When it is not known which checks were
skipped, readiness gives NEEDS REVIEW and the design review NEEDS ATTENTION. Other ignored checks
do not change the verdict.

`apply_specctra_ses` and `check_specctra_candidate` give `short_checks_skipped`, the checks that
report shorts (`shorting_items`, `tracks_crossing`, `clearance`) this run skipped, or `null` when
the skipped checks are not known. In either case `routing_clean` and `import_clean` are false: an
imported track joining a track of another net is reported only as `tracks_crossing`, so with that
check skipped a route that shorts two nets would have been called clean. Unconnected items set to "ignore" keep their own handling (a second DRC run counts
them).
