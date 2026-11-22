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
  unchanged in behaviour for the netlist summary at this commit (reviews 2 and 3 later changed
  the summary too; see the documentation review below):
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
SCH_SHEET_LIST::BuildSheetList", and leaves the repeated sheet out (72 components, against 68 on the unmodified demo in the
netlist summary step; the sheet that names itself is loaded once, at its first place). So the netlist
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

## Review 2 (robustness) and fix pass 2

The reviewer ran the walk and the snapshot as temporary unit tests, with depth and memory
measurements. It did not run kicad-cli.

Findings 1 to 5: the redirect added in fix pass 1 did not apply in four situations, and nothing
reported it when it did not. It was a plain text replacement of the resolved path written with one
space. In each situation kicad-cli read the project's file, while the hash and the exclusion flags
read the copy: the defect review 1 had fixed.
- **Windows.** KiCad stores sheet file names with forward slashes (`SCH_SHEET::SetFileName`), while
  the resolved path has back slashes. So the replacement never matched a file KiCad saved. The unit
  test would also have failed on Windows CI, because it wrote the path with single back slashes.
- **Other spacing, or a doubled separator.** Measured: neither was redirected.
- **A sheet reached both by a relative and by an absolute path.** It was in `copied`, so it was
  never redirected. Measured.
- **A project opened through a link.** A sheet that is inside the project only by its resolved path
  was accepted but neither copied nor redirected. Measured.
- **Copy location.** The redirect computed the copy's location differently from `copy_hierarchy`,
  so in one layout it named a file that did not exist. Measured.

Fixed:
- **Every sheet a simulation reads is copied, including every sheet reached by an absolute path.**
  Each such sheet is inside the project by then, or it was refused.
- **Copy locations are computed once,** by `copy_destinations`, which `copy_hierarchy` also uses.
- **Each `Sheetfile` value is resolved in the copy as the walk resolves it** (`sheet_file_values`
  and `redirect_sheet_files`). That covers text variables, both separators, `..` and any white
  space between the tokens. An absolute name that resolves to a copied sheet is replaced by the
  copy's path, written with forward slashes as KiCad writes it.
- **The result is checked after the copy.** If any copied sheet still names a copied sheet by its
  path in the project, the snapshot is refused, with an error naming both.

Tests:
- `every_spelling_of_an_absolute_sheet_name_is_redirected`: a name spread over lines with tabs, a
  doubled separator, and the same sheet reached by a relative path;
- `a_reference_left_pointing_at_the_project_is_found`;
- the existing absolute-path test, now written with forward slashes as KiCad writes them. The test
  helpers in `snapshot.rs` and `sch_export.rs` write file names that way.

Control: with the redirect disabled, both unit tests failed, through the check after the copy. The
two snapshot live tests and the four summary live tests pass on kicad-cli 10.0.7.

`linked_folders_are_judged_as_kicad_reads_them` now also checks that the sheet named by the
resolved path is redirected ("redirect": replacing an absolute sheet file name in the copy by the
path of that sheet's copy). That sheet is copied under its resolved folder, `real`, while the root
is copied under the folder the link names, `link`. The copy keeps each file's path below the
deepest folder both share, so the copied root is at `link/top.kicad_sch` inside the copy, one level
deeper than before.

6. **The chain of sheets above each queued sheet was copied for every entry (low; crafted input).**
   Measured: 4.6 GB at depth 9,999, when each sheet also names one shared sheet.
   - Fixed: the chain is shared between entries (`Above`, a reference-counted list).
   - Test: `a_deep_design_with_many_cycles_stays_bounded`, 2,000 sheets deep, each naming a shared
     sheet and the root. It finishes in about 1 s.
7. **The simulation's walk ran on an async worker thread with no time limit.** The netlist summary's
   walk had both.
   - Fixed: `inspect_design` runs the snapshot, the hash and the exclusion flags on a blocking
     thread, under the same 300 s limit (for `run_simulation`, the smaller of that limit and the
     call's export budget) (`sheet_copy::WALK_TIMEOUT`, moved there from
     `sch_export.rs`).
   - Not tested: a test would wait 300 s.
8. **The copy read each sheet again after the walk had checked it.** A sheet replaced in between by
   a link to a device, or by a FIFO, or saved by KiCad with a new sub-sheet, was not checked. Fixed:
   the walk keeps the bytes it read (`contents`, bounded by the 1 GB limit), and the copy writes
   those.
9. **Error messages and warning lists had no size limit (low; crafted input).** Measured: a 570 MB
   error message at depth 5,000.
   - Fixed: the lists of cycles, unresolved names and unread sheets keep 100 entries, and count the
     rest in one more entry. A cycle names at most 22 sheets: the 20 nearest above, the sheet, and
     the sheet it repeats. The list of missing sheets is limited only by the 10,000-file limit, and
     the snapshot's message naming them, and the list of differences from kicad-cli, are not cut.
   - Unresolved names are deduplicated.
10. **The text rewrite cost grew with the number of redirected sheets.** Fixed by the redirect
    above, which scans each sheet once.

The reviewer found nothing in these areas:
- false matches inside text items;
- escaping;
- the cost of resolving paths, and Windows path forms;
- cycle detection;
- panic paths;
- two simulations of one project at once.

Found while running the workspace tests after this pass:
- **A test that failed about once in 12 runs.** `a_kill_on_timeout_reaches_the_children_of_a_wrapper`, from the kicad-cli
  timeout step, failed about once in 12 runs. At the check, the killed child's `/proc` folder still
  existed, but its `stat` file could no longer be read: a process in the middle of exiting. The test
  took it for a running one.
- **Fixed:** both wrapper tests now use one helper, `process_is_gone`. It counts a process as ended
  when its `stat` file cannot be read or its state is zombie or dead. The tests then passed 25 runs
  in a row.
- **A clippy finding** on the rewrite's type is fixed with a type alias, `SheetRewrite`.

`scripts/run_live_tests.sh all` passed: 50 of 50 simulation live tests, and 9 of 9 DRC, summary and
snapshot live tests.

Note on fix pass 1, finding 1: its sentence "A reference spelled differently from the resolved path,
with `..` or a text variable, is left as written" no longer holds. Fix pass 2 replaced that text
replacement with resolution of each name.

## Review 3 (intent and liveness) and fix pass 3

**The intent was confirmed.** Leaving absolute sheets to be read in place is the defect review 1
found. Refusing them would refuse designs that KiCad simulates. Measured on kicad-cli 10.0.7, on
pic_programmer with its sub-sheet named by an absolute path: the redirect changes nothing a user
sees.
- The SPICE deck is byte-identical between a run on the project and a run on the redirected copy.
- The sheets' `(source …)` entries hold file names only.
- Exclusion matching uses UUIDs, so it is unaffected (read from the code, not measured).

Findings and fixes:
1. **The simulation's `inputs_hash` changed on every run for a project with an absolute sheet
   (medium).** The redirect wrote the copy's random temporary path into the copied sheet, which the
   hash covers.
   - Fixed: the redirect writes the copy's path relative to the copied parent sheet's folder, with
     forward slashes.
   - Test: `two_snapshots_of_one_project_hold_the_same_bytes`.
2. **kicad-cli 10.0.7 reads a `top_level_sheets` entry differently from the walk (medium; one
   measurement).**
   - With `sub/second.kicad_sch`, or an absolute path, kicad-cli loaded no second sheet, and listed
     the root's parts twice: 130 components, against 64 with the entry `second.kicad_sch`. The
     reviewer's second sheet was the `power_rail` test schematic, as in the live test here; why
     the doubled count is 130 here and 125 in the live test was not investigated. It appears to use only the file name, looked up in
     the project folder. The walk resolves the whole entry.
   - The simulation, unlike the summary, had no comparison with what kicad-cli loaded, so it would
     have run on the doubled netlist.
   - Fixed in general: after the export, the simulation compares the sheet file names the snapshot
     found with the sheets kicad-cli lists in its netlist (`sheet_copy::sheet_disagreements`, moved
     there from `sch_export.rs`). It refuses on any difference, with `sheet_hierarchy_invalid`
     naming each file. This catches the top-level entry case and any other place where the walk and
     KiCad differ, without modelling KiCad's rule from one measurement.
   - Test: `a_netlist_from_other_sheets_than_the_snapshot_is_refused`.
   - The fake kicad-cli tests' project is renamed `rectifier.kicad_sch`, after the demo whose
     netlists the fake copies, so its netlist matches the snapshot.
3. **The copied `.kicad_pro` is not rewritten.** A `top_level_sheets` entry holding the project's
   absolute path survives into the copy. That is harmless because, in the one measurement of finding
   2, kicad-cli 10.0.7 used only the entry's file name. If it ever read the whole path, the comparison of finding 2 would
   refuse the run.
4. **The new refusals were all reported as `netlist_export_failed`, though kicad-cli never ran.**
   - Fixed: `SheetHierarchyInvalid` is a typed error, and `export_failure` maps it to a new reason,
     `sheet_hierarchy_invalid`. This covers missing, unreadable, unresolvable and cyclic sheets, a
     copy that still names a project sheet, and a disagreement with kicad-cli.
   - The reason is added to `docs/SIMULATION_PLAN.md`'s failure table and to the unreleased note
     `docs/api-migrations/simulation-toolset.md`.
   - The step log's earlier account was also too broad: a sheet that does not parse, and a name
     that does not resolve, were refused before this change too. New to the simulation are the
     walk's limits (256 MB per sheet, 10,000 files, 1 GB in all, a project file over 16 MB or not
     a regular file) and the clearer messages; sheet names with text variables went the other way,
     and are now followed where the old code failed on them.
5. **A walk timeout, and since the kicad-cli timeout step every kicad-cli timeout, got
   `netlist_export_failed`.** `export_failure` matched the text "kicad-cli timed out", which that
   step changed.
   - Fixed: reasons come from the error's type. `WalkFailure` and `cli::CliTimedOut` map to
     `netlist_export_timed_out`.
   - Test: `each_export_failure_gets_its_reason_from_its_type`.
6. **The `sheets_not_read` warning can no longer fire from a normal snapshot,** since the walk
   refuses unreadable sheets first. Left in place; it still reports an I/O error on a copied file.
7. **A walk timeout left a temporary folder behind.** The folder was created outside the blocking
   task, and was then recreated by the abandoned thread. Fixed: it is created and owned inside the
   task, as the summary does.
8. **Abandoned blocking threads were neither reported nor counted** (Rule B: a state whose only
   exit is a person must be reported outward or limited in time). Each walk blocked on a
   share that does not answer holds one of tokio's 512 blocking threads, which other tools need.
   - Fixed: both tools run their walk through `sheet_copy::run_walk`. It counts walks until their
     thread ends, refuses a new walk while 8 are still running, and says why. Its timeout message
     gives the count.
   - Test: `blocked_walks_are_counted_and_limited`.
9. **Documentation.**
   - The doc comments of `copied` and `in_place` now say that each tool decides about absolute
     sheets.
   - The `check_simulation_readiness` row of `tool-directory.md` says that it refuses what the
     summary only warns about.
   - This log records that fix pass 2 replaced fix pass 1's text replacement.
10. **Rule A** (a test that asserts an action is not taken must say why, and name the state in which
    not acting would be wrong).
    - `every_spelling_of_an_absolute_sheet_name_is_redirected`,
      `linked_folders_are_judged_as_kicad_reads_them` and
      `a_reused_sheet_is_copied_once_without_being_a_cycle` now name the state in which not acting
      would be wrong, and the test covering it.
    - The summary's absolute-sheet test now asserts the value of `in_place`.

## As shipped, against the backlog item

Planned: "one shared hierarchy walk, with the simulation's stricter refusals applied to its result."

Shipped:
- **One walk.** `sheet_copy.rs` is the one walk and copy for the hierarchy netlist summary and the
  simulation's snapshot. It covers the project's top-level sheets, text variables, paths as written,
  cycles, bounded memory, and the lists of cycles, unresolved names and unread sheets cut at 100
  entries.
- **The simulation refuses what the summary only reports:** missing, unreadable, unresolvable and
  cyclic sheets, and sheets outside the project. The reason is `sheet_hierarchy_invalid` or
  `sheet_outside_project`.
- **The simulation copies every sheet it reads.** That includes sheets named by an absolute path,
  whose references in the copy are pointed at the copies by relative paths.
- **Both tools compare against kicad-cli's own list of the sheets it loaded.** The summary warns on
  a difference; the simulation refuses.
- **Both run the walk on a blocking thread** under a 300 s limit, with a count of walks still
  running and a limit of 8.
- **The netlist summary gained** the `sheet_files_cycle` warning.

Found and fixed on the way: since the kicad-cli timeout step, the simulation reported kicad-cli
timeouts as `netlist_export_failed`, because it matched on the old message text. The reason now
comes from the error's type.

Not shipped, recorded in `docs/BACKLOG.md`: a root schematic that is a symbolic link to a file in
another folder still has its `Sim.Library` paths rewritten against the linked file's folder.

Commits:
- `8a5deb43`: implementation;
- `688eaa2e`: review 1;
- `bfffbdf7`: review 2;
- `c5583da9`: review 3.

Gate (`logs/gate-shared-sheet-walk.summary`): 3,856 passed, 0 failed, 120 ignored, `home-untouched`
PASS. `scripts/run_live_tests.sh all` on kicad-cli 10.0.7 with the system's libngspice: 50 of 50
simulation live tests, and 9 of 9 DRC, summary and snapshot live tests.

## Documentation review and fixes

An independent reviewer checked the claims against the code, the commits, the gate summary and the
live test logs.

Confirmed:
- commit hashes, totals and names;
- the limits and the reason codes;
- `sheet_files_cycle` across the documents.

Fixed in code: the walk's limits stopped it with a plain error, so `run_simulation` reported them
as `netlist_export_failed`. These limits are more than 10,000 files, more than 1 GB in all, and a
project file over 16 MB or not a regular file. They are now `SheetHierarchyInvalid`, so
`sheet_hierarchy_invalid`.

Corrected in the documents:
- **`tool-directory.md`.** The row for `check_simulation_readiness` gave it reason codes. It
  reports a failed `netlist_export` check with the problem in its detail text instead. The codes
  belong to `run_simulation`, whose row now states them.
- **`docs/api-migrations/simulation-toolset.md`.** The sentence on `sheet_hierarchy_invalid` is
  scoped to `run_simulation`. It now also lists a copy still naming a project sheet, and the
  walk's limits.
- **`docs/SIMULATION_PLAN.md`.**
  - The snapshot paragraph named a function that does not exist, `cli::export_spice_netlist`. It
    now names `snapshot::take_snapshot` and `cli::export_simulation_netlists`.
  - It now says that every sheet read is copied, that absolute references are replaced by relative
    paths to the copies, and that a difference from kicad-cli's list of loaded sheets is refused.
  - The failure table row lists every case.
- **`docs/api-migrations/schematic-sheet-and-template-fixes.md`.** It records the summary's 100-entry
  lists and its refusal while 8 earlier walks run.
- **`docs/BACKLOG.md`.** The closed item keeps its original text struck through, says which second
  sheet the 64 and 125 counts used, and answers each difference read from the code.
- **This log.**
  - The 72 components have their baseline.
  - The 130-component measurement is attributed.
  - The cycle chain is described as up to 22 sheets, and the lists that are cut are named.
  - Measured and read are marked apart.
  - The link-test paragraph explains which folders the copy keeps.
  - Rule A and Rule B are stated, and "redirect" is defined.
  - The netlist summary is no longer called unchanged after reviews 2 and 3.
- **The deep-walk test comment** cites both memory figures.
