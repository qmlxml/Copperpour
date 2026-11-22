# Decision: kicad-cli tools stay on the user's project

Backlog item (kicad-cli processes): "Other tools still run kicad-cli on the user's project and so
create `<project>.kicad_prl` there". Its closing condition allowed "a recorded decision per tool".
This is that decision, for every tool still in the item.

## What running on the project writes

Measured on kicad-cli 10.0.8, in review 3 of `2026-11-21-02-ERC_on_a_copy.md`:
- **`.kicad_prl` created.** On a project with none, `<project>.kicad_prl` is created: 2.3 KB of
  default per-user view settings. KiCad's usual `.gitignore` lists the file.
- **`.kicad_prl` rewritten.** An existing one is rewritten when it was written for another schema
  version. It is also rewritten when it holds a value kicad-cli does not accept, which was
  measured on 10.0.7 in the netlist summary step. The KiCad GUI does the same on save.
- **`.kicad_pro` untouched.** The `.kicad_pro` is never rewritten.
- **Lock file.** `~<project>.kicad_pro.lck` is held during the run and removed at exit, but left
  when kicad-cli is killed. The server kills a kicad-cli past its time limit, and the error names
  the file.

## The decision

All of these tools stay on the project:
- `run_erc`;
- `export_schematic_svg`, `render_schematic_png` and `get_schematic_view`;
- the schematic baseline tools;
- `export_schematic_pdf`, `export_pdf` and `snapshot_project`;
- `generate_netlist` and `update_pcb_from_schematic`;
- `export_bom`;
- `run_drc` and the tools that run it;
- the PCB PNG render.

This is recorded as one named exception in `docs/RELIABILITY_CONTRACT.md`. The `run_erc` clause
added earlier today is folded into it.

The rule for a future move onto a copy has two conditions:
1. an exact check on each call shows that the copy gave the project's answer;
2. the copy removes a write into the project that the tool does not already make.

The hierarchy netlist summary and the simulation meet both. Each compares kicad-cli's own list of
loaded sheets with the copy, and neither otherwise writes into the project.

## How it was reached

- **The first recommendation** (the author's) was that all of them stay:
  - `generate_netlist` puts the root's absolute path into the file it writes for the user, so a
    copy would put the temporary folder there;
  - `update_pcb_from_schematic` writes the live board anyway;
  - the exports and renders have no exact check.
- **The second opinion, asked independently, agreed, and sharpened the rule.** The rule as first
  written ("a copy only with an exact per-call check") would have pointed to a copy for the two
  netlist tools, since their netlist allows the sheet-list check. So it added the second
  condition. It also named the costs of a copy for those two:
  - the `(design (source …))` path would have to be rewritten in a file the user keeps;
  - the sheet-list check proves which files were loaded, not that field values resolved the same.
- **Tools noted separately:**
  - `run_drc` and its callers resolve the same kind of project settings as ERC: `.kicad_dru`, net
    classes in `.kicad_pro`, and schematic parity.
  - A schematic baseline must be rendered the same way each time it is compared.
  - For `update_pcb_from_schematic`, a kill during the planning export leaves the board untouched.

The two opinions agree. The owner was not asked: under the owner's standing rule, agreeing
opinions are applied.

## Done

- `docs/RELIABILITY_CONTRACT.md`: a new section, "Named exception: kicad-cli on the user's
  project". It lists the tools, the two that use copies, the rule, and the reasons.
- `docs/BACKLOG.md`: the item is closed by this decision.
- `tool-directory.md`: the `run_erc` row points to the section.
