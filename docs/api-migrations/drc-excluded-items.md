### DRC reports the findings a project excludes (minor release)

KiCad's DRC exclusions waive single findings, with an optional comment. kicad-cli left them out of
its report, so an excluded error disappeared from every Copperpour response. DRC now asks kicad-cli
for them (`--severity-error --severity-warning --severity-exclusions`) and reports them apart:

- `run_drc`, `get_drc_violations` and the DRC report file list them in `excluded_items`, each with
  `rule`, `severity`, `description`, `comment` and `pos`. The existing lists and counts are
  unchanged and still hold only open findings, as KiCad's DRC dialog shows them.
- `validate_for_manufacturing` lists them in its DRC summary as `excluded_items`, with rule,
  severity, description and comment (`null` when none); they do not change the verdict.
  `run_design_review` gives their count as `excluded_items`.
- When the project sets the unconnected-items check to "ignore", excluded unconnected items come
  from the second DRC run and are listed the same way.

Callers that want every finding, open or waived, read both lists.
