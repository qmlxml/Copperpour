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

## Review 2 (robustness) and fix pass 2

The reviewer ran kicad-cli 10.0.7 with `HOME` pointed at a scratch folder.

Measured:
- **No child processes.** `pcb export gerbers`, `drill`, `pos` and `fp upgrade` start no child
  processes (strace), so killing the one process ends a native install's export.
- **Instance file.** A kill leaves `/tmp/org.kicad.kicad/instances/kicad-cli-10.0` behind. The next
  kicad-cli ran normally and removed it.
- **Two exports at once.** Two exports at once on two copies both succeeded.
- **Stale lock file.** A drill export on a copy whose Gerber export had been killed succeeded,
  despite the stale lock file.

Findings and fixes:
1. **The kill reached only the process the server started.** A configured `kicad_cli` that is a
   wrapper script starting kicad-cli as a child, not replacing itself with it, left kicad-cli
   running. That kicad-cli then wrote into the copy being removed, while the error said "was
   stopped". This was measured with `sh` and `sleep`.
   - Fixed on Unix: a killable kicad-cli starts in its own process group, and the whole group is
     killed (`kill_and_wait`). `libc` is now a Unix dependency of `copperpour-core`; the workspace
     already used it.
   - Test: `a_kill_on_timeout_reaches_the_children_of_a_wrapper`. It failed with the process group
     switched off.
   - On Windows this would need a job object. It is recorded in `docs/BACKLOG.md`.
2. **A failed kill, or a process that had not exited within the 5 s wait, still read "was
   stopped".** Fixed: `CliTimedOut` now says what became of the process:
   - `Stopped`;
   - `KillUnconfirmed`, whose message says the process may still be running and its folder may be
     left behind;
   - `LeftRunning`, for calls on the user's own files.

   The run that does not kill now returns `CliTimedOut` with `LeftRunning` too. Before, it returned
   a text error with tokio's `Elapsed` behind it.
3. **A cancelled call sends the kill but does not wait.** On Windows the temporary folders can then
   be left behind. Recorded in `docs/BACKLOG.md`; not changed here.
4. **When reading kicad-cli's output failed, the process was dropped without the wait.** Fixed: it
   is killed and waited for, as on a timeout.
5. **One timeout did not stop the later exports of the same board.** The drill and position exports
   each waited their own 600 s; the worst case was about 40 minutes.
   - Fixed: after a Gerber or drill export of the board runs past its limit, the later exports of
     that board are skipped. Each skipped export gets a warning naming the reason, and the package
     is reported incomplete.
   - This applies to the user's board as well as the snapshot. On the user's board it also avoids
     starting further kicad-cli processes beside the one left running.
   - The BOM, which reads the schematic, still runs.
   - Test: `exports_after_a_timed_out_board_export_are_skipped`. It counts the kicad-cli
     invocations, and failed with the skip switched off.
6. **A Gerber export makes one temporary file per layer in the system temporary folder, so a kill
   can leave one.** Added to the backlog entry on files a kill leaves.
7. **The kill tests used a 500 ms limit.** Under load the kill could arrive before the fake wrote
   its pid. They now use 2 s.

Found while fixing 2: the routing tool's check of a candidate board recognised a DRC timeout only by
tokio's `Elapsed`. Its DRC runs on a private copy, whose timeout has been a `CliTimedOut` since the
merge with Copperpour `main`. So a timed-out candidate DRC was reported as a failure that a re-check
might fix, not as one that would time out again.
- Fixed: `is_timeout` in `pcb_routing.rs` also recognises `CliTimedOut`.
- Test: `a_timeout_is_recognised_through_the_error_chain`, extended. It failed without the fix.

The reviewer found nothing in these areas:
- the pipes after a kill;
- zombie processes;
- two manufacturing calls at once;
- the test-only limit, which is compiled only into tests and is tied to one task;
- `cli_arg` on Windows paths with unpaired surrogates;
- paths beginning with `-`, which kicad-cli 10.0.7 refuses as before;
- the package's report of a partial export, which is marked incomplete with "Do not upload".

## Review 3 (intent and liveness) and fix pass 3

The reviewer measured on kicad-cli 10.0.7, with `HOME` pointed at a scratch folder:
- **M1, the lock file.** kicad-cli holds `~<project>.kicad_pro.lck` for the whole run. The file
  holds only the user and host name, with no process id.
- **M2, a later kicad-cli.** A later kicad-cli ignores a stale lock, and does not remove it. When
  KiCad has the project open, the lock is KiCad's, and kicad-cli creates none.
- **M3 and M4, KiCad.** KiCad opens a project with a stale lock without asking. With another KiCad
  instance running, it asks once: "already open by … Open Anyway / Cancel".
- **M5 and M6, closed pipes.** A kicad-cli whose output pipes are closed dies of SIGPIPE at its next
  line of output. This was measured through the server's own pattern for calls on the user's files
  (`timeout(child.wait_with_output())`): the jetson Gerber export died after writing 1 of 38 files,
  and left the lock.

### The kill rule, decided

**Finding F1 (high).** On the user's files, the error said kicad-cli was "left running, because
stopping it would leave the project's lock file behind". For any kicad-cli still printing progress
this was false. Dropping the call closed its pipes, so it died at its next line: at a moment nobody
chose, leaving the lock and a partial output.

**Finding F2 (high).** The rule's premise does not hold:
- a stale lock costs at most one "Open Anyway" dialog (M3 and M4);
- a kicad-cli that never exits holds the same lock without a limit, and nothing reports it.

That is a state whose only exit is a person who finds and kills the process (Rule B).

Three options were weighed:
- (a) keep the rule and make it true, by reading the pipes in a background task;
- (b) kill on the project too, and remove the lock if it did not exist before the run;
- (c) kill on the project too, and leave the lock in place.

The first recommendation was (b). The second opinion, asked independently, recommended (c), for three
reasons:
- (b) deletes a file in the user's project that the tool did not write, against the reliability
  contract's rule to preserve unrelated content;
- (b) has a race: KiCad opening the project during the run writes a lock with the same contents,
  which the check cannot tell apart from kicad-cli's;
- the gain of (b) is removing one dialog.

That argument was accepted, so the two opinions now agree on (c). A measurement settled the one
refinement the second opinion left open: SIGTERM makes kicad-cli exit at once, but it still leaves
its lock, and SIGINT is ignored. So SIGTERM before SIGKILL would gain nothing.

Fixed (`run_cli_owned`):
- **Every kicad-cli is killed.** Past its limit, it is killed with its process group on Unix, and
  waited for, whether it works on a private copy or on the user's files. A cancelled call kills it
  too.
- **`LeftRunning` is gone.** On the user's files, the error says that files kicad-cli was writing
  may be incomplete. It also says that its lock file may remain, what that does, and when it can be
  deleted. The lock is not removed.
- **`CliRun` and the `_on_private_copy` functions stay.** They now choose only what the error says
  about the user's project.

Tests:
- `a_timed_out_kicad_cli_on_a_live_project_is_killed_and_reported` replaces the test that asserted
  the opposite;
- `a_kicad_cli_still_writing_output_is_stopped_and_reported` covers a fake that keeps printing, the
  case F1 found;
- `exports_on_the_project_leave_a_timed_out_kicad_cli_running`, which pinned the old rule (finding
  F10, Rule A), is removed.

With the kill disabled, both new tests failed.

### Other findings

- **F3. The backlog item "A kicad-cli that never exits on a live project runs on with nothing
  reporting it" is closed** by this decision, with the measurements written into it.
- **F4. The skip warning always said "the Gerber export" timed out, even when the drill export
  had.**
  - Fixed: it names the export that timed out.
  - Test: `the_skip_names_the_export_that_timed_out`, in which the Gerber export fails at once and
    the drill export hangs.
- **F5. `next_steps` said "Resolve every warning and export again", which leads into the same
  timeout.** Fixed: after a timeout it names the export, says a retry will probably time out again,
  and suggests running the export outside Copperpour or opening the board in KiCad.
- **F6. The BOM still runs after a board export times out.** This is kept, since it reads the
  schematic, not the board. Review 2's entry above said that skipping "avoids starting further
  kicad-cli processes beside the one left running". Since this decision, no kicad-cli is left
  running.
- **F7. One manufacturing call can still occupy a stdio server for up to about 40 minutes**, if
  every export finishes just under its limit, with no progress reported. After a timeout this is
  now about 20 minutes. Not changed; it is covered by the backlog item "The stdio transport does not
  read stdin during a call".
- **F8. A separate process group stops a terminal's Ctrl-C reaching kicad-cli.** Added to the
  backlog entry on what a kill can leave.
- **F9. No migration note covered the changes callers can see.** Added:
  `docs/api-migrations/kicad-cli-timeouts-stop-the-process.md`. It covers:
  - the new timeout text;
  - the skipped exports and their warnings;
  - the routing check;
  - the DRC refusal.
- **F11 (Rule A).**
  - `only_the_snapshot_board_is_exported_as_a_private_copy` now says what the choice changes,
    namely the error text.
  - `the_skip_names_the_export_that_timed_out` says when skipping would be wrong: a stall from which
    a later export would recover. That is unlikely, since the 85 MB jetson demo exports its Gerbers
    in about 8 s against a 600 s limit.
  - The compile-time check that only the private-copy run kills is gone with the rule.

## As shipped, against the backlog items

Planned:
- the manufacturing exports on the staged snapshot use the private-copy runner;
- `run_drc` gives an error instead of a panic on a path that is not UTF-8.

Shipped:
- **Every kicad-cli call that runs past its limit is killed and waited for**, with its process group
  on Unix. This covers the snapshot exports, and, after review 3, calls on the user's own files too.
  The `CliTimedOut` error says whether the process was seen to exit. On the user's files it also says
  that outputs may be incomplete and that the project's lock file may remain. This closes the further
  backlog item "A kicad-cli that never exits on a live project runs on with nothing reporting it".
- **The manufacturing package stops after a board export times out.** Later exports of the same
  board are skipped, with warnings naming the export that timed out and a `next_steps` that does not
  suggest a plain retry.
- **Path arguments.** Every path argument in `cli.rs` goes through `cli_arg`, which returns an error
  naming a path that is not UTF-8. `drc::run` refuses such a board before any live save.
- **Routing check.** The candidate check of the routing tools recognises a kicad-cli timeout on its
  private-copy DRC. It had missed that since the merge with Copperpour `main`.
- **Migration note:** `docs/api-migrations/kicad-cli-timeouts-stop-the-process.md`.

Not shipped, recorded in `docs/BACKLOG.md`:
- files a kill can leave: a temporary settings file, a per-layer temporary file, and kicad-cli
  running on after a Ctrl-C that kills the server;
- a cancelled call not waiting for the kill, and the kill of a wrapper's child processes on Windows.

Commits:
- `2a128737`: implementation;
- `243d2b9a` and `c9ffa91b`: review 1;
- `92dd37b7`: review 2;
- `0ee2843b`: review 3.

Gate (`logs/gate-snapshot-exports-utf8.summary`): 3,839 passed, 0 failed, 118 ignored,
`home-untouched` PASS. The ignored live test `legacy_footprint_is_upgraded_by_kicad_cli` passes on
kicad-cli 10.0.7.
