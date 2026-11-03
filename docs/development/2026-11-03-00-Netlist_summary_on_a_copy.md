# The hierarchy netlist summary runs on a copy

Backlog item (schematic sheets and templates): "`export_netlist_summary` with
`schematic_scope: "hierarchy"` runs kicad-cli on the live project, which creates a `.kicad_prl`
file there (measured; no lock left); the file scope is a pure read. Closing condition: run on a
private copy, as the simulation's export does."

How the item was chosen: the first proposal was the two kicad-cli items in `cli.rs`:
- a manufacturing export on a staged snapshot is not killed on timeout;
- `run_drc` panics on a board path that is not UTF-8.

The second opinion proposed this item instead. A tool documented as a read writes into the
user's project, and the fix can be measured here with kicad-cli 10.0.7 and the KiCad demos. This
item was taken first on that argument; the other two follow.

## Measurement before the change

`kicad-cli sch export netlist` on a copy of the `complex_hierarchy` demo added
`complex_hierarchy.kicad_prl` to the project folder, and nothing else (kicad-cli 10.0.7,
2026-11-03).

## Implementation

Commit `ac9c14be`:
- `copy_hierarchy` (`tools/sch_export.rs`) copies the root schematic, every sheet file reachable
  from it, and the root's `.kicad_pro` into a temporary folder. Each file keeps its path relative to
  the deepest folder that holds them all.
- kicad-cli runs on the copy through the new `cli::export_netlist_on_private_copy`, which kills it
  if it runs past its timeout. That is allowed because nothing of the user's depends on the copy.
- The warnings `sheet_files_missing` and `not_the_project_root` are still computed from the
  project.

Tests:
- `the_copy_keeps_the_sheets_layout_and_skips_missing_sheets`: a sheet in a sub-folder, a sheet in
  a sibling folder (`../common/`), a missing sheet and a cycle.
- `the_hierarchy_summary_leaves_the_project_unchanged`: a fake kicad-cli that, like the real one,
  creates `<stem>.kicad_prl` beside its input, and records the file it was given. A control in the
  same test runs the fake on a project folder and finds the file there. With the handler pointed
  back at the project file, the test failed with `top.kicad_prl` in the project.
- The ignored live test `hierarchy_summary_live_reports_missing_sheets_and_a_child_given_as_root`
  now also checks that the project folder is unchanged. It also checks that the summary equals the
  one made from kicad-cli's output on the project itself.
- New live test `hierarchy_summary_live_matches_the_project_with_sheets_in_a_sub_folder`, on
  `royalblue54L_feather`, whose sheets are in `sch/`.

## Review 1 (implementation) and fix pass 1

The reviewer measured findings 1 and 2 on kicad-cli 10.0.7 and confirmed the rest by reading KiCad.

1. **The project's other top-level sheets were not copied (high).**
   - A KiCad 10 project can list several top-level sheets in `schematic.top_level_sheets`.
     `EESCHEMA_HELPERS::LoadSchematic` loads all of them when the given file is one of them.
   - The copy carried the `.kicad_pro`, which lists them, but only the root's own sub-sheets.
   - On pic_programmer with a second top-level sheet:
     - kicad-cli on the project gave 64 components;
     - on the copy it gave 125 components (pic_programmer twice) and no `/second/` sheet.
   - Fixed: the walk adds every listed top-level sheet when the root is one of them, resolved
     against the project folder. A listed sheet that does not exist is reported in
     `sheet_files_missing`; KiCad leaves it out without a message.
2. **Text variables in a sheet's file name were not expanded (medium).**
   - eeschema expands the project's text variables in a sheet's file name before resolving it
     (`loadHierarchy`).
   - With `${D}/pic_sockets.kicad_sch` and `D=sub`:
     - on the project, 63 components;
     - on the copy, 56 components, plus a false `sheet_files_missing` warning.
   - The warning was wrong before this change too; the missing parts were new.
   - Fixed: `${NAME}` is expanded from the project's `text_variables` and `${PROJECTNAME}`, in the
     one walk that now serves both the copy and the missing-sheet warning. An unknown variable is
     left as written, as KiCad leaves it.
3. **On Windows, a sheet on another drive made the call fail (low).** An absolute sheet path is
   read by kicad-cli where it is, so copying it was of no use. Fixed: a file reached through an
   absolute path is not copied and does not widen the folder layout. Its own sheets are still
   checked for the missing-sheet warning.
4. **A file reached by two spellings of its path, through a symbolic link, had the sheets below the
   second spelling left out (low).** KiCad loads a file once per spelling of its full path. Fixed:
   the walk now keys on the path as written, not the resolved one.
   - A link that names its own folder then makes the paths grow with each level.
   - The walk still ends: the system refuses a path through more than 40 links on Linux, so the
     deepest spelling reads as a missing file. KiCad meets the same limit.
   - A limit of 10,000 files stops the walk on systems without such a limit.
5. **A field using `${FILEPATH}` or `${VCSHASH}` resolves against the copy (low, not measured).**
   This is not fixed. It is stated in the doc comment of `copy_hierarchy` and recorded in
   `docs/BACKLOG.md`.
6. **Documentation.**
   - The module comment of `sch_export.rs` said the summary works on file content without KiCad.
     It now says that the hierarchy scope runs kicad-cli on a copy.
   - This log is the file the backlog entry cites.

New tests:
- `the_projects_other_top_level_sheets_are_copied`, with a control: a file that is not listed is
  walked alone;
- `text_variables_in_a_sheet_file_name_are_expanded`;
- `a_sheet_named_by_an_absolute_path_is_not_copied`;
- `a_file_reached_through_a_link_has_its_sheets_copied_there`;
- `a_link_to_its_own_folder_ends_the_walk`;
- `a_missing_root_is_an_error`, which now goes through the handler;
- the live test `hierarchy_summary_live_follows_top_level_sheets_and_text_variables`. It uses
  pic_programmer with both cases from findings 1 and 2, and compares with kicad-cli on the project.
  It failed with the top-level sheets switched off, and failed again with the expansion switched
  off.

All three live tests pass on kicad-cli 10.0.7.
