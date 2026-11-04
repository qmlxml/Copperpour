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
   - On pic_programmer (63 components) with a second top-level sheet holding the one-resistor
     `power_rail` test schematic:
     - kicad-cli on the project gave 64 components;
     - on the copy it gave 125 components, with only 63 distinct references, and no `/second/`
       sheet. So pic_programmer's parts were listed twice. Why the count is 125 and not 126 was not
       investigated.
   - Fixed: the walk (`sheet_hierarchy`, which follows sheet references from the root) adds every
     listed top-level sheet when the root is one of them, resolved against the project folder. A listed sheet that does not exist is reported in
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
4. **A file reached by two different texts of its path, through a symbolic link, had the sheets
   below the second one left out (low).** KiCad loads a file once per text of its full path. Fixed:
   the walk now keys on the path as written, not the resolved one.
   - A link that names its own folder then makes the paths grow with each level.
   - The walk still ends: the system refuses a path through more than 40 links on Linux, so the
     deepest path reads as a missing file. KiCad meets the same limit.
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
- the live test `hierarchy_summary_live_follows_top_level_sheets_and_text_variables`. It uses
  pic_programmer with both cases from findings 1 and 2, and compares with kicad-cli on the project.
  It failed with the top-level sheets switched off, and failed again with the expansion switched
  off.

Changed test: `a_missing_root_is_an_error` now goes through the handler, since the copy no longer
checks the root itself.

All three live tests pass on kicad-cli 10.0.7.

## Review 2 (robustness) and fix pass 2

The reviewer measured findings 1 to 6 with test projects run through kicad-cli 10.0.7 and read the rest.

1. **A sheet reached first by an absolute path was never copied (medium to high, measured).**
   - The walk's visited set was keyed on the file alone. A later reference to the same file by a
     relative path, which needs it in the copy, was therefore skipped.
   - On complex_hierarchy with the second `ampli_ht.kicad_sch` reference made absolute:
     - on the copy: 39 components and no warning;
     - kicad-cli on the project: 68 components.
   - Fixed: the visited set is keyed on the file and whether it is copied.
   - Test: `a_sheet_named_both_ways_is_still_copied`. It failed with the old key.
2. **A sheet the walk could not read or parse left out every sheet below it without a message (medium to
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

## Review 3 (intent and liveness) and fix pass 3

**Is the intent right?** The reviewer weighed three alternatives and concluded that the approach
stands:
- **A kicad-cli option or environment variable that keeps the settings out of the project.** None
  exists: `sch export netlist` in 10.0.7 has only `--output`, `--variant` and `--format`.
- **Running on the project and deleting the `.kicad_prl` afterwards.** Measured: kicad-cli also
  rewrites an existing `.kicad_prl` that holds a value it does not accept. Deleting the file would
  also race with a KiCad window opening the project. A killed kicad-cli would still leave its lock
  file in the project.
- **Copying the whole project folder.** The folder's size has no limit, and sheets reached by `../`
  or by absolute paths would still need the walk.

Adopted from the review: the summary's content now depends on the walk imitating eeschema, and
reviews 1 and 2 found seven places where it did not. So the walk is now checked against kicad-cli's
own record of what it loaded, on every call (finding 0 below).

0. **Check against kicad-cli's list of loaded sheets.**
   - The netlist lists every sheet kicad-cli built, as `(design (sheet … (title_block (source
     "<file name>"))))`. It lists a sheet whose file is missing too (measured).
   - `sheet_disagreements` compares those file names with the names of every sheet the walk met.
     A name on only one side becomes a new warning, `sheet_files_disagree`.
   - kicad-cli records only the file name, without its folder. A sheet resolved to the right name
     in the wrong folder is therefore not caught.
   - Tests:
     - `sheets_kicad_cli_loaded_are_compared_with_the_walk`;
     - the control under finding 1, on real kicad-cli output.
   - All four live tests show no disagreement.
1. **With no project file, the walk expanded `${PROJECTNAME}` to the schematic's name; kicad-cli
   expands it to nothing (medium).**
   - Measured: `${PROJECTNAME}_amp.kicad_sch` was loaded as `_amp.kicad_sch`.
   - The walk copied `top_amp.kicad_sch` instead, so the summary lacked a sheet and gave no warning.
   - This happens for a schematic with no project file, and for a child sheet given as the root.
   - Fixed: `${PROJECTNAME}` is empty when the project file does not exist.
   - Tests:
     - `projectname_is_empty_without_a_project_file`;
     - the live test `hierarchy_summary_live_expands_projectname_without_a_project_file`, on
       complex_hierarchy without its project file. It holds both `_amp.kicad_sch` and a file
       `complex_hierarchy_amp.kicad_sch`, which the walk would wrongly pick if it expanded
       `${PROJECTNAME}` to the schematic's name.
   - Control: with the old expansion, the live test failed and the response carried
     `sheet_files_disagree` naming `_amp.kicad_sch`.
2. **The simulation's private copy has the top-level-sheet defect that review 1 found here
   (medium to high, measured).**
   - On pic_programmer with a second top-level sheet listed in its project file, kicad-cli gave 68
     components on a copy holding every sheet. On a copy laid out as the simulation lays it out,
     without the second sheet, it gave 130, with the root sheet's parts listed twice. The SPICE deck
     held both `U1` and `U1#1`. The second sheet's contents were not recorded, so 130 cannot be
     derived from 68.
   - By reading, the two copies also disagree on:
     - text variables;
     - files reached through linked folders;
     - `../` sheets;
     - missing sheets.
   - Not fixed in this step, since it is a separate tool with its own refusals. Recorded in
     `docs/BACKLOG.md`, with one shared walk as the closing condition.
3. **The other kicad-cli callers still write `.kicad_prl` into the project (medium).**
   - Measured for ERC, schematic SVG, BOM, schematic PDF and DRC; several of these tools are reads.
   - This step fixes one tool of about ten. Recorded in `docs/BACKLOG.md`, with the callers listed.
4. **A dropped request could leave the temporary folder behind (low, read).** The folder was owned
   by the async call, while the copy ran on a blocking thread that would recreate it after the
   call's cleanup. Fixed: the folder is created inside the blocking task and returned in the task's
   result. If the call has already returned or been cancelled, that result is dropped when the task
   finishes, and dropping it removes the folder.
5. **The walk had no time limit (low, read).** A read from a network share whose server stopped
   answering can block without end.
   - Fixed: the walk and the copy are awaited for at most 300 s, after which the call returns an error saying that
     kicad-cli was not run.
   - The blocked thread itself cannot be stopped.
   - Not tested: the limit is a constant, and a test would wait 300 s.
6. **The public API documentation was out of date.** Updated:
   - `tool-directory.md`;
   - the unreleased migration note `docs/api-migrations/schematic-sheet-and-template-fixes.md`,
     which now lists the new warning codes and the new refusals;
   - the tool description, which now says the hierarchy scope writes nothing into the project.
7. **Rule A** (a test that asserts an action is not taken must say why not acting is right, and
   name the state in which not acting would be wrong).
   - `a_sheet_named_by_an_absolute_path_is_not_copied` now names the state in which not copying
     would be wrong: a relative path reaching the same file. That state is covered by
     `a_sheet_named_both_ways_is_still_copied`.
   - The expansion test now names the case in which leaving an unknown variable as written is
     wrong: names KiCad supplies itself, such as `CURRENT_DATE` and `VCSHASH`. That case is now
     caught by `sheet_files_disagree`.
8. **A project file that is not readable JSON was taken for "no project" without a report (low).**
   Fixed: a new warning, `project_file_unread`. Test: `a_project_file_that_is_not_json_is_reported`.

Checked by the reviewer with nothing found:
- a root declared by absolute path in `top_level_sheets`;
- a root that is not among the declared sheets: kicad-cli loads it alone, as the walk assumes;
- kicad-cli processes and lock files after a timeout.

## As shipped, against the backlog item

Planned: "run on a private copy, as the simulation's export does."

Shipped:
- **The hierarchy scope runs kicad-cli on a private copy.** Sheets named by an absolute path are
  the exception: kicad-cli reads them where they are. The copy holds the other sheets and the
  project file. kicad-cli is killed if it runs past its timeout.
- **It is not done "as the simulation's export does".** That copy (`take_snapshot`) turned out to
  share the defects review 1 found here. The netlist summary has its own walk instead, which
  imitates eeschema's resolution of sheet file names:
  - plain `${NAME}` variables;
  - the top-level sheets listed in the project file;
  - paths compared as written.
- **The walk is checked on every call** against kicad-cli's own list of the sheets it loaded.
- **Each way found in the three reviews that can leave sheets out of the summary is reported as a
  warning**, with one exception: a sheet resolved to the right file name in the wrong folder, since
  the check compares file names only. The `${FILEPATH}` and `${VCSHASH}` difference is not reported
  either; see the backlog. There are four new warning codes beside the two that existed.

Not shipped, recorded in `docs/BACKLOG.md`:
- one walk shared with the simulation;
- the same change for the other tools that run kicad-cli on a user's project;
- the `${FILEPATH}` and `${VCSHASH}` difference.

Commits:
- `ac9c14be`: implementation;
- `12c19f44`: review 1 fixes;
- `769bfd86`: review 2 fixes;
- `e1898398`: review 3 fixes.

Gate after fix pass 3 (`logs/gate-netlist-summary-copy.summary`): 3,831 passed, 0 failed, 118
ignored, `home-untouched` PASS. The four ignored live tests `hierarchy_summary_live_*` pass on
kicad-cli 10.0.7. `scripts/run_live_tests.sh` already runs them by that name.

## Documentation review

An independent reviewer checked every claim in this log, the backlog entries, `tool-directory.md`,
the migration note and the code comments against the code, the commits and the gate summary.

Confirmed:
- the limits;
- the six warning codes;
- every function and test name cited;
- the commit attributions;
- the gate figures.

Corrected:
- "Every known way the summary can be incomplete is reported" was too strong. The as-shipped record
  now names the two cases that are not reported.
- The backlog's list of other kicad-cli callers mixed internal function names with tool names, and
  left out three tools. It now names MCP tools only, adds `update_pcb_from_schematic`,
  `snapshot_project` and `export_schematic_pdf`, and sits under "kicad-cli processes". The
  simulation item moved under "SPICE simulation".
- The component counts of review 1, finding 1 and review 3, finding 2 now name the design and the
  baseline. For both, the record also says where the arithmetic does not close: 125 is not twice
  63, and the content of the second sheet in review 3 was not recorded.
- The tool directory, the migration note and this log now say that sheets named by an absolute
  path are not copied.
- The migration note now gives the full meaning of `sheet_files_missing` (also a path that is not
  a regular file, or that passes through too many links) and of `sheet_files_unread` (also a file
  over 256 MB). It also lists the 10,000-file refusal.
- The 300 s limit covers the copy as well as the walk.
- `a_missing_root_is_an_error` was changed, not added.
- Rule A is stated where it is cited.
- The doc comment of `hierarchy_netlist_summary` now mentions the other top-level sheets.
- Wording: "spelling of its path" became "text of its path". Other compressed phrases were written
  out.

The commit message of `e1898398` says the tool description lists the new warnings. It does not:
the description says only that nothing is written into the project. The commit is not rewritten.
