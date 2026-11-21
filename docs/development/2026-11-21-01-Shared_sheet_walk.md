# One sheet walk for the netlist summary and the simulation

Backlog item (SPICE simulation), from review 3 of
`docs/development/2026-11-03-00-Netlist_summary_on_a_copy.md`: "The simulation's private copy
(`simulation/snapshot.rs::take_snapshot`) resolves sheets differently from the netlist summary's
walk". Measured then: with a second top-level sheet listed in the project file, the snapshot copied
the project file but not that sheet, and kicad-cli listed the root sheet's parts twice. Closing
condition: "one shared hierarchy walk, with the simulation's stricter refusals applied to its
result."

## Implementation

- **New module `sheet_copy.rs`.** The walk and the copy move there from `tools/sch_export.rs`,
  unchanged in behaviour for the netlist summary:
  - `sheet_hierarchy`, `copy_hierarchy`, `sheet_reference`, `expand_text_variables` and
    `written_absolute`;
  - the limits on files and bytes.
- **Two additions to the walk:**
  - `in_place`: the files reached only through an absolute sheet path, which kicad-cli reads where
    they are.
  - `cycles`: each sheet that names a sheet containing it, with the chain of sheets that leads
    there. The repeated sheet is not followed again.
- **`copy_hierarchy` takes an optional rewrite** of each copied sheet's text. The simulation uses it
  for its `Sim.Library` rewrite.
- **`take_snapshot` uses the shared walk.** It then refuses, as before or newly:
  - a missing sheet (before, also an error);
  - an unreadable or unparsable sheet (new);
  - a sheet file name the walk cannot resolve (new);
  - a cycle (before, also an error);
  - a sheet outside the project folder, now including one named by an absolute path
    (`sheet_outside_project`, as before).

  A simulation of part of a design gives a wrong answer rather than a smaller one. That is why it
  refuses what the summary only reports.
- **Locks** are read from the same list of sheets, plus the project file's lock.

Measured on kicad-cli 10.0.7, on complex_hierarchy with `ampli_ht.kicad_sch` made to contain
itself: kicad-cli exits 0, prints the assertion "Recursion prevented in
SCH_SHEET_LIST::BuildSheetList", and leaves the repeated sheet out (72 components). So the netlist
summary now reports cycles in a new warning, `sheet_files_cycle`. That warning is listed in
`tool-directory.md` and in the unreleased migration note
`docs/api-migrations/schematic-sheet-and-template-fixes.md`.

Tests in `snapshot.rs`:
- `every_top_level_sheet_the_project_lists_is_copied`;
- `a_sheet_file_name_with_a_text_variable_is_followed`;
- `an_unresolvable_or_unreadable_sheet_is_an_error`;
- `an_absolute_sheet_outside_the_project_is_refused`;
- the ignored live test `snapshot_live_holds_every_top_level_sheet_once`. It uses pic_programmer
  with the `power_rail` test schematic as a second top-level sheet. kicad-cli's simulation export
  gives 64 components on the project and on the snapshot, the second sheet appears, and no part is
  listed twice.
  - Control: with the top-level sheets switched off in the walk, it gave 125 against 64, and the
    unit test failed too.
  - It is added to `scripts/run_live_tests.sh`.

The existing snapshot tests pass unchanged: layout, loose schematic, locks, outside the project,
missing sheet, cycle, reused sheet and the Windows include check. The summary's layout test now also
checks that its cycle is recorded.

`scripts/run_live_tests.sh all` on kicad-cli 10.0.7 with the system's libngspice: the simulation
live suite passed 50 of 50, and the DRC, summary and snapshot live tests passed 8 of 8.
