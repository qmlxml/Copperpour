### kicad-cli past its time limit is stopped; the manufacturing package skips later board exports (minor release)

Every tool that runs kicad-cli now stops it, and waits for it, when it runs past its time limit
(600 s for most calls). Before, a call on the user's own files left kicad-cli running. But a
kicad-cli still printing progress then died at its next line anyway, and one that never exited ran
on without a limit.

The timeout error now reads "kicad-cli did not finish within N s and was stopped". Two cases add to
it:
- **On the user's project:** the error adds that files kicad-cli was writing may be incomplete, and
  that its lock file `~<project>.kicad_pro.lck` may remain beside the project. KiCad may then ask
  before opening the project; the file can be deleted when no KiCad has the project open.
- **When the process was not seen to exit within 5 s:** the error says instead that it may still be
  running.

The old text was "kicad-cli timed out after 600s". Callers that matched it should match "did not
finish within".

`export_manufacturing_package`: when the Gerber or drill export of the board times out, the later
exports of that board are not started.
- Each skipped export gets a warning that starts with "<export> skipped:" and names the export that
  timed out, for example "Drill export skipped: the Gerber export of this board did not finish
  within kicad-cli's time limit".
- The BOM, which reads the schematic, still runs.
- The package is incomplete. `next_steps` says that exporting again will probably time out again.

The candidate check of the routing tools now reports a timed-out DRC on its private copy as one that
will time out again. Before, it said a re-check might succeed.

`run_drc` and `get_drc_violations` refuse a board path that is not valid UTF-8 as an invalid
argument on `board`, before any refill or save. With `sync_live_board`, such a path used to be
reported as an uncertain outcome after KiCad had saved. A path given through MCP is always valid
UTF-8, so only paths the server builds itself can reach this.
