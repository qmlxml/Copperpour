# Backlog — deferred work recorded during the fork merge

Each entry names where it was found, what is wrong, and the condition that closes it.

## Live schematic editor (plan step 3, `docs/LIVE_EDITOR.md`)

- **Ten known defects in the Windows-only live editor** (review 2 of step 3; listed in
  `docs/LIVE_EDITOR.md`, "Known defects"). Two can lose design data without any error. The feature is
  off unless `COPPERPOUR_LIVE_EDITOR` is `1`, `on` or `true` (owner ruling 2026-10-31). Closing condition: each defect
  fixed and tested by hand on a Windows build with KiCad 10's Schematic Editor open, on a named
  machine, with the result recorded in `docs/development/`.
- **~~No Windows CI job.~~ Corrected 2026-11-01:** Copperpour's CI `check` job runs
  `cargo check --workspace` and the unit and integration tests on `windows-latest` as well as Linux
  and macOS (`.github/workflows/ci.yml`, job `check`, matrix `os`), which compiles the Windows-only
  module. It runs only on a push to `main` or a pull request into `main`
  (`ci.yml` lines 3-7), and only once Actions is enabled on the fork; pushing `integration` alone runs
  nothing.
- **~~Windows build not checked.~~ Done 2026-11-01**
  (`docs/development/2026-11-01-09-Windows_CI_fixes.md`): the Windows job passes on pull request #1
  (first in CI run 41329352599, and on every run since, latest 41331483665), after fixing a
  test-only compile error and 18 Windows test failures. `crates/copperpour/src/live_editor.rs`,
  adapted at the merge, compiles in that job (`cargo check --workspace`, from the first run on); it
  is still not compiled locally, since `cargo check --target x86_64-pc-windows-gnu` needs the MinGW
  C compiler for `nng-sys`. Owner ruling 2026-11-01: check it through GitHub CI (push `integration`, enable
  Actions on `qmlxml/Copperpour`, open a pull request from `integration` into the fork's `main`), not
  a local MinGW install. Closing condition: the Windows job of that run passes.
- **Annotation does not consult the live-editor hook** (`sch_annotate`), so it is refused while the
  editor is open. Closing condition: decided whether it should, and done or documented as intended.

## SES import and DRC (plan steps 2 and 2b)

- **The keep-the-import path of `apply_specctra_ses` is not tested end to end** (needs a kicad-cli
  that fails during a live import with the KiCad editor running). Closing condition: a live test.
- **The live test `specctra_live_undo_test` has not been run since step 2b**; it needs KiCad and
  Freerouting. It now asserts that IPC item IDs appear in the saved candidate, the assumption the
  introduced/preexisting split rests on. Closing condition: run once and passed.
- **~~Plain `run_drc` reports zero unconnected items without saying that the project set the check to
  "ignore".~~ Fixed 2026-11-21** (`docs/development/2026-11-21-05-DRC_ignored_unconnected_check.md`):
  the shared DRC runner reports the category as unchecked with a diagnostic, for every DRC caller.
- **~~A project's DRC waivers should be shown, not hidden or blocking.~~ Fixed 2026-11-22**
  (`docs/development/2026-11-22-00-DRC_waived_unconnected_items.md`) for unconnected items. When the
  project sets the check to "ignore", the shared DRC runner counts them in a second run on a private
  copy with the check at "error", and reports them as waived warnings. `validate_for_manufacturing`
  gives NEEDS REVIEW for waived or warning-level unconnected items. A failed second run leaves the
  category unchecked. Live tests cover "ignore"; "warning" is covered by a unit test through the
  tool with a fake kicad-cli. Other ignored checks and excluded items remain in the next entry. The
  author closed this entry on that reduced condition, with exclusions moved to the next entry
  (and later given their own entry, fixed 2026-11-22, below); the
  closing condition had asked for live tests at "warning" and with exclusions as well.
- **~~Other DRC checks set to "ignore" give zeros that look checked.~~ Fixed 2026-11-22**
  (`docs/development/2026-11-22-02-DRC_ignored_checks.md`): every DRC response names the checks
  kicad-cli skipped, from its report's `ignored_checks`, in `ignored_checks`. In the readiness
  check and the design review, an ignored check that finds connections differing from the schematic
  (`shorting_items`, `tracks_crossing`, `net_conflict`, `missing_footprint`, `extra_footprint`,
  `duplicate_footprints`, and `clearance`) gives NEEDS REVIEW or NEEDS ATTENTION; others are shown
  only. The SES evidence is not called clean when a check that reports shorts was skipped.
  Measured on kicad-cli 10.0.8.
- **A clearance finding at distance 0 between two nets is a short, but is treated as a tolerance**
  (review 3 of `docs/development/2026-11-22-02-DRC_ignored_checks.md`): an open clearance finding
  below error severity, or an excluded one, gives no circuit issue. For the measured shape, a track
  over a zone of another net, `tracks_crossing` is reported too and gives the issue; a short
  reported only through `clearance` has not been measured. Telling these apart needs
  KiCad's description text, since the JSON has no distance field. Closing condition: such findings
  give NEEDS REVIEW, or a recorded decision.
- **Whether `hole_clearance` can be the only report of a short is not measured** (same review). A
  hole of one net through copper of another may be reported as `hole_clearance` or as
  `shorting_items`. Closing condition: measured, and the check added to `SHORT_CHECKS` if it can.
  Attempted 2026-11-22 on kicad-cli 10.0.8: a via of net 4 or net 3 placed on a net-2 track of
  ecc83 is given net 2 when KiCad loads the board, so it is reported only as `via_dangling`, with
  no short, under every combination of `shorting_items`, `clearance`, `hole_clearance` and
  `tracks_crossing` ignored. A measurement needs a via kept on its own net by copper on the other
  layer (a track of that net ending at the via), so that two nets really meet at the hole.
- **~~Excluded DRC items vanish from every report.~~ Fixed 2026-11-22**
  (`docs/development/2026-11-22-01-DRC_excluded_items.md`): DRC asks kicad-cli for excluded
  findings (`--severity-exclusions`), keeps them out of the open counts, and reports them in
  `excluded_items`: counted, grouped by rule and severity, and listed with the user's comment up to
  a limit. Measured on kicad-cli 10.0.8.
- **An `excluded_items.count` of 0 is not confirmed by kicad-cli** (review 1 of
  `docs/development/2026-11-22-01-DRC_excluded_items.md`, found by reading the report format, not
  measured): kicad-cli's report names the
  severities it included in `included_severities`, and the parser does not check that it contains
  `"exclusion"`. A kicad-cli that accepted the flag and reported nothing for it would give an
  empty list that looks checked. `scripts/measure_drc_exclusion_flags.py` checks this by hand after
  an upgrade. Closing condition: the parser reports the exclusions as unchecked when the key lacks
  `"exclusion"`, or a recorded decision. The same report's `ignored_checks` key closed the entry on
  other ignored checks above.
- **A DRC exclusion that matches no finding is reported nowhere** (review 3 of
  `docs/development/2026-11-22-01-DRC_excluded_items.md`, measured on kicad-cli 10.0.8): kicad-cli
  says nothing about a stale key and leaves the project file as it is. Low: the outcome is safe,
  since a finding whose item moved comes back open. Exact keys cannot be rebuilt reliably, because
  the marker position is not the item position for courtyards and clearances, so a count is the
  measurable form. Closing condition: the response gives the number of `drc_exclusions` entries
  that matched no finding, or a recorded decision.
- **Open warning-level design-rule violations give READY with no issue** (review 3 of the same
  step, measured: 169 on cm5_minima). Only unconnected items and findings of the circuit checks
  at warning severity give NEEDS REVIEW, so the readiness check treats warnings unevenly. Predates this step. Closing condition:
  a recorded decision on warnings, or an issue for them.
- **`validate_for_manufacturing` cannot show READY for a board designed without a schematic**
  (step 2 review 3). Closing condition: an opt-out argument, or a decision that it is intended.
- **~~`run_drc` panics on a non-UTF-8 board path.~~ Fixed 2026-11-21**
  (`docs/development/2026-11-21-00-Snapshot_exports_and_UTF8_paths.md`): every kicad-cli call in
  `cli.rs` now returns an error naming a path that is not valid UTF-8. Some exports used to pass an
  empty argument instead, and the simulation netlist export passed a lossy copy of the path.

## kicad-cli processes (plan step 4)

- **~~A kicad-cli that never exits on a live project runs on with nothing reporting it.~~ Fixed
  2026-11-21** (review 3 of `docs/development/2026-11-21-00-Snapshot_exports_and_UTF8_paths.md`):
  every kicad-cli past its limit is now killed, with its process group on Unix, and waited for. On
  the user's project the error names the lock file the kill can leave and says that outputs may be
  incomplete. The lock is not removed, because KiCad may have written one with the same contents
  during the run. Measured on kicad-cli 10.0.7:
  - the lock holds only the user and host name;
  - a later kicad-cli ignores it;
  - KiCad opens the project without asking, or, with another KiCad instance running, asks once
    ("Open Anyway");
  - SIGTERM does not make kicad-cli remove its lock.
- **~~Manufacturing exports on a staged snapshot are not killed on timeout.~~ Fixed 2026-11-21**
  (`docs/development/2026-11-21-00-Snapshot_exports_and_UTF8_paths.md`): the Gerber, drill and
  JLCPCB position exports on the snapshot use the private-copy runner.
- **A kicad-cli killed on timeout can leave a temporary file in the user's KiCad settings folder**
  (review 1 of `docs/development/2026-11-21-00-Snapshot_exports_and_UTF8_paths.md`). kicad-cli 10.0.7
  writes `~/.config/kicad/10.0/kicad_common.json` through `kicad_common.json.kicad-save-<pid>-0`
  and then renames it (seen with strace). A kill between the two leaves the temporary file; the
  settings file itself is not damaged. Two such files from 12 and 15 November were found in that
  folder, with their origin unknown. This applies to every call, since every call past its limit is killed. A Gerber export also
  creates and deletes one temporary file per layer in the system temporary folder (read from
  strace, review 2 of the same log), so a kill during a layer can leave that file too. Since
  kicad-cli is in its own process group, a Ctrl-C to a server run in a terminal does not reach it.
  kicad-cli ignores SIGINT anyway (measured), so this matters only for a wrapper script that would
  stop on it: if the server then dies without running its cleanup, the wrapper's kicad-cli runs on,
  and a private copy it works in is not removed (review 3). Closing
  condition: the runner removes the files of the process it killed, or a recorded decision
  to leave them.
- **A cancelled MCP call sends a kill to kicad-cli but does not wait for it** (review 2 of
  `docs/development/2026-11-21-00-Snapshot_exports_and_UTF8_paths.md`). The HTTP transport drops the
  call when the client disconnects. The kill then goes to kicad-cli, and on Unix to its process
  group, and any temporary folders are removed at once. On Linux this does no harm. On Windows the
  process may not have ended yet, so the folders can be left behind with nothing reported,
  including a `.konnect-export-*` folder in the user's output folder. On Windows the kill also
  reaches only the started process, so a wrapper's children would need a job object. Closing
  condition: the drop path waits as the timeout path does, and Windows kills the job.
- **~~Other tools still run kicad-cli on the user's project and so create `<project>.kicad_prl`
  there.~~ Decided 2026-11-21** (`docs/development/2026-11-21-04-kicad_prl_decision.md`): they stay
  on the project, as one named exception in `docs/RELIABILITY_CONTRACT.md` ("Named exception:
  kicad-cli on the user's project"), which lists them. A tool moves onto a copy only when an exact
  per-call check shows the copy gave the project's answer, and the copy removes a write the tool
  does not already make. `run_erc` was tried on a copy and given up
  (`docs/development/2026-11-21-02-ERC_on_a_copy.md`).
- **A model include on a network location is touched before it is refused** (review 2 of the Windows
  CI fixes, `docs/development/2026-11-01-09-Windows_CI_fixes.md`; existed before). The include
  check refuses a path written as a network location, but a mapped network drive (`Z:\m.lib`), or a
  symbolic link inside the project pointing to a share, passes it: `search_path` candidates are
  tested with `exists()` and `canonicalize` before the allowed-folder check, so Windows opens an SMB
  connection, possibly sending the user's credentials, before the include is refused. Closing
  condition: the allowed-folder check runs before any file-system access to the candidate, or the
  limitation is stated in the simulation documentation.
- **On Windows, `..` in a model path can name a different file than KiCad's** (review 3 of the
  Windows CI fixes). Copperpour applies `..` to the resolved project folder (`join_relative` in
  `simulation/flatten.rs`), as Unix does; KiCad on Windows applies it to the folder as opened. For a
  project opened through a junction or a `subst` drive, `${KIPRJMOD}/../shared/m.lib` then names
  another file, or none. Not a safety problem: the allowed-folder check runs on the result. Closing
  condition: `..` applied to the project folder as opened, or the difference documented for users.
- **A project on a network share cannot simulate with relative model files** (review 2 of the
  Windows CI fixes; existed before). The snapshot writes model paths under the project folder, which for a project on a share
  or a mapped drive is `\\server\share\…`, and the include check refuses every such path.
  Closing condition: an include under the project's own folder is accepted, or the limitation is
  documented.
- **On Linux and Windows, deck vetting is the only barrier against a schematic's SPICE text running
  commands.** macOS also drops the worker's right to start processes (`RLIMIT_NPROC`); that cannot
  be used on Linux (threads count against it) and nothing replaces it. Measured on Linux: ngspice
  runs a `.control` `shell` command when nothing else stops it. Closing condition: a second barrier
  on Linux (for example a seccomp filter that refuses `execve`/`execveat`, and possibly Landlock for
  file reads) and on Windows (for example a job object limited to one process), each tested.
- **No total limit on kept simulation results.** Twenty runs per project, each up to `max_raw_bytes`
  (256 MiB default, 1 GiB maximum), with no limit across projects; runs for deleted or moved
  projects are never removed. Closing condition: a total limit or a cleanup of runs whose project
  no longer exists.
- **The server reads a whole results file into memory** (up to 1.25 GiB) before parsing it.
  Closing condition: a streaming or bounded read.
- **The worker's own stdout/stderr file (`worker.out`) has no size limit** (the engine log is capped
  at 4 MiB). Closing condition: a cap.
- **A `filesource` reading `/dev/zero` spins until the worker's deadline**, reported only as
  `timed_out`; with the stdio transport this blocks other tool calls for the whole budget. Part of
  the known limit Q17 (data files named in a deck). Closing condition: data-file paths vetted like
  includes, or the cause named in the error.
- **An `.op` analysis cannot be halted early**: it has no pause point, so it runs until the worker's
  own deadline (the budget plus a grace period). Moved here from `docs/SIMULATION_NOTES.md` (known
  open items) by review 3 of step 4. Closing condition: an earlier stop, or the cause named.
- **A code-model path is placed inside an engine command** (`codemodel '<path>'`), against the
  contributor's own recorded rule; the quoting is untested for `$`, `{`, backticks and Windows
  backslashes. Closing condition: tested, or the path passed another way.
- **Between the include size check and the read a file could be swapped** past the 64 MiB inline
  limit. Closing condition: read with a bound instead of checking first.
- **~~The simulation's private copy (`simulation/snapshot.rs::take_snapshot`) resolves sheets
  differently from the netlist summary's walk (review 3 of
  `docs/development/2026-11-03-00-Netlist_summary_on_a_copy.md`). Measured on pic_programmer with a
  second top-level sheet listed in the project file: the copy omits that sheet while copying the
  project file that lists it. kicad-cli gave 130 components, with the root sheet's parts listed
  twice, against 68 on a copy holding every sheet. The SPICE deck then holds both `U1` and `U1#1`.
  By reading, it also does not expand text variables in sheet file names, copies a file reached
  through a linked folder under its resolved path, refuses `../` sheets, and fails on a missing
  sheet.~~ Fixed 2026-11-21** (`docs/development/2026-11-21-01-Shared_sheet_walk.md`). Both now use
  one walk, `sheet_copy::sheet_hierarchy`, and the simulation also compares its sheets with the
  ones kicad-cli says it loaded. On the four differences:
  - text variables are expanded;
  - a file reached through a linked folder is copied under the path the sheet names, and judged
    inside the project by either its written or its resolved path;
  - a `../` sheet is still refused when it is outside the project, by design;
  - a missing sheet is refused, as before.

  Measured with the `power_rail` test schematic as the second sheet: 64 components on the project
  and on the copy; with the top-level sheets switched off, the copy gave 125.

- **With a root schematic that is a symbolic link to a file in another folder, the simulation
  rewrites `Sim.Library` paths against the linked file's folder**, while the sheets and the project
  file are taken from the folder the link is in (review 1 of
  `docs/development/2026-11-21-01-Shared_sheet_walk.md`; read, not measured). kicad-cli on the project
  would resolve them against the link's folder. The deck check's allowed folders
  (`simulation.rs`, `project_dir`) are resolved the same way as the rewrite, so changing one alone
  would make them disagree. Closing condition: both use the folder the link is in, with the Windows
  include check (`a_rewritten_model_path_passes_the_include_check`) still passing.

## Freerouting (plan step 5)

- **No progress over the HTTP transport.** The contribution broadcast progress to every open GET
  event stream (other clients received it); that was removed when merged. Closing condition:
  progress sent on the POST request's own response stream, as the MCP Streamable HTTP
  specification describes.
- **Freerouting's log is looked for only where Freerouting keeps it on Linux** (or at
  `FREEROUTING_LOG`), so on macOS and Windows unrouted connections are never counted and
  `optimize_seconds` never takes effect. Closing condition: the log location on each platform, or a
  count taken from the SES itself.
- **~~Building the Freerouting command in a unit test creates `~/.local/state/freerouting`.~~** Fixed
  2026-11-01 by the test-home isolation: the test now writes under the tests'
  shared directory (by default `target/copperpour-test-home`).

- **A slow snapshot download during optimisation ends the whole route** (no missed-poll tolerance on
  `download_running_output`), deleting the temporary SES; and a job that completes between the
  status poll and the download is labelled `OPTIMIZATION_STOPPED` and cancelled. Closing condition:
  the same tolerance as the status polls, and the final state read after the download.
- **The stdio transport does not read stdin while a tool call runs**, so a client that disconnects
  or sends `notifications/cancelled` is not noticed; a routing call then runs to its overall
  timeout (up to 86,400 s) with nothing reported. Predates this work. Closing condition: stdin read
  during calls, with cancellation honoured.
- **The temporary `.konnect-*.tmp.ses` is left behind** when a routing call is dropped, or on a read
  or parse failure in `route_local`. Closing condition: removed on every exit.
- **Two concurrent routing calls share Freerouting's fixed ports and log file**; a log rollover (at
  50 MB) by one loses the other's lines. Closing condition: per-call ports and log.
- **The bottom-side CPL formula has no bottom-side observation behind it.** Bottom-side parts with a
  non-zero correction are now listed for review (plan step 5, review 2). Closing condition: a
  bottom-side observation per rule, recorded in the policy.

## Schematic sheets and templates (plan step 6)

- **No response field says a sheet's position or size was snapped to the grid**, and snapping only
  the size of an off-grid sheet leaves its right and bottom edges off the grid. Closing condition: a
  `snapped` field, and all four edges on the grid.
- **`apply_template` wires pins by reference name**, so a `ref_start` that collides with an existing
  part also wires that part's pins. Closing condition: the refusal of a colliding `ref_start`, or
  wiring by the placed instances' UUIDs.
- **~~`export_netlist_summary` with `schematic_scope: "hierarchy"` runs kicad-cli on the live
  project.~~ Fixed 2026-11-03** (`docs/development/2026-11-03-00-Netlist_summary_on_a_copy.md`): it
  created a `.kicad_prl` file there (measured). kicad-cli now runs on a private copy of the sheets
  and the project file, and is killed if it runs past its timeout.
- **The hierarchy summary on a copy can differ where a field uses `${FILEPATH}` or `${VCSHASH}`**
  (review 1 of `docs/development/2026-11-03-00-Netlist_summary_on_a_copy.md`; not measured): kicad-cli
  resolves them against the temporary copy, which is outside any git repository. Closing condition:
  measured on a design that uses them, and either the values matched or the difference reported.
- **The hierarchy summary matches pins to parts by reference alone**, so two parts with the same
  reference (unannotated `R?`) give the second `pin_count: 0`. Closing condition: matched by the
  netlist's sheet path as well.
- **Moving an off-grid sheet keeps its pins' offsets along the edge**, so those pins stay off the
  grid. Closing condition: pins snapped with the sheet.
- **Sheet pins are not put on the grid**: `add_sheet_pin` and `edit_sheet_pin` with `side` alone do not
  snap a pin's place along the edge, while `add_wire` snaps to 1.27 mm and cannot reach it. Closing
  condition: pin positions snapped or refused off the grid.
- **A pooled global-rail verdict does not list what it covered**: per-sheet results still show the
  findings the pooled top level removed, and a rail judged fine has no record of which sheets
  supplied it; rails are pooled by name, so a rail named differently on two sheets is not pooled.
  Closing condition: a pooled `rail_coverage` with its sources.
- **`apply_template` has no dry run**, so `joined_existing_nets` (template nets that joined existing
  nets of the same name, e.g. a 6 V `VIN` joining a 24 V `VIN`) is first seen after the labels are
  written, and undoing the join is by hand. Closing condition: a preview call that reports the
  joins before anything is written (owner review of overnight decision 13, 2026-11-01).
- **`f517fd8` and `d2961f4` from wilfredo-a14/agent-hub are not merged** (activity reporting to,
  and editor control of, a modified KiCad build). Owner ruling 2026-11-01, with a plan agreed by two
  models: measure first, with stock KiCad 10.0.7 running and a board open, whether KiCad answers
  `GetActiveLayer`, `SetActiveLayer`, `GetVisibleLayers`, `SetVisibleLayers` and `RunAction`
  (`common.Control.zoomFitScreen`); correct `tool-directory.md`'s `set_active_layer` row or the tool
  by the result. Only if they are handled: a new narrow implementation (not a cherry-pick) of
  `set_active_layer` (same name; refusal kept when KiCad answers unsupported; migration note),
  `set_layer_visibility` (the fork's arguments) and `run_editor_action` (PCB editor, fixed list of
  actions that open no dialog), with the full review cycle. Never taken: the activity reporting,
  `activity-hook`, the custom IPC messages, the dispatch-path and live-editor changes, `d2961f4`.
  Revisit the rest if the owner adopts the modified KiCad build.
  **Measured 2026-11-01** on stock KiCad 10.0.7 (Arch package) with the pic_programmer demo, by the
  ignored test `stock_editor_command_probe` in `crates/copperpour-ipc/src/client.rs`:
  `GetActiveLayer` and `SetActiveLayer` are handled, and a change reads back (3 → 34 → restored), so
  `tool-directory.md`'s claim that the stable protocol has no supported active-layer mutation is
  wrong; `RunAction` `common.Control.zoomFitScreen` is handled (`RAS_OK`). **`GetVisibleLayers`
  fails an internal KiCad assertion** (`ToProtoEnum<PCB_LAYER_ID>`, a visible layer with no protocol
  value), opens one modal dialog per such layer and blocks every later command until a person closes
  them. Outcome per tool:
  - `set_active_layer`: implemented 2026-11-01
    (`docs/development/2026-11-01-07-Set_active_layer.md`). Closed.
  - `set_layer_visibility`: not implemented on KiCad 10.0.7, because reading the visible layers can
    leave KiCad waiting for a person (Rule B); reported with a proposed fix as KiCad issue #25967
    (`docs/upstream/`).
    Closing condition: a KiCad release in which `GetVisibleLayers` no longer asserts.
  - `run_editor_action`: not implemented (decided 2026-11-01, 2 models agree): `RunAction` returns
    only a status, so view actions, the only ones measured safe from dialogs, give an LLM caller
    nothing it can see; the tool name would be permanent public API promising more than a fixed list
    provides; and `editor_navigation.rs` already excludes raw `RunAction` strings by design (#395).
    Closing condition: a tool that needs KiCad to show a result to a person.

- **Sheet files sharing symbol UUIDs** (step 4b): the flags of every sheet file go into one set, so
  if one sheet file is a copy of another under a different name, a flag in one excludes the matching
  part of the other. Closing condition: each part matched only against the file its sheet path
  resolves to, or shared UUIDs reported.
- **Design variants and `exclude_from_sim`** (step 4b): kicad-cli 10.0.7 exports the default variant;
  whether a variant can change a part's `exclude_from_sim` per instance, and so make the flag read
  from the sheet files disagree with the export, is not measured (no demo has variants). Closing
  condition: measured on a schematic with variants.

## PCB sync and library data (plan step 7)

- **A pad's reach ignores a pad-stack offset**: KiCad's IPC `PadStack` and `PadStackLayer` messages
  carry no offset or trapezoid delta, so a pad whose copper is offset from its position is judged by
  a circle around its position. Closing condition: measured on a live board with an offset pad.
- **A library that drops its `zone_connect` clause leaves the board footprint's earlier override in
  place** (KiCad's refresh would reset it to inherited). Closing condition: decided against KiCad's
  behaviour on a live board.
- **Footprint-local coordinates on a back-side footprint are not supported** by the footprint text
  tools (`local` is null, local moves refused) and are converted by rotation alone, without the
  mirror, by Copperpour's footprint graphics tools (`list_footprint_graphics`,
  `set_footprint_graphic_points`; this predates step 7). Closing condition: KiCad's back-side
  transform measured on a live board and applied in both.
- **A net-tie pad name containing white space** is one name to KiCad's DRC but two to KiCad's IPC
  writer (`footprint.cpp` 10.0.7, lines 369 and 3862), so a library refresh of such a footprint would
  never be a no-op. Copperpour follows the DRC reading. Closing condition: measured on a live board, or
  such names refused.
- **`set_pad_net` changes a pad's net without the copper check** the sync applies, so it can make the
  short the sync refuses (predates step 7). Closing condition: the same check, with an explicit
  override argument.
- **No tool lists or deletes an arc track on a live board**, so a sync refused by an arc, by an
  unreadable zone, or by copper whose geometry could not be read can only be cleared in KiCad (the
  refusal says so). Closing condition: `query_traces` and `delete_trace` cover arcs.
- **`kept_zone_connection` is reported only on a planned update**: a footprint whose only difference
  from its library is the zone connection is counted unchanged and not reported. Closing condition:
  reported for unchanged footprints too, or an option to take the library's design-rule overrides as
  KiCad's "Update clearance overrides" does.
- **The sync's readback does not check that net ties were kept**, as it does for models and
  attributes. Closing condition: `net_ties` compared in the readback.
- **~~The IPC paths of this step were not run against KiCad here.~~ Run live 2026-11-01** on stock
  KiCad 10.0.7 with a copy of the pic_programmer demo, through the server binary over stdio:
  `move_footprint_texts` moved R1's reference by 1 mm and the read-back matched; a pad moved off GND
  with `set_pad_net` gave a sync dry run `ready` with `zones_to_refill: ["GND"]` and the
  `zones_need_refill` warning, the apply then `applied`, and after `refill_zones` and `run_drc` with
  `sync_live_board: true` DRC reported 0 errors, 0 unconnected and 0 parity differences (as the
  original demo); `place_component` of `Jumper:SolderJumper-2_P1.3mm_Bridged_Pad1.0x1.5mm` reached
  the saved board with `(net_tie_pad_groups "1, 2")` and `(zone_connect 1)`; a library-refresh dry
  run of that jumper was `noop`, so KiCad's read-back of net ties matches what is written. Not run
  live: `duplicate_component`, `place_array`, an uncertain commit outcome.
- **A stale zone fill after a sync is reported once** (step 7b): the `zones_need_refill` warning is in
  the apply's response only; a later sync returns `noop` and nothing detects a fill left stale, which
  a saved and plotted board then carries. Refilling inside the sync was not chosen (owner ruling
  2026-11-01). Closing condition: a check that reports a fill older than the pads it covers, or a
  recorded decision that the one warning suffices.
- **A pour of a third net under a moved pad is not listed in `zones_to_refill`**, although its
  clearance around the pad can be stale when the old and new nets' netclass clearances differ.
  Closing condition: every zone net whose outline covers a moved pad listed, or this measured as
  harmless on a live board.

## Copperpour upstream (merge with Copperpour `main`, 2026-11-01)

- **Upstream issues found in review 2 of the merge with Copperpour `main`**
  (`docs/development/2026-11-01-10-Merge_Copperpour_main.md`), Copperpour's own code, to report
  there rather than change here: `set_board_stackup` runs its kicad-cli check even when the
  requested stackup equals the board's (`changed` is computed after the round trip);
  `set_erc_severity` reads the project file without the shared document lock, so a half-written
  file fails as a handler error rather than a retryable `conflict`; `text_overlap` takes a reused
  sheet's Reference text from one instance only, and gives a field of spaces a box KiCad does not
  draw. Closing condition: reported upstream, or fixed there.

## Before the first push (owner ruling 2026-11-01)

- **~~Rewrite the commit identity and messages before `integration` is pushed anywhere.~~ Done
  2026-11-01**: rewritten on a copy, checked, and pushed to `qmlxml/Copperpour` (`integration` at
  `b1ac895`, pull request #1 into the fork's `main` for CI); the local branch now matches it, and the
  old history is kept as the local branch `integration-before-rewrite`. Owner
  rulings 2026-11-01: the e-mail `qmlxml@gmail.com` appears only with the name "Vasyl Melnichuk";
  the owner's commits never name AI tools, in messages or in the development documents (product code
  that names a supported MCP client stays); Copperpour's own published commits on `main` are not
  changed. A trial on a copy passed on 2026-11-01 (a first attempt without a range dropped the
  signatures of 473 of `main`'s commits and changed their IDs; the rewrite is now limited to
  `main..integration`). The procedure is a script kept outside the repository, because its search
  patterns name the tools: `~/.local/share/copperpour-publish/rewrite_before_push.sh <repository>
  <work-dir>`. It works on a copy, rewrites author and committer, removes the tool trailers from
  messages, rewords the development documents in every version, adds a commit updating the 82 quoted
  commit IDs, and prints its checks. Since 2026-11-01 this repository's own identity is
  Vasyl Melnichuk. Before each later push: check that the new commits carry that identity and name no
  AI tools.

## Test isolation and state files (found 2026-11-01)

- **~~Tests write into the developer's real state directories.~~ Fixed 2026-11-01**
  (`docs/development/2026-11-01-08-Test_home_isolation.md`): every test binary points its per-user
  directories at `<target>/copperpour-test-home`, and `scripts/gate.sh` fails if anything is written
  to the empty `HOME` it runs with; `every_test_binary_calls_isolate` catches a test file without
  the call under plain `cargo test`, so in CI too. CI runs the empty-`HOME` check on Linux and macOS
  since 2026-11-01 (`scripts/ci_home_untouched.sh`, `docs/development/2026-11-01-11-CI_empty_home_check.md`).
  Remaining: nothing checks that tests leave the real profile untouched on Windows, where per-user
  folders come from the profile, not `HOME`; on Windows `dirs` follows
  `USERPROFILE` for the application-data folders (seen in CI 2026-11-01), but whether the native
  Specctra bridge's directory and kicad-cli's cache are redirected is not measured; the Windows `e2e-kicad` workflow has not been run with the isolation (run it by
  `workflow_dispatch` before a release).
- **A test that skips counts as a pass, and the gate cannot see skips**: `cargo test` hides the
  `SKIP:` output of passing tests (measured: the gate logs before and after the test-isolation change
  hold the same 25 "skip" matches, all test names). No test skips more since that change (read by
  review). Closing condition: skip messages counted by one helper and reported in the gate summary.
- **Document lock files are never removed** (`copperpour-sexp/src/writer.rs:588,613-618`): one empty
  file per distinct document path ever written, so the count grows without limit, slowly in normal
  use. Keeping them is deliberate: deleting a lock file another process holds would let the next
  writer lock a new file while the first still holds the old one. Closing condition: a cleanup that
  takes each file's lock before unlinking it (as `run_registry`'s sweep does for `run/` records), or a
  recorded decision to leave it.

## Custom-shape pads (plan step 1, not merged)

- **Footprints with custom-shape pads cannot be placed** (about 3.9% of KiCad's library). KiCad's
  typed IPC pad stack has `PssCustom` with `custom_shapes`
  (`crates/copperpour-ipc/proto/board/board_types.proto:294`). Closing condition: the footprint's
  primitives translated into `custom_shapes`, tested against real library footprints.
