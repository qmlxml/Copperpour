# Tool reliability contract

Use this contract when implementing or reviewing a tool, and when interpreting
tool results during a design workflow. It defines contribution requirements and
caller behavior; it does not claim every existing handler already satisfies them.
Repository governance remains authoritative for merge gates and evidence.

## For callers: establish what happened

1. Bind the requested document and identify the source of each relevant result:
   live editor, saved file, or a stated mixture. Await state-changing prerequisites
   before dependent checks; issuing save and DRC concurrently does not order them.
2. Inspect the complete response, including errors, warnings, per-item results and
   coverage. A successful transport or `isError: false` alone does not establish
   that every requested item was applied or every required check ran.
3. Verify the actual outcome using readback and the relevant independent evidence
   (for example netlist, ERC/DRC, or rendered inspection). Compare with intent;
   echoing the request is not evidence that the operation applied it.
4. Classify incomplete work before continuing. If a response lacks outcome or
   source information, inspect through available tools or report that uncertainty.
   Use the fields the installed version actually provides; the categories below
   are meanings, not a newly guaranteed response schema.
5. Recover according to observed state. Retry only unapplied items of a partial
   batch. After a timeout or uncertain write, reload and inspect before deciding
   what to repeat. A refusal that proves nothing changed permits correcting the
   request and retrying. An error after a write does not prove rollback.

| Outcome | Required interpretation |
|---|---|
| Complete | The requested operation and relevant verification completed. |
| Partial | Identify applied, failed and unattempted items or checks; completion remains incomplete. |
| Refused/failed before mutation | State the cause and evidence that nothing was applied. |
| Uncertain after possible mutation | Preserve the target and diagnostic; inspect before retrying. |
| Check unavailable | Report missing evidence; do not substitute zero findings or a pass. |

Separate execution from engineering findings: a completed DRC run can report
violations, and a valid search can return no matches. Both differ from a check
that could not run or a result that could not be decoded. Required unavailable
evidence makes a design verdict incomplete; it does not automatically block an
unrelated contribution.

## For contributors: describe the changed behavior

For a PR changing tool behavior, complete the behavioral table in the PR template.
Use short answers for the affected tools; mark a row not applicable with a reason.
Pure documentation or mechanical changes need no invented runtime test matrix.

- **Inputs:** defaults apply to omitted options or explicitly documented null.
  Reject malformed present values with a structured error naming the field.
  Validate ranges before narrowing conversions. Treat integral JSON numbers
  consistently across equivalent arguments; never silently truncate fractions.
- **State:** identify the exact target, prerequisites and live/saved data sources.
  Disclose fallback and mixed-source results. Reuse existing target, transaction,
  readback and error helpers; introduce a shared helper when it gives a repeated
  invariant one owner.
- **Mutation:** preflight what can be checked before writing. Preserve unrelated
  objects and content. State atomic or partial batch semantics explicitly;
  preserve compatibility or document the migration. Report any applied work
  when a later step fails.
- **Evidence:** derive completion fields from observed results. Unsupported or
  malformed evidence is not a valid empty result. Preserve useful error context
  and stable error kinds for caller recovery.
- **Recovery:** distinguish refusal from uncertain persistence. Give the caller
  enough identity and applied-item information to avoid repeating successful work.

### Named exception: kicad-cli on the user's project

Tools that run kicad-cli on the user's files leave KiCad's own files in the project:
- `<project>.kicad_prl`, KiCad's per-user view settings, is created when there is none. An existing
  one written for another schema version, or holding a value kicad-cli does not accept, may be
  rewritten.
- A kicad-cli killed past its time limit leaves the project's lock file, `~<project>.kicad_pro.lck`,
  which the error names (`cli::CliTimedOut`).

The tools: `run_erc`, `export_schematic_svg`, `render_schematic_png`, `get_schematic_view`, the
schematic baseline tools, `export_schematic_pdf`, `export_pdf`, `snapshot_project`,
`generate_netlist`, `update_pcb_from_schematic`, `export_bom`, `run_drc` and the tools that run it,
and the PCB PNG render.

Two tools run kicad-cli on a private copy instead: the hierarchy netlist summary and the simulation.

A tool moves onto a copy only when both of these hold:
1. an exact check on each call shows that the copy gave the project's answer; both copying tools
   compare kicad-cli's own list of loaded sheets with the copy;
2. the copy removes a write into the project that the tool does not already make.

`generate_netlist` writes a netlist into the project, and `update_pcb_from_schematic` writes the
board. The others have no exact check. ERC on a copy was tried and reported differently from the
project in each of three reviews (`docs/development/2026-11-21-02-ERC_on_a_copy.md`); DRC resolves
the same kind of project settings. A schematic baseline must also be rendered the same way each time.
Decided 2026-11-21 by the author and an independent second opinion in agreement
(`docs/development/2026-11-21-04-kicad_prl_decision.md`).

A third copy, added 2026-11-22: when a project sets the DRC unconnected-items check to "ignore",
the DRC runner makes a second run on a private copy (`cli::forced_drc`), because no kicad-cli flag
overrides "ignore" (measured). The copy holds the board, the project file with that one severity
set to "error" (re-serialised), and the `.kicad_dru`; not the footprint library table, the
schematic or the `.kicad_prl`. Only its unconnected items are used: the open ones, and those the
project's DRC exclusions exclude (added the same day). Each call checks that its design-rule
violations, open and excluded, leaving out the footprint-library checks, equal the first run's, and reports the category
as unchecked when they do not. The first run still runs on the project, so the second condition
above does not apply: the copy adds a run rather than moving one
(`docs/development/2026-11-22-00-DRC_waived_unconnected_items.md`).

Review newly introduced suppression at boundaries: ignored persistence results,
error-to-default conversions, discarded row errors, unchecked casts, and requested
values presented as proof. These are review signals, not blanket bans on
`let _ =`, `unwrap_or_default`, or `filter_map`. Optional lookups and cleanup
can legitimately continue; explain the fallback and expose material degradation.
Do not claim all-or-nothing behavior when the backend cannot provide it.

## Bounded migration inventory

The shared `outcome` envelope is implemented for
`add_schematic_component`, `annotate_schematic`, `batch_place_components`,
`delete_zone`, `run_design_review`, and `run_simulation`.
That pilot is intentionally bounded. The following adjacent paths retain their
existing response contracts until their focused issues are resolved. The
machine-checked source of this baseline is
[`reliability-legacy-inventory.json`](reliability-legacy-inventory.json); the
table below is its human-readable explanation.

| Area | Current gap | Tracking | Removal condition |
|---|---|---|---|
| DRC entry points | `tools::drc` shares explicit save/refill ordering and source evidence. Default calls still read saved files; general source authority and the outcome-envelope migration remain incomplete. | [#16](https://github.com/Copperpour/Copperpour/issues/16), [#58](https://github.com/Copperpour/Copperpour/issues/58) | One owned DRC execution/result contract identifies source state and unavailable or partial evidence, including the remaining migration. |
| Explicit config loading | A failed explicit plugin config can fall through to defaults and report success. | [#545](https://github.com/mixelpixx/Konnect/issues/545) | Explicit-config refusal is structured, does not start with substituted defaults, and has regression coverage. |
| Live/file board readers | `get_layer_list` and `get_netclasses` read the saved file while sibling writers can operate on the live board. | [#542](https://github.com/mixelpixx/Konnect/issues/542) | Readers disclose and consistently select the live or saved source, with stale-file coverage. |

New migrations should reuse the shared outcome type, but each remains a focused
change with its own compatibility and failure evidence. This inventory is not a
claim that those paths already meet the contract.

## Proportionate evidence

Provide an ordinary success case and the failures material to the changed
behavior. Mutation coverage includes unchanged state on refusal and evidence
that a successful operation actually applied its intended changes. Test a
post-write failure when it is a credible path, including truthful recovery.

Contract tests exercise the served dispatch as well as direct internal paths
where applicable. Use KiCad-authored fixtures for design parsing and mutation.
Expected results must be independent of the implementation under test: call
readback and check relevant external semantics, not just the writer's calculation.

Follow GOVERNANCE.md's negative-control rule for new guards: temporarily
neutralize a guard and demonstrate that its regression test fails, then restore
it. Record the distinguishing evidence concisely; an exhaustive narrative or
every operating system on every PR is not required. Hosted CI and material
safety evidence remain mandatory. Name secondary environments not observed and
use the existing validation-debt process.

## Adoption and enforcement

These are review requirements for new and changed behavior. Existing defects
remain visible in issues; fixing one tool does not require migrating every other
handler first. Keep fixes focused and expose one review-ready step per overlapping
dependency chain under the existing branch workflow.

The dispatch compiles, caches, and enforces every advertised tool schema before
the handler runs. Handlers still own domain rules and checked direct-call paths.
The CI gate checks that the outcome pilot remains served through the catalogue,
that its envelope survives the JSON-RPC `tools/call` path, and that every legacy
entry names existing paths, rationale, tracking issues, and removal criteria.
The baseline ceiling is code-reviewed and must ratchet down when an entry is
removed; adding tolerated debt requires an explicit guard change and must never
be generated automatically.

Contributors may use any AI or none. Share the behavioral contract while retaining
independent toolchain instructions and reviews. This contract specifies outcomes,
not model selection.

## Maintainer references

- [Governance](../GOVERNANCE.md)
- [Contributing](../CONTRIBUTING.md)
- [Branch workflow](BRANCH_AND_PULL_REQUEST_WORKFLOW.md)

The canonical source is `docs/RELIABILITY_CONTRACT.md`. The installer embeds these
same bytes as the copperpour skill's `references/reliability-contract.md`, so
installed guidance can read it offline. Repository links above refer to current
maintainer policy, which may be newer than an installed release.
