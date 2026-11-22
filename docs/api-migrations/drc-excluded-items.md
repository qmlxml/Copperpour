### DRC reports the findings a project excludes (minor release)

KiCad's DRC exclusions waive single findings, with an optional comment. kicad-cli left them out of
its report, so an excluded error disappeared from every Copperpour response. DRC now asks kicad-cli
for them (`--severity-error --severity-warning --severity-exclusions`) and reports them apart:

- `run_drc`, `get_drc_violations`, `validate_for_manufacturing` (in its `drc` summary),
  `run_design_review` (in its DRC summary), `apply_specctra_ses` and `check_specctra_candidate`
  (in their DRC evidence) report them in an `excluded_items` object:
  - `count`, every excluded finding;
  - `groups`, the counts by rule, severity and comment, largest first, at most 50, with
    `groups_truncated`;
  - `items`, up to `limit` findings for `run_drc`, 50 for `get_drc_violations` and 20 for the
    others, errors first, then by rule and position. Each has `rule`, `severity`, `description`,
    `comment` (`null` when the exclusion has none), `pos` and `items`;
  - `shown` and `truncated`;
  - `full_report`, the `output` path when `run_drc` wrote one.

  An entry's `pos` is its first item's position, not the position KiCad stores in the exclusion's
  key; match an entry to its exclusion by the items' UUIDs. The existing lists and counts are
  unchanged and still hold only open findings, as KiCad's DRC dialog shows them.
- `validate_for_manufacturing` also gives `excluded_unconnected_items`, the count of excluded
  unconnected items. Excluded findings do not change its verdict.
- The DRC report file that `run_drc` writes to `output` is the serialised report and holds every
  excluded finding, under `excluded`, each with `exclusion_comment`.
- When the project sets the unconnected-items check to "ignore", excluded unconnected items come
  from the second DRC run and are listed the same way.

Callers that want every finding, open or waived, read both lists.
