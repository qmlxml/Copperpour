# Snapshot exports killed on timeout; paths that are not UTF-8

This step covers two backlog items:
- "kicad-cli processes": "Manufacturing exports on a staged snapshot are not killed on timeout
  (`manufacturing.rs`, snapshot mode, through `run_cli`), although the snapshot is a private copy.
  Closing condition: those calls use the private-copy runner."
- "SES import and DRC": "`run_drc` panics on a non-UTF-8 board path (`pcb.to_str().unwrap()` in
  cli.rs). Closing condition: an error instead of a panic."

They were taken together because both change how `tools/cli.rs` builds and runs kicad-cli calls.

## Implementation

Commit `2a128737`:
- **`CliRun`.** A new type says how one kicad-cli call is run: its time limit, and whether it is
  killed past the limit. It has two values:
  - `ON_PROJECT`: not killed, because a killed kicad-cli leaves the project's lock file behind;
  - `ON_PRIVATE_COPY`: killed, and waited for.

  A check at compile time ensures that only the second one kills.
- **The snapshot exports kill.** In `export_manufacturing_package`, the Gerber, drill and JLCPCB
  position exports run on the JLCPCB snapshot, a staged copy of the live board in a system temporary
  folder. They now use the private-copy run. The BOM, which reads the user's schematic, and the
  non-JLCPCB position file, which reads the user's board, keep the run that does not kill.
- **`cli_arg`.** Every path argument for kicad-cli in non-test code of `cli.rs` now goes through
  `cli_arg`. It returns an error naming a path that is not valid UTF-8. Before:
  - `.to_str().unwrap()` panicked, in `run_drc` and eleven other exports (24 lines in all; the netlist
    export had been changed in the netlist summary step);
  - `.to_str().unwrap_or("")` passed an empty argument, in the Gerber, drill, BOM and position
    exports. An empty `--output` makes kicad-cli write into the server's current folder;
  - `export_simulation_netlists` passed a lossy copy of the path.

## Review 1 (implementation) and fix pass 1

The reviewer found no defect in the behaviour. Measured with strace on kicad-cli 10.0.7, a Gerber
export on a staged board writes:
- its lock file and `.kicad_prl` in the staged folder;
- its plot files only in the staging folder given as `--output`;
- KiCad's per-user settings file, `kicad_common.json`;
- an instance file under `/tmp/org.kicad.kicad`.

It wrote nothing next to the user's board. After a kill partway through an export of the
jetson-agx-thor-baseboard copy, the lock file was left only in the staged folder, which is then
removed.

Findings and fixes:
1. **The backlog cited this log before it existed.** Written now.
2. **The kill test called the internal functions with a hand-built run.** So a public function
   that passed the run which does not kill would have passed it.
   - Fixed: a test can now shorten every kicad-cli limit within one asynchronous task
     (`test_support::with_cli_limit`, read by `CliRun::limit`). The test
     `exports_on_a_private_copy_kill_a_timed_out_kicad_cli` calls the functions the package calls,
     with the run the package passes.
   - New test `exports_on_the_project_leave_a_timed_out_kicad_cli_running` checks the other side.
     It says why not killing is right on the project, and when it would be wrong.
3. **The handler's choice of run was not tested.** Swapping its two branches would have killed
   kicad-cli on the user's board, and no test would have failed.
   - Fixed: the choice is one function, `board_export_run`, used for both exports.
   - Test: `only_the_snapshot_board_is_exported_with_the_killing_run`. It failed with the choice
     reversed.
4. **Five places still gave a UTF-8 error without naming the path:** ERC, the netlist export, the
   footprint upgrade and the board re-save. They now go through `cli_arg`.
5. **A non-UTF-8 board made `run_drc`'s error name the report path derived from it.** The board
   path is now checked first, and the test checks that the error names it.
6. **In `sync_live_board` mode, a run_drc error, now including a non-UTF-8 path, is reported as an
   uncertain outcome after KiCad has saved.**
   - Fixed: `drc::run` refuses such a path as an invalid argument before any refill or save.
   - Test: `a_board_path_that_is_not_utf8_is_refused_before_the_live_save`. It failed with the
     check switched off.
   - Such a path cannot arrive through MCP, whose arguments are JSON text. It can arrive only
     through a path built by the server.
7. **The footprint upgrade (`upgrade_legacy_footprint`) runs on its own temporary copy with no
   project, but was not killed on timeout.** It is now killed past its 60 s limit. The ignored live
   test `legacy_footprint_is_upgraded_by_kicad_cli` passes on kicad-cli 10.0.7.
8. **The kill test justified "nothing left in the output folder" by a Windows effect, while running
   only on Linux.** On Linux that check would pass without the kill, so it was dropped. The check
   that the process is gone is what the test rests on.
9. **A kill can leave a temporary file in KiCad's per-user settings folder.** kicad-cli writes
   `kicad_common.json` through a temporary file and then renames it, so a kill between the two
   leaves that file. This applies to every call that kills, and is not new here. Recorded in
   `docs/BACKLOG.md`.
10. **Not changed:** the earlier killing callers still pass a plain flag to `run_cli_owned`
    instead of a `CliRun`, because two of them have limits of their own:
    - DRC on a private copy;
    - the netlist summary;
    - the simulation netlists;
    - the board re-save.
