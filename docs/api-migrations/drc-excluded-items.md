### DRC reports the findings a project excludes (minor release)

KiCad's DRC exclusions waive single findings, with an optional comment. kicad-cli left them out of
its report, so an excluded error disappeared from every Copperpour response. DRC now asks kicad-cli
for them (`--severity-error --severity-warning --severity-exclusions`) and reports them apart:

- `run_drc`, `get_drc_violations`, `validate_for_manufacturing` (in its `drc` summary),
  `run_design_review` (in its DRC summary), `apply_specctra_ses` and `check_specctra_candidate`
  (in their DRC evidence) report them in an `excluded_items` object:
  - `count`, every excluded finding, and `errors`, those at error severity;
  - `groups`, one per rule and severity, errors first, each with `count`, `commented` (how many
    have a comment) and `distinct_comments`; never cut;
  - `items`, up to `limit` findings for `run_drc`, 50 for `get_drc_violations` and 20 for the
    others. Within that limit each group has one finding listed before any has two, errors
    first, then by rule and position. Each has `rule`, `severity`, `description`, `comment`
    (`null` when the exclusion has none), `pos` and `items`. Within `excluded_items`, comment text
    appears only on these entries;
  - `shown` and `truncated`;
  - `full_report`, the `output` path when `run_drc` or `get_drc_violations` wrote one.

  `run_drc`'s `severity` filter applies to open findings; `excluded_items` lists every severity.
  An entry's `pos` is its first item's position, not the position KiCad stores in the exclusion's
  key; match an entry to its exclusion by the items' UUIDs. The existing lists and counts are
  unchanged and still hold only open findings, as KiCad's DRC dialog shows them.
- `validate_for_manufacturing` also gives `excluded_unconnected_items`, the count of excluded
  unconnected items. Excluded findings do not change its verdict, except those of the checks
  that find connections differing from the schematic (`shorting_items`, `net_conflict`,
  `missing_footprint`, `extra_footprint`, `duplicate_footprints`), which give NEEDS REVIEW with an
  issue naming the net tie footprint for an intended short (see `drc-ignored-checks.md`). When
  there are excluded findings, its `summary` sentence counts them and their errors, and names
  `run_drc` with a sufficient `limit` when some are not listed.
- The DRC report file that `run_drc` or `get_drc_violations` writes to `output` is the serialised
  report and holds every excluded finding, under `excluded`, each with `exclusion_comment` when the
  exclusion has a comment.
- When the project sets the unconnected-items check to "ignore", excluded unconnected items come
  from the second DRC run and are listed the same way.

Callers that want every finding, open or waived, read both lists.
