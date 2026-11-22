### New `simulation` toolset, error kind and settings (minor release)

New toolset `simulation` with two tools: `check_simulation_readiness` (reports whether a schematic
can be simulated, and why not, without running it) and `run_simulation` (runs one analysis in an
isolated `copperpour sim-worker` process with ngspice and returns compact results in the shared
`outcome` envelope). New error kind `simulation_failed`, with `stage` and `reason`. `run_simulation` refuses with `reason: sheet_hierarchy_invalid` a sheet that is missing, unreadable, named in a way that cannot be resolved, part of a cycle, or different from the sheets kicad-cli loaded; a copied sheet that still names a project sheet; and a design past the walk's limits (10,000 sheet files, 1 GB of sheets, a project file over 16 MB or not a regular file). `check_simulation_readiness` reports the same problems as a failed `netlist_export` check.
`get_installation_info` gains an `ngspice` block (library path, version, code models). New
configuration keys: `ngspice_library`, `ngspice_code_models_dir`, `ngspice_allow_digital_models`
and `ngspice_model_dirs`. A stopped run's `stopped` object may carry `node` (ngspice 44) or
`instance` (ngspice 47) naming where the analysis failed. Results list parts the schematic marks
"exclude from simulation" (on the symbol, by the older symbol fields `Sim.Enable` "0" or
`Spice_Netlist_Enabled` "N" that KiCad 10 still honours, or on a sheet instance that holds it) in
`circuit.excluded_in_schematic`, and any other part with no line in KiCad's SPICE netlist, for which
Copperpour found no flag (cause not known), in `circuit.not_in_spice_netlist`; either makes the circuit
read `modified`. The readiness report lists both and,
for `not_in_spice_netlist`, adds a warning of that code; neither list changes `ready`. A sheet file
whose flags could not be read is named under the warning `sheets_not_read`, in both tools. The run
tools list every part; the readiness report bounds its lists by `limit`. Results may carry the warnings
`excluded_in_schematic`, `not_in_spice_netlist`, `sheets_not_read`, `testbench_elements_added`,
`control_block_dropped` and `schematic_open_in_editor`. Nothing existing changes; callers need
no action.
