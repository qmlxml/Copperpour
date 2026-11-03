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

## Review 2 (robustness) and fix pass 2

The reviewer measured findings 1 to 6 with probes on kicad-cli 10.0.7 and read the rest.

1. **A sheet reached first by an absolute path was never copied (medium to high, measured).**
   - The walk's visited set was keyed on the file alone. A later reference to the same file by a
     relative path, which needs it in the copy, was therefore skipped.
   - On complex_hierarchy with the second `ampli_ht.kicad_sch` reference made absolute:
     - on the copy: 39 components and no warning;
     - kicad-cli on the project: 68 components.
   - Fixed: the visited set is keyed on the file and whether it is copied.
   - Test: `a_sheet_named_both_ways_is_still_copied`. It failed with the old key.
2. **A sheet the walk could not read or parse silently dropped every sheet below it (medium to
   high, measured).**
   - The walk read sheets through `read_schematic`, which takes a shared lock under Copperpour's
     state folder. With that folder read-only, the summary held only the root sheet's 10
     components, against 68, and gave no warning.
   - Fixed in two ways:
     - The walk now reads files directly.
     - A sheet that cannot be read, is larger than 256 MB, or does not parse is reported in a new
       warning, `sheet_files_unread`. A sheet that does not parse is still copied, so kicad-cli
       meets the same file.
   - Test: `a_sheet_that_does_not_parse_is_reported`.
3. **A crafted `<stem>.kicad_pro` could block the call or fill memory (medium, measured; new with
   this change).** The project file was read with no check: a FIFO blocked the call, and a link to
   `/dev/zero` grew the server to 3.2 GB within a second. Fixed: a project file that is not a
   regular file, or is larger than 16 MB, is refused with an error naming it. Test:
   `a_project_file_that_is_not_a_regular_file_is_refused`, with a regular file as its control.
4. **The walk ran on an async worker with no time limit (low, measured: 7.7 s to reach the
   10,000-file limit with 200 KB sheets).** Fixed:
   - the walk and the copy run on a blocking thread (`spawn_blocking`);
   - a walk that would read more than 1 GB in total stops with an error, which bounds its time as
     well as its memory.
5. **kicad-cli exiting 0 without writing the netlist gave only "No such file or directory" (low).**
   Fixed: the error names the file kicad-cli should have written. Test:
   `a_netlist_kicad_cli_did_not_write_is_reported`.
6. **An unreadable sheet made the whole call fail (low, a behaviour change).** After fix 2 it is
   reported in `sheet_files_unread` and not copied. kicad-cli then leaves it out, as it does when it
   cannot read it in the project.
7. **The expansion differed from KiCad's for text it does not handle (low).** KiCad's
   `ExpandTextVars` also handles:
   - escapes (`\${`);
   - expressions (`@{`);
   - nested, empty and unclosed references;
   - values that hold further variables.

   Reproducing all of that would mean copying a large state machine. A wrong guess names a
   different file, so these forms are now refused rather than guessed. The sheet is reported in a
   new warning, `sheet_file_names_unresolved`, and is neither followed nor copied. Only the plain
   `${NAME}` form is expanded. Test: `text_variable_syntax_beyond_the_plain_form_is_refused`.
8. **On Windows, a name with a drive but no root folder (`D:x.kicad_sch`), or a root folder but no
   drive (`\x.kicad_sch`), would resolve against the temporary folder's drive in the copy (low,
   read).** Fixed: such a name is reported in `sheet_file_names_unresolved`. The test
   `a_windows_name_with_half_a_drive_path_is_refused` runs only on Windows, so only in CI.
9. **Disk and memory use of the copy (low, read).** It is now bounded by the limits in 2 and 4.
10. **Not changed:**
    - A kicad-cli installed as a snap or flatpak package may have its own `/tmp`. It then cannot see
      the copy, and the call fails with an error. `custom_rules.rs` already runs kicad-cli on a
      system temporary folder in the same way.
    - When the MCP request is cancelled, `kill_on_drop` does not wait for kicad-cli to exit. On
      Windows the temporary folder can then be left behind. This is the same as for the other
      private-copy callers.
    - Deeply nested parentheses in a sheet would overflow the parser's stack. The old walk had the
      same limit; it was not measured.

The reviewer found nothing in these areas:
- degenerate sheet names: empty, `.`, a folder, a device, a FIFO, NUL and control characters;
- a project file that is not JSON or has fields of the wrong type;
- two calls at once on one project;
- the temporary folder's permissions and its removal on every error path;
- what the call returns: paths only, never file contents.

**A test defect found while running the live tests after this pass:**
- The live test `hierarchy_summary_live_follows_top_level_sheets_and_text_variables` failed in
  three runs of four.
- Its second top-level sheet was declared with the nil identifier. kicad-cli 10.0.7 then gives that
  sheet a new identifier on each run. Five runs of kicad-cli on one project differed only in that
  value, and the components came out in a different order.
- The test now declares a fixed identifier, and has passed six runs in a row.
- On a real project that declares a nil identifier, the order of the summary's components changes
  between calls in the same way, whether kicad-cli runs on the project or on a copy.
