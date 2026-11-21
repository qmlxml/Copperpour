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
  - a sheet outside the project folder, including one named by an absolute path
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

## Review 1 (implementation) and fix pass 1

Confirmed by the reviewer:
- **The move.** The moved code matches the summary's earlier walk line for line, apart from the
  additions.
- **Cycle detection.** It is a correct depth-first test for a sheet that names a sheet above it. A
  sheet reused at two places is not a cycle, and a self-reference is caught.
- **The snapshot's layout, error mapping and lock files** are as before.

Findings and fixes:
1. **A sheet named by an absolute path inside the project was no longer copied (medium).** The old
   walk had copied it. Without a copy, the simulation's input hash and its exclude-from-simulation
   flags, which read only the snapshot folder, missed that sheet. kicad-cli also read the
   project's file, whose relative `Sim.Library` values were never rewritten.
   - Fixed: the snapshot copies such a sheet, with the sheets below it. It also rewrites the
     reference to it in the copied parent, so the copy names the copied file. A reference spelled
     differently from the resolved path, with `..` or a text variable, is left as written.
   - Tests:
     - `an_absolute_sheet_inside_the_project_is_copied_and_named_in_the_copy`;
     - the live test `snapshot_live_reads_an_absolute_sub_sheet_from_the_copy`. It deletes the
       project's sub-sheet after the snapshot is taken, so the export can match the project's
       63 components only by reading the copy.
   - Controls: with the redirect switched off, the unit test failed, and the live test gave 56
     components against 63.
2. **With a root schematic that is a symbolic link to a file in another folder, `Sim.Library`
   paths are rewritten against the linked file's folder.** The walk uses the folder the link is in.
   Recorded in `docs/BACKLOG.md`, not changed. The deck check's allowed folders are resolved the
   same way as the rewrite, so changing one alone would make them disagree.
3. **The outside-the-project check compared paths only as written.**
   - Fixed: a sheet is inside if its written path is under the project folder, or its resolved path
     is under the resolved project folder.
   - A sub-folder that is a link to elsewhere is part of the project, as KiCad reads it. A project
     opened through a link still owns a sheet named by its resolved path.
   - Test: `linked_folders_are_judged_as_kicad_reads_them`. It failed without the resolved-path
     check.
4. **`in_place` could also list a file in `copied`, and cycles and locks could be listed twice.**
   - Fixed: `in_place` drops files that are in `copied`, and `cycles` and the disclosed locks are
     deduplicated.
   - The doc comment of `in_place` now says what it holds.
5. **Documentation.**
   - This log no longer says that refusing an absolute sheet outside the project is new; the old
     walk refused it too.
   - The top-level sheet test cites the figures measured here (125 against 64).
   - The module comment of `snapshot.rs` mentions absolute sheets.
   - `docs/SIMULATION_PLAN.md` mentions the shared walk.
6. **Tests that were missing.** Added:
   - `a_sheet_that_names_itself_is_an_error`;
   - `a_cycle_below_a_second_top_level_sheet_is_an_error`;
   - `a_sub_sheet_lock_is_disclosed`;
   - the absolute-path and link tests above.

   `an_absolute_sheet_outside_the_project_is_refused` passes on the old code too; it is kept as a
   regression test.
