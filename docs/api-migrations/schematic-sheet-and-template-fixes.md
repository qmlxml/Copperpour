### Sheet grid snapping, `label_orientation`, hierarchy netlist summary, template wiring (minor release)

- `add_hierarchical_sheet`, `edit_sheet` and `move_sheet` snap a sheet's position and size to the
  1.27 mm grid; the response carries the snapped values. A new position of (50, 50) is written as
  (49.53, 49.53); restating a sheet's current position or size, even off the grid, changes nothing.
  Duplicated sheets are offset 20.32 mm (16 grid steps). A coordinate or size beyond ±100,000 mm is
  refused as an invalid argument naming the field.
- `edit_sheet` refuses a resize that would leave sheet pins past the box's edges, naming the pins,
  or would move a pin onto another pin's point; `edit_sheet_pin` refuses a move onto another pin's
  point and a rename to a name another pin of the sheet already has.
- `connect_to_net` and `batch_connect_to_net` accept `label_orientation` (`"horizontal"`, the
  default, or `"along_stub"`).
- `export_netlist_summary` accepts `schematic_scope` (`"file"`, the default, or `"hierarchy"`); a value
  that is not one of those strings is refused. The hierarchy scope runs kicad-cli on a temporary
  copy of the sheets and the project file, so it writes nothing into the project (sheets named by
  an absolute path are not copied; kicad-cli reads them where they are), and its response has
  `warnings`:
  - `sheet_files_missing`: referenced sheet files, including top-level sheets the project file
    lists, that do not exist, are not regular files (a folder, a FIFO, a device), or cannot be
    reached because the path passes through too many symbolic links; their parts and nets are
    absent;
  - `sheet_files_unread`: sheet files that exist but are larger than 256 MB, cannot be read, or do
    not parse, so the sheets they name may be absent;
  - `sheet_file_names_unresolved`: sheet file names using text-variable syntax beyond a plain
    `${NAME}`, or (on Windows) a drive without its root folder or the reverse;
  - `sheet_files_disagree`: sheet files kicad-cli loaded that were not found to copy, or the
    reverse;
  - `project_file_unread`: the project file exists but is not readable JSON;
  - `sheet_files_cycle`: sheets that name a sheet containing them; KiCad loads the repeated sheet
    only once;
  - `not_the_project_root`: the file given is not the project's root schematic and was summarised
    as if it were.

  The `items` of `sheet_files_unread`, `sheet_file_names_unresolved` and `sheet_files_cycle` stop at
  100 entries, followed by one "and N more" entry. The call is refused while 8 earlier reads of
  sheet files are still running (blocked, for example, on a network share that does not answer).

  A project file that is not a regular file or is larger than 16 MB is refused with an error, as is
  a design that reaches more than 10,000 sheet files, whose sheet files hold more than 1 GB in all,
  or whose sheets cannot be read and copied within 300 s.
- `audit_power_rails` judges global power rails on the whole design in a hierarchy review and adds
  `rail_coverage`, `global_rail` and `rail` fields; `(power local)` symbols are not treated as global.
- `apply_template` now wires its connection map instead of returning `connections_to_wire` (removed):
  the response has `connections_made`, `connections_unresolved`, `unconnected_pins` and
  `joined_existing_nets` (template nets the caller did not map in `net_mappings` that already exist in the
  schematic, so the template's parts were joined to them). If wiring fails, the error names the
  parts placed, the placed reference of each template reference, and the nets already written;
  applying the template again would place a second copy.
