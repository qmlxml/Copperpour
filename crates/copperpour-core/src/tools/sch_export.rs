//! `sch_export` toolset — export, netlist, ERC, connectivity fix, board sync.
//!
//! All export operations delegate to `kicad-cli` via the `cli` module.
//! `fix_connectivity`, and `export_netlist_summary` for one file, operate
//! directly on S-expression file content, so they work without a running
//! KiCad instance. `export_netlist_summary` for the whole hierarchy runs
//! kicad-cli on a private copy of the project's sheets.

use crate::hex::sha256_hex;
use crate::mcp::{error::ToolErrorKind, protocol::CallToolResult};
use crate::tool;
use crate::tools::{get_path, placed_pins, placed_pins_by_reference, ToolContext, ToolDef};
use copperpour_sexp::{
    geometry::{point_on_segment, points_coincident, round6},
    parser::{parse_sexp, SexpNode},
    schematic::{
        extract_all_net_labels, extract_labels, extract_symbol_instances, extract_wires,
        pin_endpoint, read_schematic,
    },
    writer::{
        apply_edits, direct_children_with_tag, find_direct_child_blocks, write_atomic_if_unchanged,
        SexpEdit,
    },
    SexpError,
};
use serde_json::json;
use std::path::{Path, PathBuf};

use super::cli;
use super::sch_connectivity::net_graph_for;
use crate::sheet_copy::{
    copy_hierarchy, run_walk, sheet_disagreements, sheet_hierarchy, WalkFailure,
};

// ─── Tool definitions ─────────────────────────────────────────────────────────

pub fn tools() -> Vec<ToolDef> {
    vec![
        tool!(
            "export_schematic_svg",
            "Export a schematic sheet to an SVG file using kicad-cli. The result doubles as a              machine-readable geometry source: kicad-cli writes every string twice — visibly as              stroke paths, and again as an invisible <text opacity=\"0\"> element carrying x, y,              textLength, font-size and text-anchor — so text content, position and width are              checkable without rendering a pixel.",
            json!({
                "type": "object",
                "properties": {
                    "schematic": { "type": "string", "description": "Path to .kicad_sch file" },
                    "output":    { "type": "string", "description": "Output SVG file path (directory used as output dir)" },
                    "black_and_white": { "type": "boolean", "description": "Render in black and white", "default": false },
                    "theme": { "type": "string", "description": "KiCad colour theme name (optional)" }
                },
                "required": ["schematic", "output"]
            }),
            |args, ctx| async move { handle_export_svg(args, ctx).await }
        ),
        tool!(
            "render_schematic_png",
            "Render a schematic sheet to PNG: kicad-cli SVG export rasterized in-process \
             (deterministic stroke-font rendering, no system fonts consulted). Returns the \
             PNG path and its actual pixel dimensions; with 'inline' true the response also \
             carries the image as base64 so the caller can inspect its own output. Width is \
             capped at 4096 px.",
            json!({
                "type": "object",
                "properties": {
                    "schematic": { "type": "string", "description": "Path to .kicad_sch file" },
                    "output":    { "type": "string", "description": "Output PNG path (default: alongside the schematic)" },
                    "width_px":  { "type": "integer", "description": "Output width in pixels", "default": 1600, "maximum": 4096 },
                    "inline":    { "type": "boolean", "description": "Also return the PNG as base64 content", "default": false },
                    "monochrome": { "type": "boolean", "description": "Render in black and white", "default": false }
                },
                "required": ["schematic"]
            }),
            |args, ctx| async move { handle_render_png(args, ctx).await }
        ),
        tool!(
            "set_visual_baseline",
            "Capture the current render of a schematic sheet as its visual baseline, \
             stored under the project's .copperpour/baselines/ keyed by sheet name, with \
             the source file's hash and the renderer identity recorded so a later \
             compare can tell design drift from a stale renderer.",
            json!({
                "type": "object",
                "properties": {
                    "schematic": { "type": "string", "description": "Path to .kicad_sch file" },
                    "width_px":  { "type": "integer", "description": "Baseline render width in pixels", "default": 1600, "maximum": 4096 }
                },
                "required": ["schematic"]
            }),
            |args, ctx| async move { handle_baseline_set(args, ctx).await }
        ),
        tool!(
            "compare_visual_baseline",
            "Re-render a sheet at its stored baseline's width and report pixel drift: \
             changed-pixel percentage against a 2% threshold, the changed region's pixel \
             bounding box, and whether the source file changed since the baseline. \
             'No baseline stored' is an explicit result, not an error; a baseline made \
             by a different renderer version is flagged, never silently trusted.",
            json!({
                "type": "object",
                "properties": {
                    "schematic": { "type": "string", "description": "Path to .kicad_sch file" },
                    "inline_diff": { "type": "boolean", "description": "Also return the current render as base64 for inspection", "default": false }
                },
                "required": ["schematic"]
            }),
            |args, ctx| async move { handle_baseline_compare(args, ctx).await }
        ),
        tool!(
            "export_schematic_pdf",
            "Export a schematic sheet to a PDF file using kicad-cli.",
            json!({
                "type": "object",
                "properties": {
                    "schematic": { "type": "string", "description": "Path to .kicad_sch file" },
                    "output":    { "type": "string", "description": "Output PDF file path" },
                    "black_and_white": { "type": "boolean", "description": "Render in black and white", "default": false },
                    "all_sheets": { "type": "boolean", "description": "Include all hierarchical sheets; false exports page 1 only", "default": true }
                },
                "required": ["schematic", "output"]
            }),
            |args, ctx| async move { handle_export_pdf(args, ctx).await }
        ),
        tool!(
            "generate_netlist",
            "Generate a KiCAD netlist file from the schematic using kicad-cli.",
            json!({
                "type": "object",
                "properties": {
                    "schematic": { "type": "string", "description": "Path to .kicad_sch file" },
                    "output":    { "type": "string", "description": "Output .net file path" },
                    "format": {
                        "type": "string",
                        "description": "Netlist format: 'kicad', 'orcadpcb2', 'cadstar', 'spice'",
                        "default": "kicad"
                    }
                },
                "required": ["schematic", "output"]
            }),
            |args, ctx| async move { handle_generate_netlist(args, ctx).await }
        ),
        tool!(
            "export_netlist_summary",
            "Return a human-readable JSON summary of the schematic netlist: all \
             components, their nets, pin counts. Defaults to one file, read directly \
             (nets come from labels and power symbols; no kicad-cli needed), and then \
             reports how many child sheets it left out. Set schematic_scope to \
             'hierarchy' for the whole design: kicad-cli's netlist export flattens \
             every sheet reachable from this one, merging nets across sheet pins, \
             hierarchical labels and power symbols the way KiCad does, and each \
             component carries its sheet path. kicad-cli runs on a temporary copy, so \
             nothing is written into the project.",
            json!({
                "type": "object",
                "properties": {
                    "schematic": { "type": "string", "description": "Path to .kicad_sch file" },
                    "schematic_scope": {
                        "type": "string",
                        "enum": ["file", "hierarchy"],
                        "default": "file",
                        "description": "Summarise only the supplied file (default) or the whole hierarchy below it (requires kicad-cli)"
                    }
                },
                "required": ["schematic"]
            }),
            |args, ctx| async move { handle_export_netlist_summary(args, ctx).await }
        ),
        tool!(
            "run_erc",
            "Run the Electrical Rules Check (ERC) on the schematic via kicad-cli \
             and return a list of violations filtered by severity. Violation \
             positions are millimetres on the sheet; the response's `coordinates` \
             object says whether they were corrected for the KiCad versions that \
             report them 100x too small, passed through, or withheld because the \
             KiCad version could not be classified. A report that is not in \
             kicad-cli's ERC shape is an error, never zero violations.",
            json!({
                "type": "object",
                "properties": {
                    "schematic": { "type": "string", "description": "Path to .kicad_sch file" },
                    "output":    { "type": "string", "description": "Optional path to write this tool's response as JSON, violations and coordinate provenance together (not KiCad's own ERC report)" },
                    "severity":  {
                        "type": "string",
                        "description": "Minimum severity to report: 'error', 'warning', 'info'",
                        "default": "warning"
                    }
                },
                "required": ["schematic"]
            }),
            |args, ctx| async move { handle_run_erc(args, ctx).await }
        ),
        super::erc_severity::tool(),
        tool!(
            "fix_connectivity",
            "Scan the schematic for near-miss wire endpoints (within snap_tolerance of a \
             pin or label but not exactly on it) and snap them into place. Use dry_run \
             to preview fixes without writing.",
            json!({
                "type": "object",
                "properties": {
                    "schematic":       { "type": "string", "description": "Path to .kicad_sch file" },
                    "snap_tolerance":  { "type": "number", "description": "Snap distance in mm", "default": 0.05 },
                    "dry_run":         { "type": "boolean", "description": "Report fixes without applying them", "default": false }
                },
                "required": ["schematic"]
            }),
            |args, ctx| async move { handle_fix_connectivity(args, ctx).await }
        ),
        tool!(
            "update_pcb_from_schematic",
            "Plan or atomically apply saved schematic hierarchy changes to the live KiCad PCB. \
             Defaults to a non-mutating dry run; apply requires its exact plan revision. \
             Preserves placement, routing, board-only footprints, and footprint artwork. \
             A symbol with no footprint assigned is reported under `unassigned_footprints` \
             and the sync proceeds for every other component. A library footprint that \
             cannot be placed, or a connected pad its footprint does not have, makes the dry \
             run a conflict whose diagnostics name the footprint and every part that needs it. \
             So does an update of a footprint that owns groups, points or variants, which \
             KiCad's API would drop. \
             Added footprints are staged beside the board as KiCad measured it; `staging` \
             names the item classes KiCad would not list, so a partial or unmeasured board \
             is never reported as complete or empty. A pad may change net unless a track, \
             arc or via of its old net reaches it, or a zone's net cannot be read; a copper \
             pour on either net does not block, and `zones_to_refill` (with a \
             `zones_need_refill` warning) names the pour nets to refill with refill_zones \
             (toolset pcb_export) after the apply, then save_project. `changes` lists the first `limit` \
             planned changes, `changes_count` all of them; `output` writes the whole \
             response to a file.",
            json!({
                "type": "object",
                "properties": {
                    "schematic": { "type": "string", "description": "Saved root .kicad_sch path" },
                    "board": { "type": "string", "description": "Matching .kicad_pcb path currently open in KiCad" },
                    "dry_run": { "type": "boolean", "description": "Plan without changing the board", "default": true },
                    "expected_plan_revision": { "type": "string", "description": "Required for apply; exact revision returned by the latest dry run" },
                    "limit": { "type": "integer", "minimum": 0, "description": "Maximum planned changes to list; the plan and its revision stay whole", "default": 50 },
                    "output": { "type": "string", "minLength": 1, "description": "Optional path to write the whole response JSON, every change listed" }
                },
                "required": ["schematic", "board"]
            }),
            |args, ctx| async move {
                super::pcb_sync::handle_update_pcb_from_schematic(args, ctx).await
            }
        )
        .with_board_access(crate::tools::BoardAccess::LiveOnly),
    ]
}

// ─── Handlers ─────────────────────────────────────────────────────────────────

async fn handle_export_svg(
    args: &serde_json::Value,
    ctx: &ToolContext,
) -> anyhow::Result<CallToolResult> {
    let sch_path = get_path(args, "schematic")?;
    let output_path = get_path(args, "output")?;
    let options = cli::SchematicSvgOptions {
        black_and_white: args["black_and_white"].as_bool().unwrap_or(false),
        theme: args["theme"].as_str(),
    };

    // kicad-cli writes to an output directory and names the file <stem>.svg
    let output_dir = output_path
        .parent()
        .unwrap_or_else(|| std::path::Path::new("."))
        .to_path_buf();
    std::fs::create_dir_all(&output_dir)?;

    let svg_path =
        cli::export_schematic_svg(&ctx.config.kicad_cli, &sch_path, &output_dir, &options).await?;

    Ok(CallToolResult::json(&json!({
        "exported": svg_path.display().to_string(),
        "black_and_white": options.black_and_white,
        "theme": options.theme
    })))
}

async fn handle_render_png(
    args: &serde_json::Value,
    ctx: &ToolContext,
) -> anyhow::Result<CallToolResult> {
    let sch_path = get_path(args, "schematic")?;
    let width_px = match args.get("width_px") {
        None => 1600,
        Some(v) => match v.as_u64() {
            Some(w) if (1..=4096).contains(&w) => w as u32,
            _ => {
                return Ok(CallToolResult::error_kind(
                    crate::mcp::error::ToolErrorKind::InvalidArgument {
                        field: "width_px".into(),
                        reason: "must be an integer in 1..=4096".into(),
                    },
                    "Argument 'width_px' must be an integer between 1 and 4096",
                ))
            }
        },
    };
    let inline = args["inline"].as_bool().unwrap_or(false);
    let monochrome = args["monochrome"].as_bool().unwrap_or(false);

    let output_path = match args.get("output").and_then(|v| v.as_str()) {
        Some(p) => std::path::PathBuf::from(p),
        None => sch_path.with_extension("png"),
    };

    // Render the SVG into a temp dir so the intermediate never collides with
    // caller files, then rasterize in-process.
    let svg_dir = tempfile::tempdir()?;
    let options = cli::SchematicSvgOptions {
        black_and_white: monochrome,
        theme: None,
    };
    let svg_path =
        cli::export_schematic_svg(&ctx.config.kicad_cli, &sch_path, svg_dir.path(), &options)
            .await?;
    let svg_bytes = std::fs::read(&svg_path)?;

    let rendered = match copperpour_render::svg_to_png(&svg_bytes, width_px) {
        Ok(rendered) => rendered,
        Err(error) => {
            return Ok(CallToolResult::error(format!(
                "kicad-cli exported the sheet but rasterization refused it: {error}"
            )))
        }
    };

    if let Some(parent) = output_path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    std::fs::write(&output_path, &rendered.png)?;

    // Dimensions come from the produced image, never echoed from the request.
    let mut response = json!({
        "rendered": output_path.display().to_string(),
        "width_px": rendered.width_px,
        "height_px": rendered.height_px,
        "png_bytes": rendered.png.len(),
        "monochrome": monochrome
    });
    if inline {
        use base64::Engine as _;
        response["png_base64"] =
            json!(base64::engine::general_purpose::STANDARD.encode(&rendered.png));
    }
    Ok(CallToolResult::json(&response))
}

/// Baseline storage for a sheet: `<project>/.copperpour/baselines/<stem>.png`
/// plus a sibling json carrying the facts a compare needs. The project
/// directory is the schematic's parent — baselines belong to the design they
/// describe.
fn baseline_paths(
    sch_path: &std::path::Path,
) -> anyhow::Result<(std::path::PathBuf, std::path::PathBuf)> {
    let parent = sch_path
        .parent()
        .ok_or_else(|| anyhow::anyhow!("schematic path has no parent directory"))?;
    let stem = sch_path
        .file_stem()
        .ok_or_else(|| anyhow::anyhow!("schematic path has no file name"))?
        .to_string_lossy()
        .into_owned();
    let dir = crate::app_dirs::project_state_dir(parent).join("baselines");
    Ok((
        dir.join(format!("{stem}.png")),
        dir.join(format!("{stem}.json")),
    ))
}

async fn render_sheet_png(
    ctx: &ToolContext,
    sch_path: &std::path::Path,
    width_px: u32,
) -> anyhow::Result<copperpour_render::Rendered> {
    let svg_dir = tempfile::tempdir()?;
    let svg_path = cli::export_schematic_svg(
        &ctx.config.kicad_cli,
        sch_path,
        svg_dir.path(),
        &cli::SchematicSvgOptions::default(),
    )
    .await?;
    let svg_bytes = std::fs::read(&svg_path)?;
    copperpour_render::svg_to_png(&svg_bytes, width_px)
}

async fn handle_baseline_set(
    args: &serde_json::Value,
    ctx: &ToolContext,
) -> anyhow::Result<CallToolResult> {
    let sch_path = get_path(args, "schematic")?;
    let width_px = match args.get("width_px") {
        None => 1600u32,
        Some(v) => match v.as_u64() {
            Some(w) if (1..=4096).contains(&w) => w as u32,
            _ => {
                return Ok(CallToolResult::error_kind(
                    crate::mcp::error::ToolErrorKind::InvalidArgument {
                        field: "width_px".into(),
                        reason: "must be an integer in 1..=4096".into(),
                    },
                    "Argument 'width_px' must be an integer between 1 and 4096",
                ))
            }
        },
    };

    let source_bytes = std::fs::read(&sch_path)?;
    let rendered = render_sheet_png(ctx, &sch_path, width_px).await?;

    let (png_path, json_path) = baseline_paths(&sch_path)?;
    std::fs::create_dir_all(png_path.parent().expect("baseline dir has parent"))?;
    std::fs::write(&png_path, &rendered.png)?;

    let source_sha256 = sha256_hex(&source_bytes);
    let meta = json!({
        "sheet": sch_path.display().to_string(),
        "source_sha256": source_sha256,
        "width_px": rendered.width_px,
        "height_px": rendered.height_px,
        "renderer": copperpour_render::RENDERER_ID,
    });
    std::fs::write(
        &json_path,
        format!("{}\n", serde_json::to_string_pretty(&meta)?),
    )?;

    // Report what was stored by re-reading it — the write is not its own witness.
    let stored = std::fs::metadata(&png_path)?.len();
    Ok(CallToolResult::json(&json!({
        "baseline_png": png_path.display().to_string(),
        "baseline_meta": json_path.display().to_string(),
        "png_bytes": stored,
        "width_px": rendered.width_px,
        "height_px": rendered.height_px,
        "source_sha256": source_sha256,
        "renderer": copperpour_render::RENDERER_ID,
    })))
}

/// Drift above this percentage of changed pixels is reported as DRIFT.
const DRIFT_THRESHOLD_PCT: f64 = 2.0;

async fn handle_baseline_compare(
    args: &serde_json::Value,
    ctx: &ToolContext,
) -> anyhow::Result<CallToolResult> {
    let sch_path = get_path(args, "schematic")?;
    let inline_diff = args["inline_diff"].as_bool().unwrap_or(false);

    let (png_path, json_path) = baseline_paths(&sch_path)?;
    if !png_path.exists() || !json_path.exists() {
        // An explicit result, not an error: "you have no baseline yet" is a
        // normal state the caller acts on by setting one.
        return Ok(CallToolResult::json(&json!({
            "status": "no_baseline",
            "detail": "No stored baseline for this sheet; call set_visual_baseline first.",
        })));
    }

    let meta: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(&json_path)?)?;
    let baseline_width = meta["width_px"]
        .as_u64()
        .and_then(|w| u32::try_from(w).ok());
    let Some(baseline_width) = baseline_width else {
        return Ok(CallToolResult::error(format!(
            "baseline metadata at {} is missing width_px — re-set the baseline",
            json_path.display()
        )));
    };

    let mut warnings = Vec::new();
    if meta["renderer"] != json!(copperpour_render::RENDERER_ID) {
        warnings.push(format!(
            "baseline_stale_renderer: baseline was rendered by {} but this binary renders \
             with {} — pixel drift may be renderer drift; re-set the baseline to clear",
            meta["renderer"],
            copperpour_render::RENDERER_ID
        ));
    }

    let source_bytes = std::fs::read(&sch_path)?;
    let current_sha = sha256_hex(&source_bytes);
    let source_changed = meta["source_sha256"] != json!(current_sha);

    // Compare at the BASELINE's width so pixel counts stay commensurable.
    let rendered = render_sheet_png(ctx, &sch_path, baseline_width).await?;
    let baseline_png = std::fs::read(&png_path)?;
    let diff = match copperpour_render::diff_pngs(&baseline_png, &rendered.png) {
        Ok(diff) => diff,
        Err(error) => return Ok(CallToolResult::error(format!("diff failed: {error}"))),
    };

    // The threshold judges change against the DRAWING, not the mostly-blank
    // page: a page-relative percentage under-reports by an order of
    // magnitude on a normal sheet.
    let status = if diff.changed_pct_of_content > DRIFT_THRESHOLD_PCT {
        "DRIFT"
    } else {
        "PASS"
    };
    let mut response = json!({
        "status": status,
        "changed_pct_of_content": diff.changed_pct_of_content,
        "content_pixels": diff.content_pixels,
        "changed_pct_of_page": diff.changed_pct,
        "changed_pixels": diff.changed_pixels,
        "total_pixels": diff.total_pixels,
        "threshold_pct": DRIFT_THRESHOLD_PCT,
        "changed_bbox_px": diff.changed_bbox.map(|(x0, y0, x1, y1)| json!({
            "x_min": x0, "y_min": y0, "x_max": x1, "y_max": y1
        })),
        "source_changed_since_baseline": source_changed,
        "baseline_renderer": meta["renderer"],
        "warnings": warnings,
    });
    if inline_diff {
        use base64::Engine as _;
        response["current_png_base64"] =
            json!(base64::engine::general_purpose::STANDARD.encode(&rendered.png));
    }
    Ok(CallToolResult::json(&response))
}

async fn handle_export_pdf(
    args: &serde_json::Value,
    ctx: &ToolContext,
) -> anyhow::Result<CallToolResult> {
    let sch_path = get_path(args, "schematic")?;
    let output_path = get_path(args, "output")?;
    let options = cli::SchematicPdfOptions {
        black_and_white: args["black_and_white"].as_bool().unwrap_or(false),
        all_sheets: args["all_sheets"].as_bool().unwrap_or(true),
    };

    if let Some(parent) = output_path.parent() {
        std::fs::create_dir_all(parent)?;
    }

    cli::export_schematic_pdf(&ctx.config.kicad_cli, &sch_path, &output_path, &options).await?;

    Ok(CallToolResult::json(&json!({
        "exported": output_path.display().to_string(),
        "black_and_white": options.black_and_white,
        "all_sheets": options.all_sheets
    })))
}

async fn handle_generate_netlist(
    args: &serde_json::Value,
    ctx: &ToolContext,
) -> anyhow::Result<CallToolResult> {
    let sch_path = get_path(args, "schematic")?;
    let output_path = get_path(args, "output")?;
    let format = args["format"].as_str().unwrap_or("kicad");

    if let Some(parent) = output_path.parent() {
        std::fs::create_dir_all(parent)?;
    }

    cli::export_netlist(&ctx.config.kicad_cli, &sch_path, &output_path, format).await?;

    Ok(CallToolResult::json(&json!({
        "exported": output_path.display().to_string(),
        "format": format
    })))
}

async fn handle_export_netlist_summary(
    args: &serde_json::Value,
    ctx: &ToolContext,
) -> anyhow::Result<CallToolResult> {
    let sch_path = get_path(args, "schematic")?;
    // A present value that is not a string is refused, not read as "file"
    // (merge review, plan step 6).
    let scope = match &args["schematic_scope"] {
        serde_json::Value::Null => "file",
        serde_json::Value::String(scope) => scope.as_str(),
        _ => {
            return Ok(super::invalid_arg(
                "schematic_scope",
                "must be the string 'file' or 'hierarchy'",
            ))
        }
    };
    match scope {
        "file" => {}
        "hierarchy" => return hierarchy_netlist_summary(&sch_path, ctx).await,
        other => {
            return Ok(super::invalid_arg(
                "schematic_scope",
                &format!("'{other}' is not one of 'file' or 'hierarchy'"),
            ))
        }
    }
    let (_, tree) = read_schematic(&sch_path)?;

    let instances = extract_symbol_instances(&tree);
    let wires = extract_wires(&tree);
    let labels = extract_all_net_labels(&tree);
    let placed = placed_pins_by_reference(&tree);

    let mut g = net_graph_for(&tree, &wires, &labels);

    // Collect distinct net names
    let mut net_names: Vec<String> = labels.iter().map(|l| l.net.clone()).collect();
    net_names.sort();
    net_names.dedup();

    // Build per-component net map
    let components: Vec<serde_json::Value> = instances
        .iter()
        .map(|inst| {
            let pins: Vec<serde_json::Value> = placed
                .iter()
                .find(
                    |(placed_instance, _)| match (&placed_instance.uuid, &inst.uuid) {
                        (Some(placed_uuid), Some(uuid)) => placed_uuid == uuid,
                        _ => {
                            placed_instance.reference == inst.reference
                                && placed_instance.unit == inst.unit
                                && placed_instance.x == inst.x
                                && placed_instance.y == inst.y
                                && placed_instance.lib_symbol_name() == inst.lib_symbol_name()
                        }
                    },
                )
                .map(|(_, pins)| {
                    pins.iter()
                        .map(|(pin, transform)| {
                            let (px, py) = pin_endpoint(pin, *transform);
                            let net = g.net_at(px, py).unwrap_or_else(|| "~".to_string());
                            json!({
                                "number": pin.number,
                                "name": pin.name,
                                "net": net,
                                "x": px, "y": py
                            })
                        })
                        .collect()
                })
                .unwrap_or_default();

            json!({
                "reference": inst.reference,
                "value": inst.value,
                "footprint": inst.footprint,
                "lib_id": inst.lib_id,
                "pin_count": pins.len(),
                "pins": pins
            })
        })
        .collect();

    let mut summary = json!({
        "component_count": components.len(),
        "net_count": net_names.len(),
        "nets": net_names,
        "components": components
    });
    // A root sheet often holds no components at all, so an empty summary of
    // one must not read as an empty design.
    let child_sheets = tree.find_all("sheet").len();
    if child_sheets > 0 {
        summary["child_sheets"] = json!(child_sheets);
        summary["note"] = json!(format!(
            "This file has {child_sheets} child sheet(s) whose components and nets are not \
             included; set schematic_scope to 'hierarchy' for the whole design."
        ));
    }
    Ok(CallToolResult::json(&summary))
}

/// [`handle_export_netlist_summary`] for the whole design: kicad-cli flattens
/// every sheet below `sch_path`, and the other top-level sheets the project
/// file lists when `sch_path` is one of them, merging nets across sheet pins,
/// hierarchical labels and power symbols exactly as KiCad does.
async fn hierarchy_netlist_summary(
    sch_path: &Path,
    ctx: &ToolContext,
) -> anyhow::Result<CallToolResult> {
    // kicad-cli runs on a copy: on the project itself it creates
    // `<project>.kicad_prl` beside the schematic (measured on kicad-cli
    // 10.0.7), and this tool only reads. On a copy it may also be killed on
    // timeout, which on the project would leave its lock file behind.
    if !sch_path.is_file() {
        return Ok(CallToolResult::error(format!(
            "Schematic {} does not exist",
            sch_path.display()
        )));
    }
    // The walk reads and parses every sheet, so it runs off the async workers
    // (`run_walk`). The temporary folder is created and owned inside the task:
    // if this call is dropped while the task runs, the task still removes
    // what it made.
    let root = sch_path.to_path_buf();
    let copied = run_walk(move || {
        let staging = tempfile::Builder::new()
            .prefix("copperpour-netlist-")
            .tempdir()?;
        let hierarchy = sheet_hierarchy(&root)?;
        let copied_root = copy_hierarchy(&root, &hierarchy, &staging.path().join("project"), None)?;
        Ok((staging, copied_root, hierarchy))
    })
    .await;
    let (staging, copied_root, hierarchy) = match copied {
        Ok(copied) => copied,
        Err(error) if error.downcast_ref::<WalkFailure>().is_some() => {
            return Ok(CallToolResult::error(format!(
                "{error:#}. kicad-cli was not run."
            )))
        }
        Err(error) => {
            return Ok(CallToolResult::error(format!(
                "Could not copy the schematic for kicad-cli: {error:#}"
            )))
        }
    };
    let netlist = staging.path().join("netlist.net");
    if let Err(error) = cli::export_netlist_on_private_copy(
        &ctx.config.kicad_cli,
        &copied_root,
        &netlist,
        "kicadsexpr",
    )
    .await
    {
        return Ok(CallToolResult::error(format!(
            "KiCad netlist export failed: {error:#}"
        )));
    }
    let source = match std::fs::read_to_string(&netlist) {
        Ok(source) => source,
        Err(error) => {
            return Ok(CallToolResult::error(format!(
                "kicad-cli reported success but its netlist {} could not be read: {error}",
                netlist.display()
            )))
        }
    };
    let mut summary = summarize_exported_netlist(&source)?;
    // kicad-cli exports a hierarchy with a missing child sheet with exit 0
    // and no message, and treats a child file it is given as a root (both
    // measured on kicad-cli 10.0.7 in the merge review, plan step 6), so the
    // summary says when either applies. A sheet the walk could not read, or
    // whose file name it could not resolve, may hide sheets below it.
    let missing: Vec<String> = hierarchy
        .missing
        .iter()
        .map(|path| path.display().to_string())
        .collect();
    let mut warnings = Vec::new();
    if !missing.is_empty() {
        warnings.push(json!({
            "code": "sheet_files_missing",
            "detail": "These sheet files are referenced but do not exist, so their parts and \
                       nets are not in this summary.",
            "items": missing,
        }));
    }
    if !hierarchy.unread.is_empty() {
        warnings.push(json!({
            "code": "sheet_files_unread",
            "detail": "These sheet files could not be read as schematics, so the sheets they \
                       contain could not be listed and may be missing from this summary.",
            "items": hierarchy.unread,
        }));
    }
    if let Some(problem) = &hierarchy.project_unread {
        warnings.push(json!({
            "code": "project_file_unread",
            "detail": format!(
                "{problem}; its text variables and top-level sheets were not used to find \
                 sheets, though kicad-cli read it in the copy."
            ),
        }));
    }
    let disagreements = sheet_disagreements(&source, &hierarchy.file_names);
    if !disagreements.is_empty() {
        warnings.push(json!({
            "code": "sheet_files_disagree",
            "detail": "kicad-cli's list of the sheet files it loaded differs from the sheets \
                       found to copy, so the summary may lack sheets or hold sheets twice. Each \
                       item names a file kicad-cli loaded that was not found to copy, or the \
                       reverse.",
            "items": disagreements,
        }));
    }
    if !hierarchy.unresolved.is_empty() {
        warnings.push(json!({
            "code": "sheet_file_names_unresolved",
            "detail": "These sheet file names could not be resolved the way KiCad resolves \
                       them, so their sheets were not copied and may be missing from this \
                       summary.",
            "items": hierarchy.unresolved,
        }));
    }
    if !hierarchy.cycles.is_empty() {
        // kicad-cli 10.0.7 exits 0 on a cycle, printing "Recursion prevented
        // in SCH_SHEET_LIST::BuildSheetList", and leaves the repeated sheet out.
        warnings.push(json!({
            "code": "sheet_files_cycle",
            "detail": "These sheets name a sheet that contains them. KiCad does not load the \
                       repeated sheet again, so its parts appear only once, at its first place \
                       in the hierarchy.",
            "items": hierarchy.cycles,
        }));
    }
    if let Some(root) = project_root_schematic(sch_path) {
        warnings.push(json!({
            "code": "not_the_project_root",
            "detail": format!(
                "This file is not the project's root schematic ({}); it was summarised as if it \
                 were one, with its own references and no parent connections.",
                root.display()
            ),
        }));
    }
    summary["warnings"] = json!(warnings);
    Ok(CallToolResult::json(&summary))
}

/// The project's root schematic, when it exists beside `file` and is a
/// different file: `<project stem>.kicad_sch` for the one `.kicad_pro` in
/// `file`'s folder.
fn project_root_schematic(file: &Path) -> Option<std::path::PathBuf> {
    let dir = file.parent()?;
    let mut projects = std::fs::read_dir(dir)
        .ok()?
        .filter_map(|entry| entry.ok().map(|entry| entry.path()))
        .filter(|path| path.extension().is_some_and(|ext| ext == "kicad_pro"));
    let project = projects.next()?;
    if projects.next().is_some() {
        return None;
    }
    let root = project.with_extension("kicad_sch");
    let same = match (root.canonicalize(), file.canonicalize()) {
        (Ok(root), Ok(file)) => root == file,
        _ => true,
    };
    (!same && root.is_file()).then_some(root)
}

/// Shape a `kicadsexpr` netlist like the file-scope summary, adding each
/// component's sheet path. A pin KiCad left unconnected reports net `"~"`, as
/// the file scope does, and its `unconnected-(…)` net is not listed.
fn summarize_exported_netlist(source: &str) -> anyhow::Result<serde_json::Value> {
    let root = parse_sexp(source)?;
    let export = if root.head() == Some("export") {
        &root
    } else {
        root.find("export")
            .ok_or_else(|| anyhow::anyhow!("not a KiCad netlist: no (export …)"))?
    };
    let text = |node: &SexpNode, tag: &str| node.find_str(tag).unwrap_or_default().to_string();

    let mut net_names = Vec::new();
    let mut pins: std::collections::HashMap<String, Vec<serde_json::Value>> =
        std::collections::HashMap::new();
    for net in export
        .find("nets")
        .map(|n| n.find_all("net"))
        .unwrap_or_default()
    {
        let name = text(net, "name");
        let unconnected = name.starts_with("unconnected-");
        if !unconnected {
            net_names.push(name.clone());
        }
        for node in net.find_all("node") {
            // KiCad 10 writes a pin's function as `<name>_<number>`, so `EN` on
            // pin 3 arrives as `EN_3`; the summary reports the name itself.
            let number = text(node, "pin");
            let function = text(node, "pinfunction");
            let pin_name = function
                .strip_suffix(&format!("_{number}"))
                .unwrap_or(&function);
            pins.entry(text(node, "ref")).or_default().push(json!({
                "number": number,
                "name": pin_name,
                "net": if unconnected { "~" } else { name.as_str() },
            }));
        }
    }
    net_names.sort();

    let components: Vec<serde_json::Value> = export
        .find("components")
        .map(|c| c.find_all("comp"))
        .unwrap_or_default()
        .into_iter()
        .map(|comp| {
            let reference = text(comp, "ref");
            let lib_id = comp
                .find("libsource")
                .map(|l| format!("{}:{}", text(l, "lib"), text(l, "part")))
                .unwrap_or_default();
            let sheet = comp
                .find("sheetpath")
                .map(|s| text(s, "names"))
                .unwrap_or_default();
            let mut comp_pins = pins.remove(&reference).unwrap_or_default();
            comp_pins.sort_by_key(|p| {
                let number = p["number"].as_str().unwrap_or_default().to_string();
                (number.len(), number)
            });
            json!({
                "reference": reference,
                "value": text(comp, "value"),
                "footprint": text(comp, "footprint"),
                "lib_id": lib_id,
                "sheet": sheet,
                "pin_count": comp_pins.len(),
                "pins": comp_pins
            })
        })
        .collect();

    Ok(json!({
        "schematic_scope": "hierarchy",
        "component_count": components.len(),
        "net_count": net_names.len(),
        "nets": net_names,
        "components": components
    }))
}

/// ERC positions ride on the entry itself as a pair of keys, not as a nested
/// object. A location is `x`/`y`; the raw KiCad coordinate kept when the
/// writing version could not be classified is deliberately not, because it is
/// not a location and a caller reading only `x`/`y` must not pick it up.
fn flatten_pos(
    entry: &mut serde_json::Value,
    pos: Option<&cli::ReportPos>,
    (x_key, y_key): (&str, &str),
) {
    if let Some(pos) = pos {
        entry[x_key] = json!(pos.x);
        entry[y_key] = json!(pos.y);
    }
}

const LOCATION_KEYS: (&str, &str) = ("x", "y");
const KICAD_REPORTED_KEYS: (&str, &str) = ("kicad_reported_x", "kicad_reported_y");

/// Shape an ERC run into the tool's response: the violations at or above
/// `min_severity`, and what the coordinates on them are worth.
/// Apply `change` to every string in `value`, in place.
fn map_strings(value: &mut serde_json::Value, change: &dyn Fn(&str) -> String) {
    match value {
        serde_json::Value::String(text) => *text = change(text),
        serde_json::Value::Array(items) => {
            for item in items {
                map_strings(item, change);
            }
        }
        serde_json::Value::Object(fields) => {
            for item in fields.values_mut() {
                map_strings(item, change);
            }
        }
        _ => {}
    }
}

fn erc_response(report: &cli::ErcReport, min_severity: &str) -> serde_json::Value {
    let severity_rank = |s: &str| match s {
        "error" => 2,
        "warning" => 1,
        _ => 0,
    };
    let min_rank = severity_rank(min_severity);

    let filtered: Vec<serde_json::Value> = report
        .violations
        .iter()
        .filter(|v| severity_rank(&v.severity) >= min_rank)
        .map(|v| {
            let items: Vec<serde_json::Value> = v
                .items
                .iter()
                .map(|item| {
                    let mut entry = json!({ "description": item.description });
                    flatten_pos(&mut entry, item.pos.as_ref(), LOCATION_KEYS);
                    flatten_pos(
                        &mut entry,
                        item.kicad_reported_pos.as_ref(),
                        KICAD_REPORTED_KEYS,
                    );
                    if let Some(uuid) = &item.uuid {
                        entry["uuid"] = json!(uuid);
                    }
                    entry
                })
                .collect();
            let mut entry = json!({
                "severity": v.severity,
                "description": v.description,
                // KiCad's stable key for the rule; `description` is prose.
                "rule": v.rule,
                // A pin conflict names two pins, and `description` above
                // carries only the first.
                "items": items,
            });
            if let Some(sheet) = &v.sheet {
                entry["sheet"] = json!(sheet);
            }
            // The violation's own x/y predate `items` and stay the first
            // item's — including when that item's coordinate was withheld.
            if let Some(first) = v.items.first() {
                flatten_pos(&mut entry, first.pos.as_ref(), LOCATION_KEYS);
                flatten_pos(
                    &mut entry,
                    first.kicad_reported_pos.as_ref(),
                    KICAD_REPORTED_KEYS,
                );
            }
            entry
        })
        .collect();

    let error_count = filtered.iter().filter(|v| v["severity"] == "error").count();
    let warning_count = filtered
        .iter()
        .filter(|v| v["severity"] == "warning")
        .count();

    json!({
        "total": filtered.len(),
        "errors": error_count,
        "warnings": warning_count,
        // What the positions above are worth. KiCad's ERC JSON writer reported
        // every coordinate at 1/100 of its true value up to 10.0.6 (#541,
        // kicad#25582), so a caller cannot read x/y without knowing which side
        // of that fix wrote the report.
        "coordinates": report.coordinates,
        "violations": filtered
    })
}

async fn handle_run_erc(
    args: &serde_json::Value,
    ctx: &ToolContext,
) -> anyhow::Result<CallToolResult> {
    let sch_path = get_path(args, "schematic")?;
    let min_severity = args["severity"].as_str().unwrap_or("warning");

    let owning_root = match owning_project_root(&sch_path) {
        Ok(root) => root,
        Err(error) => return Ok(error.into_tool_result()),
    };
    if let Some(root) = owning_root {
        // Structured, not free text: a caller can react to `invalid_argument`
        // on `schematic` by retrying against the named root, which is exactly
        // what the message says to do.
        let reason = format!(
            "{} is a sheet inside the project rooted at {}, not a project root of its own. \
             kicad-cli treats the file it is handed as the root and looks for a .kicad_pro \
             beside it, so the project's sym-lib-table is never read and every symbol from a \
             project library is reported as an unknown library — violations that describe the \
             invocation, not the design. ERC covers the whole hierarchy in any case: run it on \
             {}.",
            sch_path.display(),
            root.display(),
            root.display()
        );
        return Ok(CallToolResult::error_kind(
            crate::mcp::error::ToolErrorKind::InvalidArgument {
                field: "schematic".to_string(),
                reason: reason.clone(),
            },
            reason,
        ));
    }

    // kicad-cli runs on a copy: on the project itself it creates
    // `<project>.kicad_prl` there (measured on kicad-cli 10.0.7), and this
    // tool only reads. For ERC to see what it sees on the project, the copy
    // carries the project's library tables, with `${KIPRJMOD}` pointing at
    // the project, and its relative `Sim.Library` model paths are made
    // absolute, as the simulation's copy does: kicad-cli resolves both
    // against the folder of the file it is given. Measured on kicad-cli
    // 10.0.8, the reports then match on the demos in
    // `erc_live_on_a_copy_matches_the_project`.
    if !sch_path.is_file() {
        return Ok(CallToolResult::error(format!(
            "Schematic {} does not exist or is not a regular file",
            sch_path.display()
        )));
    }
    let root = sch_path.clone();
    let copied = run_walk(move || {
        let staging = tempfile::Builder::new()
            .prefix("copperpour-erc-")
            .tempdir()?;
        let hierarchy = sheet_hierarchy(&root)?;
        let project_dir = crate::sheet_copy::written_absolute(&root)?
            .parent()
            .map(Path::to_path_buf)
            .unwrap_or_default();
        let unread = hierarchy.unread.clone();
        let models = PathBuf::from(copperpour_sexp::paths::display_path(&project_dir));
        let into = staging.path().join("project");
        let layout =
            crate::simulation::snapshot::copy_every_sheet(&root, hierarchy, &into, &models)?;
        // A root the walk could not read was not copied; kicad-cli would only
        // fail to load the copy.
        if !layout.copied_root.is_file() {
            return Err(crate::sheet_copy::SheetHierarchyInvalid(format!(
                "the schematic {} cannot be read: {}",
                root.display(),
                unread.join("; ")
            ))
            .into());
        }
        let copy_dir = layout
            .copied_root
            .parent()
            .map(Path::to_path_buf)
            .unwrap_or_default();
        crate::sheet_copy::copy_library_tables(&project_dir, &copy_dir)?;
        Ok((staging, layout.copied_root, into, layout.common))
    })
    .await;
    let (_staging, copied_root, copy_folder, project_folder) = match copied {
        Ok(copied) => copied,
        Err(error) => {
            return Ok(CallToolResult::error(format!(
                "Could not copy the schematic for kicad-cli, so ERC did not run: {error:#}"
            )))
        }
    };
    // kicad-cli's messages name files in the copy, which is removed when this
    // call returns; the caller knows the project's files. A path in the copy
    // is the project's path with the copy folder in place of `project_folder`.
    let to_project = |text: &str| {
        text.replace(
            &*copy_folder.to_string_lossy(),
            &project_folder.to_string_lossy(),
        )
    };
    let report = cli::run_erc_on_private_copy(&ctx.config.kicad_cli, &copied_root)
        .await
        .map_err(|error| anyhow::anyhow!(to_project(&format!("{error:#}"))))?;
    let mut response = erc_response(&report, min_severity);
    map_strings(&mut response, &to_project);

    // Optionally write the report to a file. The whole response goes in, not
    // the violation array alone: the file is the copy that gets handed to
    // another tool or another person, and a coordinate must not travel
    // without the `coordinates` block saying what it is worth.
    if let Some(out_path) = args["output"].as_str() {
        std::fs::write(out_path, serde_json::to_string_pretty(&response)?)?;
    }

    Ok(CallToolResult::json(&response))
}

async fn handle_fix_connectivity(
    args: &serde_json::Value,
    _ctx: &ToolContext,
) -> anyhow::Result<CallToolResult> {
    let sch_path = get_path(args, "schematic")?;
    let snap_tol = args["snap_tolerance"].as_f64().unwrap_or(0.05);
    let dry_run = args["dry_run"].as_bool().unwrap_or(false);
    let exact_tol = 0.01_f64;

    let (content, tree) = read_schematic(&sch_path)?;
    let wires = extract_wires(&tree);
    let labels = extract_labels(&tree);

    // Collect all valid snap targets: pin endpoints + label positions + wire endpoints
    let mut snap_targets: Vec<(f64, f64)> = Vec::new();

    for (pin, transform) in placed_pins(&tree) {
        snap_targets.push(pin_endpoint(&pin, transform));
    }
    for l in &labels {
        snap_targets.push((l.x, l.y));
    }
    for w in &wires {
        snap_targets.push((w.x1, w.y1));
        snap_targets.push((w.x2, w.y2));
    }

    let mut fixes = Vec::new();

    for w in &wires {
        for (is_start, (px, py)) in &[(true, (w.x1, w.y1)), (false, (w.x2, w.y2))] {
            let px = *px;
            let py = *py;
            // Count how many targets are exactly at this point
            // (count >= 2 → there is at least one other connected thing)
            let exact_count = snap_targets
                .iter()
                .filter(|(tx, ty)| points_coincident(px, py, *tx, *ty, exact_tol))
                .count();

            if exact_count >= 2 {
                continue; // already connected
            }
            // Also consider T-junctions (endpoint in middle of another wire)
            if wires.iter().any(|w2| {
                point_on_segment(px, py, w2.x1, w2.y1, w2.x2, w2.y2, exact_tol)
                    && !points_coincident(px, py, w2.x1, w2.y1, exact_tol)
                    && !points_coincident(px, py, w2.x2, w2.y2, exact_tol)
            }) {
                continue; // T-junction — already connected
            }

            // A geometric near miss is still ambiguous when two distinct
            // destinations are in range. Refuse instead of depending on file
            // order to choose one.
            let mut raw_near = Vec::new();
            for &(tx, ty) in &snap_targets {
                let dist = ((px - tx).powi(2) + (py - ty).powi(2)).sqrt();
                let own_other_endpoint = if *is_start {
                    (w.x2, w.y2)
                } else {
                    (w.x1, w.y1)
                };
                if dist > exact_tol
                    && dist <= snap_tol
                    && !points_coincident(
                        tx,
                        ty,
                        own_other_endpoint.0,
                        own_other_endpoint.1,
                        exact_tol,
                    )
                {
                    raw_near.push((tx, ty));
                }
            }
            let near = distinct_geometric_destinations(&raw_near, exact_tol);
            if near.len() > 1 {
                let target = format!(
                    "wire {} {} endpoint at ({px}, {py})",
                    w.uuid.as_deref().unwrap_or("without UUID"),
                    if *is_start { "start" } else { "end" }
                );
                let candidates = near
                    .iter()
                    .map(|(x, y)| format!("({x}, {y})"))
                    .collect::<Vec<_>>()
                    .join(", ");
                return Ok(stale_connectivity_target(
                    target,
                    format!("more than one snap destination was observed: {candidates}"),
                ));
            }

            if let Some(&(tx, ty)) = near.first() {
                let Some(uuid) = &w.uuid else {
                    let target = format!("wire endpoint at ({px}, {py})");
                    return Ok(stale_connectivity_target(
                        target,
                        "the wire has no UUID and cannot be identified after a concurrent edit",
                    ));
                };
                fixes.push(PlannedWireFix {
                    uuid: uuid.clone(),
                    endpoint: if *is_start {
                        WireEndpoint::Start
                    } else {
                        WireEndpoint::End
                    },
                    from: (px, py),
                    // A pin endpoint is an f64 sum: 101.6 - 3.81 is
                    // 97.78999999999999. Plan the point KiCad writes (#766).
                    to: (round6(tx), round6(ty)),
                });
            }
        }
    }

    // When two loose wire ends see only each other, the independently planned
    // fixes point in opposite directions. Applying both would merely swap the
    // coordinates and leave the wires disconnected. Keep the target with the
    // lexicographically smaller stable item key stationary and move only its
    // peer onto it.
    let mut keep = vec![true; fixes.len()];
    for left in 0..fixes.len() {
        for right in (left + 1)..fixes.len() {
            if points_coincident(
                fixes[left].from.0,
                fixes[left].from.1,
                fixes[right].to.0,
                fixes[right].to.1,
                exact_tol,
            ) && points_coincident(
                fixes[left].to.0,
                fixes[left].to.1,
                fixes[right].from.0,
                fixes[right].from.1,
                exact_tol,
            ) {
                if fixes[left].stable_key() <= fixes[right].stable_key() {
                    keep[left] = false;
                } else {
                    keep[right] = false;
                }
            }
        }
    }
    fixes = fixes
        .into_iter()
        .zip(keep)
        .filter_map(|(fix, keep)| keep.then_some(fix))
        .collect();

    // Resolve every target structurally before constructing a replacement. A
    // failure refuses the whole operation and leaves the document unchanged.
    let mut file_edits = Vec::with_capacity(fixes.len());
    for fix in &fixes {
        let (start, end) = match wire_endpoint_block(&content, &fix.uuid, fix.endpoint) {
            Ok(range) => range,
            Err(error) => return Ok(error.into_result()),
        };
        let tag = parse_sexp(&content[start..end])
            .ok()
            .and_then(|node| node.head().map(ToOwned::to_owned))
            .unwrap_or_else(|| "xy".to_owned());
        file_edits.push(SexpEdit::replace(
            start,
            end,
            format!("({tag} {} {})", fix.to.0, fix.to.1),
        ));
    }

    if dry_run || fixes.is_empty() {
        return Ok(CallToolResult::json(&json!({
            "fixes_found": fixes.len(),
            "applied": false,
            "dry_run": dry_run,
            "fixes": fixes.iter().map(PlannedWireFix::as_json).collect::<Vec<_>>()
        })));
    }

    let new_content = apply_edits(content.clone(), file_edits);
    if let Err(error) = write_atomic_if_unchanged(&sch_path, &content, &new_content) {
        if let Some(refusal) = connectivity_write_refusal(&sch_path, &error) {
            return Ok(refusal);
        }
        return Err(error.into());
    }

    // Never report the requested coordinates as though they were committed.
    // Reparse the saved document and derive every returned endpoint from it.
    let (committed, _) = read_schematic(&sch_path)?;
    let mut observed = Vec::with_capacity(fixes.len());
    for fix in &fixes {
        let actual = match observed_wire_endpoint(&committed, &fix.uuid, fix.endpoint) {
            Ok(point) => point,
            Err(error) => return Ok(error.into_result()),
        };
        if !points_coincident(actual.0, actual.1, fix.to.0, fix.to.1, 1e-9) {
            return Ok(stale_connectivity_target(
                format!("wire {} {} endpoint", fix.uuid, fix.endpoint.name()),
                format!(
                    "committed readback was ({}, {}) instead of ({}, {})",
                    actual.0, actual.1, fix.to.0, fix.to.1
                ),
            ));
        }
        observed.push(json!({
            "wire_uuid": fix.uuid,
            "endpoint": fix.endpoint.name(),
            "from": { "x": fix.from.0, "y": fix.from.1 },
            "to": { "x": actual.0, "y": actual.1 }
        }));
    }

    Ok(CallToolResult::json(&json!({
        "fixes_found": observed.len(),
        "applied": !observed.is_empty(),
        "dry_run": false,
        "fixes": observed
    })))
}

/// Collapse different schematic objects that identify the same geometric
/// destination. Ambiguity is about coordinates, not how many pins, labels, or
/// wire endpoints happen to coexist there.
fn distinct_geometric_destinations(candidates: &[(f64, f64)], tolerance: f64) -> Vec<(f64, f64)> {
    let mut destinations = Vec::new();
    for &(x, y) in candidates {
        if !destinations
            .iter()
            .any(|&(dx, dy)| points_coincident(x, y, dx, dy, tolerance))
        {
            destinations.push((x, y));
        }
    }
    destinations
}

#[derive(Clone, Copy, Debug)]
enum WireEndpoint {
    Start,
    End,
}

impl WireEndpoint {
    fn name(self) -> &'static str {
        match self {
            Self::Start => "start",
            Self::End => "end",
        }
    }
}

#[derive(Debug)]
struct PlannedWireFix {
    uuid: String,
    endpoint: WireEndpoint,
    from: (f64, f64),
    to: (f64, f64),
}

impl PlannedWireFix {
    fn stable_key(&self) -> (&str, &'static str) {
        (&self.uuid, self.endpoint.name())
    }

    fn as_json(&self) -> serde_json::Value {
        json!({
            "wire_uuid": self.uuid,
            "endpoint": self.endpoint.name(),
            "from": { "x": self.from.0, "y": self.from.1 },
            "to": { "x": self.to.0, "y": self.to.1 }
        })
    }
}

#[derive(Debug)]
enum ConnectivityTargetError {
    Ambiguous {
        target: String,
        candidates: Vec<String>,
    },
    Stale {
        target: String,
        reason: String,
    },
}

impl ConnectivityTargetError {
    fn into_result(self) -> CallToolResult {
        match self {
            Self::Ambiguous { target, candidates } => stale_connectivity_target(
                target,
                format!(
                    "more than one schematic item identifies the target: {}",
                    candidates.join(", ")
                ),
            ),
            Self::Stale { target, reason } => stale_connectivity_target(target, reason),
        }
    }
}

fn stale_connectivity_target(
    target: impl Into<String>,
    reason: impl Into<String>,
) -> CallToolResult {
    let target = target.into();
    let reason = reason.into();
    CallToolResult::error_kind(
        ToolErrorKind::StaleTarget {
            target: target.clone(),
            reason: reason.clone(),
        },
        format!("cannot safely edit {target}: {reason}"),
    )
}

fn connectivity_write_refusal(path: &Path, error: &SexpError) -> Option<CallToolResult> {
    let reason = match error {
        SexpError::Conflict { .. } => {
            "the schematic changed after connectivity fixes were planned; reload and retry"
        }
        SexpError::KiCadEditorLocked { .. } => {
            return Some(stale_connectivity_target(
                path.display().to_string(),
                copperpour_sexp::writer::schematic_lock_message(path),
            ));
        }
        _ => return None,
    };
    Some(stale_connectivity_target(
        path.display().to_string(),
        reason,
    ))
}

fn node_uuid(node: &SexpNode) -> Option<&str> {
    node.find("uuid")
        .and_then(|uuid| uuid.get(1))
        .and_then(SexpNode::as_str)
}

fn wire_block(content: &str, uuid: &str) -> Result<(usize, usize), ConnectivityTargetError> {
    let target = format!("wire UUID {uuid}");
    let mut matches = Vec::new();
    for (start, end) in find_direct_child_blocks(content, "kicad_sch") {
        let Ok(node) = parse_sexp(&content[start..end]) else {
            continue;
        };
        if node_uuid(&node) == Some(uuid) {
            matches.push((start, end, node.head().unwrap_or("unknown").to_owned()));
        }
    }

    match matches.as_slice() {
        [] => Err(ConnectivityTargetError::Stale {
            target,
            reason: "no top-level schematic item has that UUID".to_owned(),
        }),
        [(start, end, kind)] if kind == "wire" => Ok((*start, *end)),
        [(_, _, kind)] => Err(ConnectivityTargetError::Stale {
            target,
            reason: format!("the UUID identifies a {kind}, not a wire"),
        }),
        _ => Err(ConnectivityTargetError::Ambiguous {
            target,
            candidates: matches
                .iter()
                .map(|(start, _, kind)| format!("{kind} at byte {start}"))
                .collect(),
        }),
    }
}

fn wire_endpoint_block(
    content: &str,
    uuid: &str,
    endpoint: WireEndpoint,
) -> Result<(usize, usize), ConnectivityTargetError> {
    let (wire_start, wire_end) = wire_block(content, uuid)?;
    let wire = &content[wire_start..wire_end];
    let pts = direct_children_with_tag(wire, "wire", "pts");
    let legacy_start = direct_children_with_tag(wire, "wire", "start");
    let legacy_end = direct_children_with_tag(wire, "wire", "end");
    let target = format!("wire UUID {uuid} {} endpoint", endpoint.name());

    if pts.len() == 1 && legacy_start.is_empty() && legacy_end.is_empty() {
        let (pts_start, pts_end) = pts[0];
        let pts_source = &wire[pts_start..pts_end];
        let xy = direct_children_with_tag(pts_source, "pts", "xy");
        if xy.len() != 2 {
            return Err(ConnectivityTargetError::Stale {
                target,
                reason: format!("expected exactly two xy points, observed {}", xy.len()),
            });
        }
        let (start, end) = xy[match endpoint {
            WireEndpoint::Start => 0,
            WireEndpoint::End => 1,
        }];
        return Ok((wire_start + pts_start + start, wire_start + pts_start + end));
    }

    if pts.is_empty() && legacy_start.len() == 1 && legacy_end.len() == 1 {
        let (start, end) = match endpoint {
            WireEndpoint::Start => legacy_start[0],
            WireEndpoint::End => legacy_end[0],
        };
        return Ok((wire_start + start, wire_start + end));
    }

    Err(ConnectivityTargetError::Stale {
        target,
        reason: "wire endpoint representation is missing or structurally ambiguous".to_owned(),
    })
}

fn observed_wire_endpoint(
    content: &str,
    uuid: &str,
    endpoint: WireEndpoint,
) -> Result<(f64, f64), ConnectivityTargetError> {
    let (start, end) = wire_endpoint_block(content, uuid, endpoint)?;
    let node =
        parse_sexp(&content[start..end]).map_err(|error| ConnectivityTargetError::Stale {
            target: format!("wire UUID {uuid} {} endpoint", endpoint.name()),
            reason: error.to_string(),
        })?;
    let x = node
        .get_f64(1)
        .ok_or_else(|| ConnectivityTargetError::Stale {
            target: format!("wire UUID {uuid} {} endpoint", endpoint.name()),
            reason: "x coordinate is missing".to_owned(),
        })?;
    let y = node
        .get_f64(2)
        .ok_or_else(|| ConnectivityTargetError::Stale {
            target: format!("wire UUID {uuid} {} endpoint", endpoint.name()),
            reason: "y coordinate is missing".to_owned(),
        })?;
    Ok((x, y))
}

#[cfg(test)]
mod netlist_summary_tests {
    use super::*;
    #[cfg(windows)]
    use crate::sheet_copy::sheet_reference;
    use crate::sheet_copy::{expand_text_variables, MAX_SHEET_FILES};
    use crate::tools::ServerConfig;
    use std::io::Write;
    use std::sync::Arc;

    /// R1 with pin 2 wired to a `power:GND` symbol, and pin 1 on a plain label.
    /// The rail is the case that used to disappear.
    const SCH: &str = include_str!("../../tests/fixtures/power_rail.kicad_sch");
    const ECC83: &str = include_str!("../../tests/fixtures/ecc83_multiunit.kicad_sch");

    /// A schematic whose only content is sheets naming `files`.
    fn sheets(files: &[&str]) -> String {
        let mut text = String::from("(kicad_sch (version 20250114) (generator \"eeschema\")\n");
        for (index, file) in files.iter().enumerate() {
            text.push_str(&format!(
                "  (sheet (property \"Sheetname\" \"S{index}\") (property \"Sheetfile\" \"{}\"))\n",
                // KiCad writes sheet file names with forward slashes.
                file.replace('\\', "/")
            ));
        }
        text.push_str(")\n");
        text
    }

    /// The names of every file below `dir`, relative to it, sorted.
    fn listing(dir: &Path) -> Vec<String> {
        fn walk(base: &Path, dir: &Path, out: &mut Vec<String>) {
            for entry in std::fs::read_dir(dir).unwrap().flatten() {
                let path = entry.path();
                if path.is_dir() {
                    walk(base, &path, out);
                } else {
                    out.push(
                        path.strip_prefix(base)
                            .unwrap()
                            .to_string_lossy()
                            .replace('\\', "/"),
                    );
                }
            }
        }
        let mut out = Vec::new();
        walk(dir, dir, &mut out);
        out.sort();
        out
    }

    /// The copy keeps every sheet's place relative to the others, including
    /// a sheet in a sibling folder of the project, leaves a missing sheet out,
    /// and ends on a cycle.
    #[test]
    fn the_copy_keeps_the_sheets_layout_and_skips_missing_sheets() {
        let tmp = tempfile::tempdir().unwrap();
        let project = tmp.path().join("work/project");
        std::fs::create_dir_all(project.join("sub")).unwrap();
        std::fs::create_dir_all(tmp.path().join("work/common")).unwrap();
        std::fs::write(
            project.join("top.kicad_sch"),
            sheets(&["sub/a.kicad_sch", "../common/p.kicad_sch", "gone.kicad_sch"]),
        )
        .unwrap();
        // b names the root again: a cycle.
        std::fs::write(project.join("sub/a.kicad_sch"), sheets(&["b.kicad_sch"])).unwrap();
        std::fs::write(
            project.join("sub/b.kicad_sch"),
            sheets(&["../top.kicad_sch"]),
        )
        .unwrap();
        std::fs::write(
            tmp.path().join("work/common/p.kicad_sch"),
            "not a schematic",
        )
        .unwrap();
        std::fs::write(project.join("top.kicad_pro"), "{}").unwrap();
        std::fs::write(project.join("unrelated.txt"), "").unwrap();

        let into = tmp.path().join("copy");
        let hierarchy = sheet_hierarchy(&project.join("top.kicad_sch")).unwrap();
        assert_eq!(hierarchy.cycles.len(), 1, "{:?}", hierarchy.cycles);
        assert!(
            hierarchy.cycles[0].ends_with("top.kicad_sch"),
            "{:?}",
            hierarchy.cycles
        );
        let copied_root = copy(&project.join("top.kicad_sch"), &into);

        assert_eq!(copied_root, into.join("project/top.kicad_sch"));
        assert_eq!(
            listing(&into),
            vec![
                "common/p.kicad_sch",
                "project/sub/a.kicad_sch",
                "project/sub/b.kicad_sch",
                "project/top.kicad_pro",
                "project/top.kicad_sch",
            ]
        );
    }

    /// [`sheet_hierarchy`] then [`copy_hierarchy`], as the summary does.
    fn copy(root: &Path, into: &Path) -> PathBuf {
        let hierarchy = sheet_hierarchy(root).unwrap();
        copy_hierarchy(root, &hierarchy, into, None).unwrap()
    }

    #[tokio::test]
    async fn a_missing_root_is_an_error() {
        let tmp = tempfile::tempdir().unwrap();
        let ctx = ToolContext::new(
            ServerConfig::default(),
            Arc::new(crate::router::ToolRouter::new()),
        );
        let result = handle_export_netlist_summary(
            &json!({ "schematic": tmp.path().join("none.kicad_sch"), "schematic_scope": "hierarchy" }),
            &ctx,
        )
        .await
        .unwrap();
        assert!(result.is_error);
        let crate::mcp::protocol::ToolContent::Text { text } = &result.content[0] else {
            panic!("expected text content");
        };
        assert!(text.contains("does not exist"), "{text}");
    }

    /// eeschema loads every top-level sheet the project lists when the file
    /// given is one of them, so the copy holds them all; a listed sheet that
    /// does not exist is reported, as KiCad leaves it out without a message.
    #[test]
    fn the_projects_other_top_level_sheets_are_copied() {
        let tmp = tempfile::tempdir().unwrap();
        let project = tmp.path().join("project");
        std::fs::create_dir_all(project.join("second")).unwrap();
        std::fs::write(project.join("top.kicad_sch"), sheets(&[])).unwrap();
        std::fs::write(
            project.join("second/power.kicad_sch"),
            sheets(&["rail.kicad_sch"]),
        )
        .unwrap();
        std::fs::write(project.join("second/rail.kicad_sch"), sheets(&[])).unwrap();
        let declared = json!({ "schematic": { "top_level_sheets": [
            { "filename": "top.kicad_sch", "name": "top" },
            { "filename": "second/power.kicad_sch", "name": "power" },
            { "filename": "gone.kicad_sch", "name": "gone" },
        ] } });
        std::fs::write(project.join("top.kicad_pro"), declared.to_string()).unwrap();

        let root = project.join("top.kicad_sch");
        let hierarchy = sheet_hierarchy(&root).unwrap();
        assert_eq!(hierarchy.missing, vec![project.join("gone.kicad_sch")]);
        let into = tmp.path().join("copy");
        copy_hierarchy(&root, &hierarchy, &into, None).unwrap();
        assert_eq!(
            listing(&into),
            vec![
                "second/power.kicad_sch",
                "second/rail.kicad_sch",
                "top.kicad_pro",
                "top.kicad_sch",
            ]
        );

        // Control: when the file given is not listed, eeschema loads it alone.
        std::fs::write(project.join("other.kicad_sch"), sheets(&[])).unwrap();
        std::fs::copy(
            project.join("top.kicad_pro"),
            project.join("other.kicad_pro"),
        )
        .unwrap();
        let alone = sheet_hierarchy(&project.join("other.kicad_sch")).unwrap();
        assert_eq!(alone.copied, vec![project.join("other.kicad_sch")]);
        assert!(alone.missing.is_empty());
    }

    /// eeschema expands text variables in a sheet's file name before it
    /// resolves it; an unknown variable is left as written, so the sheet is
    /// reported missing.
    #[test]
    fn text_variables_in_a_sheet_file_name_are_expanded() {
        let tmp = tempfile::tempdir().unwrap();
        let project = tmp.path().join("project");
        std::fs::create_dir_all(project.join("sub")).unwrap();
        std::fs::write(
            project.join("top.kicad_sch"),
            sheets(&[
                "${D}/a.kicad_sch",
                "${PROJECTNAME}-b.kicad_sch",
                "${UNKNOWN}/c.kicad_sch",
            ]),
        )
        .unwrap();
        std::fs::write(project.join("sub/a.kicad_sch"), sheets(&[])).unwrap();
        std::fs::write(project.join("top-b.kicad_sch"), sheets(&[])).unwrap();
        std::fs::write(
            project.join("top.kicad_pro"),
            json!({ "text_variables": { "D": "sub" } }).to_string(),
        )
        .unwrap();

        let hierarchy = sheet_hierarchy(&project.join("top.kicad_sch")).unwrap();
        assert_eq!(
            hierarchy.missing,
            vec![project.join("${UNKNOWN}/c.kicad_sch")]
        );
        let into = tmp.path().join("copy");
        copy_hierarchy(&project.join("top.kicad_sch"), &hierarchy, &into, None).unwrap();
        assert_eq!(
            listing(&into),
            vec![
                "sub/a.kicad_sch",
                "top-b.kicad_sch",
                "top.kicad_pro",
                "top.kicad_sch"
            ]
        );
    }

    /// A sheet named by an absolute path is read where it is, so it is not
    /// copied, and it does not widen the copy to a folder all files share.
    /// Not copying it would be wrong if a relative path reached the same file
    /// as well, since the copy then needs it in place; that case is
    /// `a_sheet_named_both_ways_is_still_copied`.
    #[test]
    fn a_sheet_named_by_an_absolute_path_is_not_copied() {
        let tmp = tempfile::tempdir().unwrap();
        let project = tmp.path().join("project");
        let library = tmp.path().join("library");
        std::fs::create_dir_all(&project).unwrap();
        std::fs::create_dir_all(&library).unwrap();
        let shared = library.join("psu.kicad_sch");
        std::fs::write(&shared, sheets(&["gone.kicad_sch"])).unwrap();
        std::fs::write(
            project.join("top.kicad_sch"),
            sheets(&[&shared.to_string_lossy()]),
        )
        .unwrap();

        let root = project.join("top.kicad_sch");
        let hierarchy = sheet_hierarchy(&root).unwrap();
        assert_eq!(hierarchy.copied, vec![root.clone()]);
        // The summary leaves it where it is, for kicad-cli to read.
        assert_eq!(hierarchy.in_place, vec![shared.clone()]);
        // Its own sheets are still checked.
        assert_eq!(hierarchy.missing, vec![library.join("gone.kicad_sch")]);
        let into = tmp.path().join("copy");
        let copied_root = copy_hierarchy(&root, &hierarchy, &into, None).unwrap();
        assert_eq!(copied_root, into.join("top.kicad_sch"));
    }

    /// eeschema loads a file once per text of its path, so a file
    /// reached through a symbolic link has its own sheets resolved in the
    /// linked folder as well.
    #[cfg(unix)]
    #[test]
    fn a_file_reached_through_a_link_has_its_sheets_copied_there() {
        let tmp = tempfile::tempdir().unwrap();
        let project = tmp.path().join("project");
        std::fs::create_dir_all(project.join("a")).unwrap();
        std::os::unix::fs::symlink("a", project.join("b")).unwrap();
        std::fs::write(
            project.join("top.kicad_sch"),
            sheets(&["a/x.kicad_sch", "b/x.kicad_sch"]),
        )
        .unwrap();
        std::fs::write(project.join("a/x.kicad_sch"), sheets(&["y.kicad_sch"])).unwrap();
        std::fs::write(project.join("a/y.kicad_sch"), sheets(&[])).unwrap();

        let into = tmp.path().join("copy");
        copy(&project.join("top.kicad_sch"), &into);
        assert_eq!(
            listing(&into),
            vec![
                "a/x.kicad_sch",
                "a/y.kicad_sch",
                "b/x.kicad_sch",
                "b/y.kicad_sch",
                "top.kicad_sch",
            ]
        );
    }

    /// A link that names its own folder makes the paths grow with each
    /// level. The walk still ends: the system refuses a path through too
    /// many links (40 on Linux), so the deepest path is a missing file.
    #[cfg(unix)]
    #[test]
    fn a_link_to_its_own_folder_ends_the_walk() {
        let tmp = tempfile::tempdir().unwrap();
        let project = tmp.path().join("project");
        std::fs::create_dir_all(&project).unwrap();
        std::os::unix::fs::symlink(".", project.join("loop")).unwrap();
        std::fs::write(
            project.join("top.kicad_sch"),
            sheets(&["loop/top.kicad_sch"]),
        )
        .unwrap();
        let hierarchy = sheet_hierarchy(&project.join("top.kicad_sch")).unwrap();
        assert!(hierarchy.copied.len() < MAX_SHEET_FILES);
        assert_eq!(hierarchy.missing.len(), 1);
    }

    /// A file first reached through an absolute path is not copied; when a
    /// relative path reaches it as well, the copy needs it there. The walk
    /// takes the later reference first, so the absolute one is listed last.
    #[test]
    fn a_sheet_named_both_ways_is_still_copied() {
        let tmp = tempfile::tempdir().unwrap();
        let project = tmp.path().join("project");
        std::fs::create_dir_all(project.join("sub")).unwrap();
        let absolute = project.join("sub/a.kicad_sch");
        std::fs::write(&absolute, sheets(&[])).unwrap();
        std::fs::write(
            project.join("top.kicad_sch"),
            sheets(&["sub/a.kicad_sch", &absolute.to_string_lossy()]),
        )
        .unwrap();
        let hierarchy = sheet_hierarchy(&project.join("top.kicad_sch")).unwrap();
        assert!(
            hierarchy.copied.contains(&absolute),
            "{:?}",
            hierarchy.copied
        );
    }

    /// A sheet that cannot be parsed is copied, so kicad-cli meets the same
    /// file, and reported, because the sheets it names are unknown.
    #[test]
    fn a_sheet_that_does_not_parse_is_reported() {
        let tmp = tempfile::tempdir().unwrap();
        let project = tmp.path().join("project");
        std::fs::create_dir_all(&project).unwrap();
        std::fs::write(project.join("top.kicad_sch"), sheets(&["a.kicad_sch"])).unwrap();
        std::fs::write(project.join("a.kicad_sch"), b"(kicad_sch \xff\xfe").unwrap();
        let hierarchy = sheet_hierarchy(&project.join("top.kicad_sch")).unwrap();
        assert!(hierarchy.copied.contains(&project.join("a.kicad_sch")));
        assert_eq!(hierarchy.unread.len(), 1, "{:?}", hierarchy.unread);
        assert!(hierarchy.unread[0].contains("a.kicad_sch"));
    }

    /// The project file is read only when it is a regular file: a FIFO would
    /// block the read, and a link to a device would fill memory.
    #[cfg(unix)]
    #[test]
    fn a_project_file_that_is_not_a_regular_file_is_refused() {
        let tmp = tempfile::tempdir().unwrap();
        std::fs::write(tmp.path().join("top.kicad_sch"), sheets(&[])).unwrap();
        std::os::unix::fs::symlink("/dev/zero", tmp.path().join("top.kicad_pro")).unwrap();
        let Err(error) = sheet_hierarchy(&tmp.path().join("top.kicad_sch")) else {
            panic!("a device as project file must be refused");
        };
        assert!(
            error.to_string().contains("not a regular file"),
            "{error:#}"
        );
        // Control: a regular project file is read.
        std::fs::remove_file(tmp.path().join("top.kicad_pro")).unwrap();
        std::fs::write(tmp.path().join("top.kicad_pro"), "{}").unwrap();
        sheet_hierarchy(&tmp.path().join("top.kicad_sch")).unwrap();
    }

    /// Only the plain `${NAME}` form is expanded; the rest of KiCad's syntax
    /// is reported rather than guessed, since a wrong guess names a
    /// different file.
    #[test]
    fn text_variable_syntax_beyond_the_plain_form_is_refused() {
        let variables = std::collections::HashMap::from([
            ("D".to_string(), "sub".to_string()),
            ("N".to_string(), "${D}".to_string()),
        ]);
        assert_eq!(
            expand_text_variables("${D}/a", &variables).unwrap(),
            "sub/a"
        );
        // An unknown name stays as written, as KiCad leaves it. This is wrong
        // for the names KiCad's project resolver supplies itself
        // (`CURRENT_DATE`, `VCSHASH` and the like), which the walk does not
        // know; such a sheet is then reported missing, and
        // `sheet_files_disagree` names the file kicad-cli loaded instead.
        assert_eq!(
            expand_text_variables("${X}/a", &variables).unwrap(),
            "${X}/a"
        );
        for text in ["${D", "${}", "\\${D}", "@{1+1}", "${${D}}", "${N}/a"] {
            assert!(expand_text_variables(text, &variables).is_err(), "{text}");
        }
    }

    /// On Windows a name with a drive but no root, or a root but no drive,
    /// resolves against the current drive or folder, which in the copy is
    /// not the project's.
    #[cfg(windows)]
    #[test]
    fn a_windows_name_with_half_a_drive_path_is_refused() {
        let dir = Path::new(r"C:\project");
        assert!(sheet_reference(r"\abs\x.kicad_sch", dir).is_err());
        assert!(sheet_reference(r"D:x.kicad_sch", dir).is_err());
        assert!(sheet_reference(r"D:\x.kicad_sch", dir).is_ok());
        assert!(sheet_reference(r"sub\x.kicad_sch", dir).is_ok());
    }

    /// kicad-cli that exits 0 without writing the netlist is reported with
    /// the file it should have written.
    #[cfg(unix)]
    #[tokio::test]
    async fn a_netlist_kicad_cli_did_not_write_is_reported() {
        let tmp = tempfile::tempdir().unwrap();
        std::fs::write(tmp.path().join("top.kicad_sch"), sheets(&[])).unwrap();
        let fake = cli::test_support::noop_cli(tmp.path());
        let ctx = ToolContext::new(
            ServerConfig {
                kicad_cli: fake.to_string_lossy().into_owned(),
                ..Default::default()
            },
            Arc::new(crate::router::ToolRouter::new()),
        );
        let result = handle_export_netlist_summary(
            &json!({ "schematic": tmp.path().join("top.kicad_sch"), "schematic_scope": "hierarchy" }),
            &ctx,
        )
        .await
        .unwrap();
        assert!(result.is_error);
        let crate::mcp::protocol::ToolContent::Text { text } = &result.content[0] else {
            panic!("expected text content");
        };
        assert!(text.contains("netlist.net"), "{text}");
    }

    /// Without a project file kicad-cli expands `${PROJECTNAME}` to nothing
    /// (measured on kicad-cli 10.0.7), so the walk must look for the same
    /// file; with one, it is the project file's name.
    #[test]
    fn projectname_is_empty_without_a_project_file() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("top.kicad_sch");
        std::fs::write(&root, sheets(&["${PROJECTNAME}_amp.kicad_sch"])).unwrap();
        std::fs::write(tmp.path().join("top_amp.kicad_sch"), sheets(&[])).unwrap();
        let alone = sheet_hierarchy(&root).unwrap();
        assert_eq!(alone.missing, vec![tmp.path().join("_amp.kicad_sch")]);
        std::fs::write(tmp.path().join("top.kicad_pro"), "{}").unwrap();
        let with_project = sheet_hierarchy(&root).unwrap();
        assert!(
            with_project.missing.is_empty(),
            "{:?}",
            with_project.missing
        );
        assert!(with_project
            .copied
            .contains(&tmp.path().join("top_amp.kicad_sch")));
    }

    /// A project file that is not JSON is reported, not taken silently for
    /// "no project".
    #[test]
    fn a_project_file_that_is_not_json_is_reported() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("top.kicad_sch");
        std::fs::write(&root, sheets(&[])).unwrap();
        std::fs::write(tmp.path().join("top.kicad_pro"), "{ not json").unwrap();
        let hierarchy = sheet_hierarchy(&root).unwrap();
        assert!(hierarchy.project_unread.is_some());
        std::fs::write(tmp.path().join("top.kicad_pro"), "{}").unwrap();
        assert!(sheet_hierarchy(&root).unwrap().project_unread.is_none());
    }

    /// kicad-cli's own list of the sheets it loaded is compared with the
    /// walk's, so a difference the walk does not model is still reported.
    #[test]
    fn sheets_kicad_cli_loaded_are_compared_with_the_walk() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("top.kicad_sch");
        std::fs::write(&root, sheets(&["a.kicad_sch"])).unwrap();
        std::fs::write(tmp.path().join("a.kicad_sch"), sheets(&[])).unwrap();
        let hierarchy = sheet_hierarchy(&root).unwrap();
        let netlist = |files: &[&str]| {
            let mut text = String::from("(export (version \"E\") (design");
            for file in files {
                text.push_str(&format!(
                    " (sheet (name \"/\") (title_block (source \"{file}\")))"
                ));
            }
            text.push_str("))");
            text
        };
        assert!(sheet_disagreements(
            &netlist(&["top.kicad_sch", "a.kicad_sch"]),
            &hierarchy.file_names
        )
        .is_empty());
        assert_eq!(
            sheet_disagreements(
                &netlist(&["top.kicad_sch", "_a.kicad_sch"]),
                &hierarchy.file_names
            ),
            vec![
                "_a.kicad_sch: loaded by kicad-cli, not found to copy",
                "a.kicad_sch: found to copy, not loaded by kicad-cli",
            ]
        );
    }

    /// The hierarchy summary used to run kicad-cli on the project, which
    /// creates `<project>.kicad_prl` there (measured on kicad-cli 10.0.7). The
    /// fake kicad-cli does the same, and records the file it was given.
    #[cfg(unix)]
    #[tokio::test]
    async fn the_hierarchy_summary_leaves_the_project_unchanged() {
        let tmp = tempfile::tempdir().unwrap();
        let project = tmp.path().join("project");
        std::fs::create_dir_all(&project).unwrap();
        std::fs::write(project.join("top.kicad_sch"), sheets(&["a.kicad_sch"])).unwrap();
        std::fs::write(project.join("a.kicad_sch"), sheets(&[])).unwrap();
        std::fs::write(project.join("top.kicad_pro"), "{}").unwrap();
        let record = tmp.path().join("input");
        // Arguments: sch export netlist --output <out> --format <format> <input>.
        let fake = cli::test_support::write_script(
            tmp.path(),
            "fake-kicad-cli",
            &format!(
                "#!/bin/sh\nprintf '%s' \"$8\" > \"{}\"\n: > \"${{8%.kicad_sch}}.kicad_prl\"\n\
                 printf '(export (version \"E\"))' > \"$5\"\n",
                record.display()
            ),
            "",
        );
        let ctx = ToolContext::new(
            ServerConfig {
                kicad_cli: fake.to_string_lossy().into_owned(),
                ..Default::default()
            },
            Arc::new(crate::router::ToolRouter::new()),
        );

        // Control: on the project itself, the fake writes the file.
        let control = tmp.path().join("control");
        std::fs::create_dir_all(&control).unwrap();
        std::fs::copy(project.join("top.kicad_sch"), control.join("top.kicad_sch")).unwrap();
        cli::export_netlist(
            &ctx.config.kicad_cli,
            &control.join("top.kicad_sch"),
            &tmp.path().join("control.net"),
            "kicadsexpr",
        )
        .await
        .unwrap();
        assert!(control.join("top.kicad_prl").is_file());

        let before = listing(&project);
        let result = handle_export_netlist_summary(
            &json!({ "schematic": project.join("top.kicad_sch"), "schematic_scope": "hierarchy" }),
            &ctx,
        )
        .await
        .unwrap();
        assert!(!result.is_error, "{:?}", result.content);
        assert_eq!(listing(&project), before);
        let input = PathBuf::from(std::fs::read_to_string(&record).unwrap());
        assert!(!input.starts_with(&project), "{}", input.display());
        assert_eq!(input.file_name().unwrap(), "top.kicad_sch");
    }

    /// kicad-cli exports a hierarchy with a missing child sheet with exit 0
    /// and no message, and treats a child file as a root; the summary must
    /// say so (measured on kicad-cli 10.0.7, merge review of plan step 6).
    ///
    ///     KICAD_DEMOS=... cargo test -p copperpour-core --lib hierarchy_summary_live -- --ignored
    #[tokio::test]
    #[ignore = "needs kicad-cli and KICAD_DEMOS"]
    async fn hierarchy_summary_live_reports_missing_sheets_and_a_child_given_as_root() {
        let demos = std::path::PathBuf::from(std::env::var_os("KICAD_DEMOS").unwrap());
        let source = demos.join("complex_hierarchy");
        let tmp = tempfile::tempdir().unwrap();
        for entry in std::fs::read_dir(&source).unwrap().flatten() {
            if entry.path().is_file() {
                std::fs::copy(entry.path(), tmp.path().join(entry.file_name())).unwrap();
            }
        }
        let config = ServerConfig {
            kicad_cli: std::env::var("KICAD_CLI").unwrap_or_else(|_| "kicad-cli".into()),
            ..Default::default()
        };
        let ctx = ToolContext::new(config, Arc::new(crate::router::ToolRouter::new()));
        let call = |schematic: std::path::PathBuf| {
            let ctx = &ctx;
            async move {
                let result = handle_export_netlist_summary(
                    &json!({ "schematic": schematic, "schematic_scope": "hierarchy" }),
                    ctx,
                )
                .await
                .unwrap();
                let crate::mcp::protocol::ToolContent::Text { text } = &result.content[0] else {
                    panic!("expected text content");
                };
                serde_json::from_str::<serde_json::Value>(text).unwrap()
            }
        };
        let codes = |body: &serde_json::Value| -> Vec<String> {
            body["warnings"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|w| w["code"].as_str().map(str::to_string))
                .collect()
        };
        let before = listing(tmp.path());
        let whole = call(tmp.path().join("complex_hierarchy.kicad_sch")).await;
        assert!(codes(&whole).is_empty(), "{whole}");
        // kicad-cli ran on a copy: no `.kicad_prl` or lock in the project.
        assert_eq!(listing(tmp.path()), before);
        // The copy gives the summary that kicad-cli gives on the project.
        let direct = tmp.path().join("direct.net");
        cli::export_netlist(
            &ctx.config.kicad_cli,
            &tmp.path().join("complex_hierarchy.kicad_sch"),
            &direct,
            "kicadsexpr",
        )
        .await
        .unwrap();
        let mut expected =
            summarize_exported_netlist(&std::fs::read_to_string(&direct).unwrap()).unwrap();
        expected["warnings"] = json!([]);
        assert_eq!(whole, expected);
        assert!(tmp.path().join("complex_hierarchy.kicad_prl").is_file());
        std::fs::remove_file(&direct).unwrap();
        let child = call(tmp.path().join("ampli_ht.kicad_sch")).await;
        assert!(
            codes(&child).contains(&"not_the_project_root".to_string()),
            "{child}"
        );
        std::fs::remove_file(tmp.path().join("ampli_ht.kicad_sch")).unwrap();
        let missing = call(tmp.path().join("complex_hierarchy.kicad_sch")).await;
        assert!(
            codes(&missing).contains(&"sheet_files_missing".to_string()),
            "{missing}"
        );
    }

    /// A design whose sheets are in a sub-folder (`sch/`): the copy keeps that
    /// layout, so the summary matches kicad-cli's on the project.
    ///
    ///     KICAD_DEMOS=... cargo test -p copperpour-core --lib hierarchy_summary_live -- --ignored
    #[tokio::test]
    #[ignore = "needs kicad-cli and KICAD_DEMOS"]
    async fn hierarchy_summary_live_matches_the_project_with_sheets_in_a_sub_folder() {
        fn copy_tree(from: &Path, to: &Path) {
            std::fs::create_dir_all(to).unwrap();
            for entry in std::fs::read_dir(from).unwrap().flatten() {
                let path = entry.path();
                if path.is_dir() {
                    copy_tree(&path, &to.join(entry.file_name()));
                } else {
                    std::fs::copy(&path, to.join(entry.file_name())).unwrap();
                }
            }
        }
        let demos = std::path::PathBuf::from(std::env::var_os("KICAD_DEMOS").unwrap());
        let tmp = tempfile::tempdir().unwrap();
        let project = tmp.path().join("project");
        copy_tree(&demos.join("royalblue54L_feather"), &project);
        let root = project.join("RoyalBlue54L-Feather.kicad_sch");
        let ctx = ToolContext::new(
            ServerConfig {
                kicad_cli: std::env::var("KICAD_CLI").unwrap_or_else(|_| "kicad-cli".into()),
                ..Default::default()
            },
            Arc::new(crate::router::ToolRouter::new()),
        );
        let before = listing(&project);
        let result = handle_export_netlist_summary(
            &json!({ "schematic": root, "schematic_scope": "hierarchy" }),
            &ctx,
        )
        .await
        .unwrap();
        let crate::mcp::protocol::ToolContent::Text { text } = &result.content[0] else {
            panic!("expected text content");
        };
        assert!(!result.is_error, "{text}");
        let summary: serde_json::Value = serde_json::from_str(text).unwrap();
        assert_eq!(listing(&project), before);

        let direct = tmp.path().join("direct.net");
        cli::export_netlist(&ctx.config.kicad_cli, &root, &direct, "kicadsexpr")
            .await
            .unwrap();
        let mut expected =
            summarize_exported_netlist(&std::fs::read_to_string(&direct).unwrap()).unwrap();
        expected["warnings"] = json!([]);
        assert_eq!(summary, expected);
        // The sub-sheets' parts are in it, so the sheets were found in the copy.
        let sheets: std::collections::BTreeSet<&str> = summary["components"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|c| c["sheet"].as_str())
            .collect();
        assert!(sheets.len() > 1, "{sheets:?}");
    }

    /// The two ways a sheet is found beyond its parent's plain file name, on
    /// pic_programmer: a second top-level sheet listed in the project, and a
    /// sub-sheet whose file name uses a project text variable. The summary
    /// on the copy must match kicad-cli's on the project (before this was
    /// handled, the copy gave 125 components and no `/second/` sheet for the
    /// first, and 56 components for the second, measured on kicad-cli 10.0.7).
    ///
    ///     KICAD_DEMOS=... cargo test -p copperpour-core --lib hierarchy_summary_live -- --ignored
    #[tokio::test]
    #[ignore = "needs kicad-cli and KICAD_DEMOS"]
    async fn hierarchy_summary_live_follows_top_level_sheets_and_text_variables() {
        let demos = std::path::PathBuf::from(std::env::var_os("KICAD_DEMOS").unwrap());
        let tmp = tempfile::tempdir().unwrap();
        let project = tmp.path().join("project");
        std::fs::create_dir_all(project.join("sub")).unwrap();
        for entry in std::fs::read_dir(demos.join("pic_programmer"))
            .unwrap()
            .flatten()
        {
            if entry.path().is_file() {
                std::fs::copy(entry.path(), project.join(entry.file_name())).unwrap();
            }
        }
        std::fs::rename(
            project.join("pic_sockets.kicad_sch"),
            project.join("sub/pic_sockets.kicad_sch"),
        )
        .unwrap();
        let root = project.join("pic_programmer.kicad_sch");
        let text = std::fs::read_to_string(&root).unwrap();
        std::fs::write(
            &root,
            text.replace(
                "\"Sheetfile\" \"pic_sockets.kicad_sch\"",
                "\"Sheetfile\" \"${D}/pic_sockets.kicad_sch\"",
            ),
        )
        .unwrap();
        std::fs::write(project.join("second.kicad_sch"), SCH).unwrap();
        let pro = project.join("pic_programmer.kicad_pro");
        let mut settings: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(&pro).unwrap()).unwrap();
        settings["text_variables"] = json!({ "D": "sub" });
        settings["schematic"]["top_level_sheets"]
            .as_array_mut()
            .unwrap()
            .push(json!({
                "filename": "second.kicad_sch",
                "name": "second",
                // A fixed identifier: with the nil one, kicad-cli 10.0.7 gives
                // the sheet a new identifier on each run, and the components
                // come out in a different order each time.
                "uuid": "57ff400c-e6fe-442a-9fa2-ddb09b4b2c3e"
            }));
        std::fs::write(&pro, settings.to_string()).unwrap();
        let _ = std::fs::remove_file(project.join("pic_programmer.kicad_prl"));

        let ctx = ToolContext::new(
            ServerConfig {
                kicad_cli: std::env::var("KICAD_CLI").unwrap_or_else(|_| "kicad-cli".into()),
                ..Default::default()
            },
            Arc::new(crate::router::ToolRouter::new()),
        );
        let before = listing(&project);
        let result = handle_export_netlist_summary(
            &json!({ "schematic": root, "schematic_scope": "hierarchy" }),
            &ctx,
        )
        .await
        .unwrap();
        let crate::mcp::protocol::ToolContent::Text { text } = &result.content[0] else {
            panic!("expected text content");
        };
        assert!(!result.is_error, "{text}");
        let summary: serde_json::Value = serde_json::from_str(text).unwrap();
        assert_eq!(listing(&project), before);

        let direct = tmp.path().join("direct.net");
        cli::export_netlist(&ctx.config.kicad_cli, &root, &direct, "kicadsexpr")
            .await
            .unwrap();
        let mut expected =
            summarize_exported_netlist(&std::fs::read_to_string(&direct).unwrap()).unwrap();
        expected["warnings"] = json!([]);
        assert_eq!(summary, expected);
        let sheets: std::collections::BTreeSet<&str> = summary["components"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|c| c["sheet"].as_str())
            .collect();
        assert_eq!(sheets.len(), 3, "{sheets:?}");
    }

    /// complex_hierarchy without its project file, with one sheet named
    /// `${PROJECTNAME}_amp.kicad_sch`: kicad-cli expands the name to
    /// `_amp.kicad_sch` (measured on kicad-cli 10.0.7). The walk must agree,
    /// so the summary matches kicad-cli's on the project with no warning.
    ///
    ///     KICAD_DEMOS=... cargo test -p copperpour-core --lib hierarchy_summary_live -- --ignored
    #[tokio::test]
    #[ignore = "needs kicad-cli and KICAD_DEMOS"]
    async fn hierarchy_summary_live_expands_projectname_without_a_project_file() {
        let demos = std::path::PathBuf::from(std::env::var_os("KICAD_DEMOS").unwrap());
        let tmp = tempfile::tempdir().unwrap();
        let project = tmp.path().join("project");
        std::fs::create_dir_all(&project).unwrap();
        for entry in std::fs::read_dir(demos.join("complex_hierarchy"))
            .unwrap()
            .flatten()
        {
            let name = entry.file_name();
            if entry.path().is_file() && entry.path().extension().is_some_and(|e| e == "kicad_sch")
            {
                std::fs::copy(entry.path(), project.join(name)).unwrap();
            }
        }
        std::fs::rename(
            project.join("ampli_ht.kicad_sch"),
            project.join("_amp.kicad_sch"),
        )
        .unwrap();
        // A file the walk would wrongly pick if it named the project anyway.
        std::fs::copy(
            project.join("_amp.kicad_sch"),
            project.join("complex_hierarchy_amp.kicad_sch"),
        )
        .unwrap();
        let root = project.join("complex_hierarchy.kicad_sch");
        let text = std::fs::read_to_string(&root).unwrap();
        std::fs::write(
            &root,
            text.replace(
                "\"Sheetfile\" \"ampli_ht.kicad_sch\"",
                "\"Sheetfile\" \"${PROJECTNAME}_amp.kicad_sch\"",
            ),
        )
        .unwrap();

        let ctx = ToolContext::new(
            ServerConfig {
                kicad_cli: std::env::var("KICAD_CLI").unwrap_or_else(|_| "kicad-cli".into()),
                ..Default::default()
            },
            Arc::new(crate::router::ToolRouter::new()),
        );
        let result = handle_export_netlist_summary(
            &json!({ "schematic": root, "schematic_scope": "hierarchy" }),
            &ctx,
        )
        .await
        .unwrap();
        let crate::mcp::protocol::ToolContent::Text { text } = &result.content[0] else {
            panic!("expected text content");
        };
        assert!(!result.is_error, "{text}");
        let summary: serde_json::Value = serde_json::from_str(text).unwrap();
        let direct = tmp.path().join("direct.net");
        cli::export_netlist(&ctx.config.kicad_cli, &root, &direct, "kicadsexpr")
            .await
            .unwrap();
        let mut expected =
            summarize_exported_netlist(&std::fs::read_to_string(&direct).unwrap()).unwrap();
        expected["warnings"] = json!([]);
        assert_eq!(summary, expected);
    }

    #[tokio::test]
    async fn a_schematic_scope_that_is_not_a_string_is_refused() {
        let ctx = ToolContext::new(
            ServerConfig::default(),
            Arc::new(crate::router::ToolRouter::new()),
        );
        let result = handle_export_netlist_summary(
            &json!({ "schematic": "/nowhere/top.kicad_sch", "schematic_scope": 5 }),
            &ctx,
        )
        .await
        .unwrap();
        assert!(result.is_error);
        let crate::mcp::protocol::ToolContent::Text { text } = &result.content[0] else {
            panic!("expected text content");
        };
        assert!(text.contains("schematic_scope"), "{text}");
    }

    async fn summary(content: &str) -> serde_json::Value {
        let mut f = tempfile::NamedTempFile::with_suffix(".kicad_sch").unwrap();
        f.write_all(content.as_bytes()).unwrap();
        f.flush().unwrap();

        let ctx = ToolContext::new(
            ServerConfig::default(),
            Arc::new(crate::router::ToolRouter::new()),
        );
        let result = handle_export_netlist_summary(
            &json!({ "schematic": f.path().to_str().unwrap() }),
            &ctx,
        )
        .await
        .unwrap();
        assert!(!result.is_error);
        let crate::mcp::protocol::ToolContent::Text { text } = &result.content[0] else {
            panic!("expected text content");
        };
        serde_json::from_str(text).unwrap()
    }

    fn net_of(summary: &serde_json::Value, reference: &str, pin: &str) -> String {
        summary["components"]
            .as_array()
            .unwrap()
            .iter()
            .find(|c| c["reference"] == reference)
            .expect("component present")["pins"]
            .as_array()
            .unwrap()
            .iter()
            .find(|p| p["number"] == pin)
            .expect("pin present")["net"]
            .as_str()
            .unwrap()
            .to_string()
    }

    /// The regression: nets came from labels alone, so a pin reached only
    /// through a power symbol reported `"~"` and the rail was absent from
    /// `nets` — the summary showed every power connection as unconnected.
    #[tokio::test]
    async fn a_rail_reached_through_a_power_symbol_is_named() {
        let s = summary(SCH).await;
        assert_eq!(net_of(&s, "R1", "2"), "GND");
        assert_eq!(net_of(&s, "R1", "1"), "SIG");

        let nets: Vec<&str> = s["nets"]
            .as_array()
            .unwrap()
            .iter()
            .map(|n| n.as_str().unwrap())
            .collect();
        assert_eq!(nets, vec!["GND", "SIG"]);
        assert_eq!(s["net_count"], 2);
    }

    /// The power symbol's own pin resolves too, so `#PWR01` is not reported as
    /// a floating part.
    #[tokio::test]
    async fn the_power_symbol_pin_resolves_to_its_own_rail() {
        let s = summary(SCH).await;
        assert_eq!(net_of(&s, "#PWR01", "1"), "GND");
    }

    /// A root sheet usually holds no components, so file scope has to say it
    /// left its child sheets out rather than look like an empty design.
    #[tokio::test]
    async fn file_scope_reports_the_child_sheets_it_left_out() {
        let s = summary(include_str!(
            "../../tests/fixtures/junction_sheet_pin.kicad_sch"
        ))
        .await;
        assert_eq!(s["child_sheets"], 1, "{s}");
        assert!(s["note"].as_str().unwrap().contains("'hierarchy'"), "{s}");
        // A file with no sheets says nothing extra.
        let flat = summary(SCH).await;
        assert!(flat.get("child_sheets").is_none(), "{flat}");
    }

    #[tokio::test]
    async fn an_unknown_scope_is_refused() {
        let ctx = ToolContext::new(
            ServerConfig::default(),
            Arc::new(crate::router::ToolRouter::new()),
        );
        let result = handle_export_netlist_summary(
            &json!({ "schematic": "unused.kicad_sch", "schematic_scope": "everything" }),
            &ctx,
        )
        .await
        .unwrap();
        assert!(result.is_error);
    }

    /// Trimmed from `kicad-cli sch export netlist` (KiCad 10.0.5) on a
    /// hierarchical design: parts on two sheets, a net named by its sheet,
    /// a global rail, and a pin KiCad left unconnected.
    const FLATTENED: &str = r#"(export
	(version "E")
	(components
		(comp
			(ref "R4")
			(value "10k")
			(footprint "Resistor_SMD:R_0402_1005Metric")
			(libsource (lib "Device") (part "R") (description "Resistor"))
			(sheetpath (names "/MCU/") (tstamps "/494e681f/"))
		)
		(comp
			(ref "R5")
			(value "4.7k")
			(footprint "Resistor_SMD:R_0402_1005Metric")
			(libsource (lib "Device") (part "R") (description "Resistor"))
			(sheetpath (names "/Sensors/") (tstamps "/d4823722/"))
		)
		(comp
			(ref "U3")
			(value "ESP32-S3-WROOM-1")
			(footprint "JLC:WIRELM-SMD_ESP32-S3-WROOM-1")
			(libsource (lib "JLC") (part "ESP32-S3-WROOM-1") (description ""))
			(sheetpath (names "/MCU/") (tstamps "/494e681f/"))
		)
	)
	(nets
		(net (code "1") (name "+3V3") (class "Default")
			(node (ref "R4") (pin "1") (pintype "passive"))
			(node (ref "R5") (pin "2") (pintype "passive"))
			(node (ref "U3") (pin "2") (pinfunction "3V3_2") (pintype "unspecified")))
		(net (code "4") (name "/MCU/EN") (class "Default")
			(node (ref "R4") (pin "2") (pintype "passive"))
			(node (ref "U3") (pin "3") (pinfunction "EN_3") (pintype "unspecified")))
		(net (code "9") (name "unconnected-(U3-IO4-Pad4)") (class "Default")
			(node (ref "U3") (pin "4") (pinfunction "IO4_4") (pintype "unspecified")))
		(net (code "12") (name "/Sensors/I2C_SDA") (class "Default")
			(node (ref "R5") (pin "1") (pintype "passive"))
			(node (ref "U3") (pin "39") (pinfunction "IO1_39") (pintype "unspecified")))
	)
)"#;

    #[test]
    fn hierarchy_scope_summarises_kicads_flattened_netlist() {
        let s = summarize_exported_netlist(FLATTENED).unwrap();
        assert_eq!(s["component_count"], 3);
        assert_eq!(
            s["nets"],
            json!(["+3V3", "/MCU/EN", "/Sensors/I2C_SDA"]),
            "named nets only, unconnected-(…) left out"
        );
        assert_eq!(net_of(&s, "R5", "2"), "+3V3", "a rail shared across sheets");
        assert_eq!(net_of(&s, "R5", "1"), "/Sensors/I2C_SDA");
        assert_eq!(
            net_of(&s, "U3", "39"),
            "/Sensors/I2C_SDA",
            "one net across sheets"
        );
        assert_eq!(
            net_of(&s, "U3", "4"),
            "~",
            "unconnected, as file scope says it"
        );

        let u3 = s["components"]
            .as_array()
            .unwrap()
            .iter()
            .find(|c| c["reference"] == "U3")
            .unwrap();
        assert_eq!(u3["sheet"], "/MCU/");
        assert_eq!(u3["lib_id"], "JLC:ESP32-S3-WROOM-1");
        let numbers: Vec<&str> = u3["pins"]
            .as_array()
            .unwrap()
            .iter()
            .map(|p| p["number"].as_str().unwrap())
            .collect();
        assert_eq!(numbers, ["2", "3", "4", "39"], "pins in number order");
        assert_eq!(
            u3["pins"][1]["name"], "EN",
            "KiCad's `EN_3` is the pin name EN"
        );
    }

    /// A rail with no wire on it is still a net: the symbol declares it.
    #[tokio::test]
    async fn an_unwired_power_symbol_still_declares_its_net() {
        let sch = SCH.replace(
            "(wire (pts (xy 100 103.81) (xy 100 110)) (uuid \"w1\"))",
            "",
        );
        let s = summary(&sch).await;
        assert_eq!(net_of(&s, "R1", "2"), "~");
        assert!(s["nets"].as_array().unwrap().iter().any(|n| n == "GND"));
    }

    #[tokio::test]
    async fn multi_unit_summary_reports_only_the_pins_placed_by_each_unit() {
        let result = summary(ECC83).await;
        let mut pin_sets: Vec<Vec<String>> = result["components"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|component| component["reference"] == "U1")
            .map(|component| {
                let mut pins: Vec<String> = component["pins"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .map(|pin| pin["number"].as_str().unwrap().to_string())
                    .collect();
                pins.sort();
                pins
            })
            .collect();
        pin_sets.sort();

        assert_eq!(
            pin_sets,
            vec![
                vec!["1".to_string(), "2".to_string(), "3".to_string()],
                vec!["4".to_string(), "5".to_string(), "9".to_string()],
                vec!["6".to_string(), "7".to_string(), "8".to_string()],
            ]
        );
    }
}

#[cfg(test)]
mod multi_unit_connectivity_tests {
    use super::*;
    use crate::tools::ServerConfig;
    use std::io::Write;
    use std::sync::Arc;

    const ECC83: &str = include_str!("../../tests/fixtures/ecc83_multiunit.kicad_sch");

    #[tokio::test]
    async fn connectivity_fix_does_not_snap_to_a_pin_from_an_unplaced_unit() {
        // Unit 1 is placed at (160.02, 64.77). Applying that transform to the
        // heater unit's pin 5 invents a phantom target at (162.56, 76.20).
        // Keep a loose wire end 0.02 mm from that point: the old all-unit
        // extraction proposed a destructive snap, while the placed-unit view
        // correctly leaves it alone.
        let probe_wire = r#"
	(wire
		(pts
			(xy 162.56 76.22) (xy 170 80)
		)
		(stroke (width 0) (type default))
		(uuid "00000000-0000-4000-8000-000000000182")
	)
"#;
        let content = ECC83.replacen(
            "\t(sheet_instances",
            &format!("{probe_wire}\t(sheet_instances"),
            1,
        );
        assert_ne!(content, ECC83, "fixture insertion point changed");

        let mut schematic = tempfile::NamedTempFile::with_suffix(".kicad_sch").unwrap();
        schematic.write_all(content.as_bytes()).unwrap();
        schematic.flush().unwrap();

        let definition = tools()
            .into_iter()
            .find(|tool_def| tool_def.name == "fix_connectivity")
            .unwrap();
        let context = ToolContext::new(
            ServerConfig::default(),
            Arc::new(crate::router::ToolRouter::new()),
        );
        let result = (definition.handler)(
            &json!({
                "schematic": schematic.path().to_str().unwrap(),
                "snap_tolerance": 0.05,
                "dry_run": true
            }),
            Arc::new(context),
        )
        .await
        .unwrap();
        assert!(!result.is_error);
        let crate::mcp::protocol::ToolContent::Text { text } = &result.content[0] else {
            panic!("expected text content");
        };
        let response: serde_json::Value = serde_json::from_str(text).unwrap();
        assert_eq!(response["fixes_found"], 0, "phantom pin snap: {response}");
    }
}

#[cfg(test)]
mod connectivity_edit_tests {
    use super::*;
    use crate::mcp::error::extract_error_kind;
    use crate::tools::ServerConfig;
    use std::io::Write;
    use std::sync::Arc;

    const KICAD_STRUCTURAL_FIXTURE: &str =
        include_str!("../../tests/fixtures/structural_scans_kicad10.kicad_sch");

    fn fixture(uuid: Option<&str>, decoy: &str, labels: &str) -> String {
        let uuid = uuid
            .map(|uuid| format!("\r\n\t\t(uuid \"{uuid}\")"))
            .unwrap_or_default();
        format!(
            "(kicad_sch\r\n\t(version 20231120)\r\n{decoy}\t(wire\r\n\t\t(pts\r\n\t\t\t(xy 0 0)\r\n\t\t\t(xy 10.04 0)\r\n\t\t)\r\n\t\t(stroke (width 0) (type default)){uuid}\r\n\t)\r\n{labels})\r\n"
        )
    }

    fn label(name: &str, x: f64, uuid: &str) -> String {
        format!("\t(label \"{name}\"\r\n\t\t(at {x} 0 0)\r\n\t\t(uuid \"{uuid}\")\r\n\t)\r\n")
    }

    async fn run_fix(content: &str) -> (CallToolResult, tempfile::NamedTempFile) {
        let mut file = tempfile::NamedTempFile::with_suffix(".kicad_sch").unwrap();
        file.write_all(content.as_bytes()).unwrap();
        file.flush().unwrap();
        let context = ToolContext::new(
            ServerConfig::default(),
            Arc::new(crate::router::ToolRouter::new()),
        );
        let result = handle_fix_connectivity(
            &json!({
                "schematic": file.path().to_str().unwrap(),
                "snap_tolerance": 0.05,
                "dry_run": false
            }),
            &context,
        )
        .await
        .unwrap();
        (result, file)
    }

    fn response(result: &CallToolResult) -> serde_json::Value {
        let crate::mcp::protocol::ToolContent::Text { text } = &result.content[0] else {
            panic!("expected text response");
        };
        serde_json::from_str(text).unwrap()
    }

    /// R1's pin 1 sits at `101.6 - 3.81` = `97.78999999999999`, and R2's
    /// rotated pin 2 at `120.65 + 3.81` = `124.46000000000001`. Each wire must
    /// land on the point as KiCad writes it, `97.79` and `124.46`, in the file
    /// and in the response read back from it (#766).
    #[tokio::test]
    async fn a_snap_onto_a_pin_writes_the_coordinates_kicad_writes() {
        let (result, file) = run_fix(include_str!(
            "../../tests/fixtures/written_coordinates_kicad10.kicad_sch"
        ))
        .await;
        assert!(!result.is_error, "{result:?}");

        let after = std::fs::read_to_string(file.path()).unwrap();
        assert!(
            after.contains("(xy 139.7 88.9) (xy 139.7 97.79)"),
            "{after}"
        );
        assert!(
            after.contains("(xy 132.08 96.52) (xy 124.46 96.52)"),
            "{after}"
        );
        let body = response(&result);
        assert_eq!(body["fixes_found"], 2, "{body}");
        let to: Vec<String> = body["fixes"]
            .as_array()
            .unwrap()
            .iter()
            .map(|fix| fix["to"].to_string())
            .collect();
        assert_eq!(
            to,
            [r#"{"x":139.7,"y":97.79}"#, r#"{"x":124.46,"y":96.52}"#],
            "{body}"
        );
    }

    #[tokio::test]
    async fn tab_crlf_kicad10_wire_is_edited_structurally_and_read_back() {
        let decoy = "\t(symbol\r\n\t\t(property \"decoy\" \"nested\"\r\n\t\t\t(uuid \"wire-1\")\r\n\t\t)\r\n\t\t(uuid \"symbol-1\")\r\n\t)\r\n";
        let original = fixture(Some("wire-1"), decoy, &label("N", 10.0, "label-1"));
        let (result, file) = run_fix(&original).await;

        assert!(!result.is_error, "{result:?}");
        let body = response(&result);
        assert_eq!(body["fixes_found"], 1);
        assert_eq!(body["applied"], true);
        assert_eq!(body["fixes"][0]["wire_uuid"], "wire-1");
        assert_eq!(body["fixes"][0]["endpoint"], "end");
        assert_eq!(body["fixes"][0]["to"], json!({ "x": 10.0, "y": 0.0 }));

        let committed = std::fs::read_to_string(file.path()).unwrap();
        assert!(committed.contains("\r\n\t\t\t(xy 0 0)\r\n"));
        assert!(committed.contains("\r\n\t\t\t(xy 10 0)\r\n"));
        assert!(committed.contains("(property \"decoy\" \"nested\""));
        assert_eq!(
            observed_wire_endpoint(&committed, "wire-1", WireEndpoint::End).unwrap(),
            (10.0, 0.0)
        );
    }

    #[tokio::test]
    async fn coincident_kicad_pin_and_label_are_one_snap_destination() {
        let tree = parse_sexp(KICAD_STRUCTURAL_FIXTURE).unwrap();
        let destination = (190.5, 193.04);
        assert!(extract_labels(&tree).iter().any(|label| points_coincident(
            label.x,
            label.y,
            destination.0,
            destination.1,
            1e-9
        )));
        assert!(placed_pins(&tree).into_iter().any(|(pin, transform)| {
            let endpoint = pin_endpoint(&pin, transform);
            points_coincident(endpoint.0, endpoint.1, destination.0, destination.1, 1e-9)
        }));

        let (result, file) = run_fix(KICAD_STRUCTURAL_FIXTURE).await;

        assert!(!result.is_error, "{result:?}");
        let body = response(&result);
        assert_eq!(body["fixes_found"], 1);
        assert_eq!(
            body["fixes"][0]["wire_uuid"],
            "11111111-2222-4333-8444-555555555555"
        );
        assert_eq!(body["fixes"][0]["to"], json!({ "x": 190.5, "y": 193.04 }));
        let committed = std::fs::read_to_string(file.path()).unwrap();
        assert_eq!(
            observed_wire_endpoint(
                &committed,
                "11111111-2222-4333-8444-555555555555",
                WireEndpoint::Start,
            )
            .unwrap(),
            destination
        );
    }

    #[tokio::test]
    async fn wire_without_uuid_is_a_stale_refusal_and_does_not_write() {
        let original = fixture(None, "", &label("N", 10.0, "label-1"));
        let (result, file) = run_fix(&original).await;

        assert_eq!(extract_error_kind(&result).as_deref(), Some("stale_target"));
        assert_eq!(std::fs::read_to_string(file.path()).unwrap(), original);
    }

    #[tokio::test]
    async fn two_distinct_snap_destinations_are_refused_without_writing() {
        let labels = format!(
            "{}{}",
            label("LEFT", 10.0, "label-1"),
            label("RIGHT", 10.08, "label-2")
        );
        let original = fixture(Some("wire-1"), "", &labels);
        let (result, file) = run_fix(&original).await;

        assert_eq!(extract_error_kind(&result).as_deref(), Some("stale_target"));
        assert_eq!(std::fs::read_to_string(file.path()).unwrap(), original);
    }

    #[tokio::test]
    async fn reciprocal_wire_endpoints_coalesce_to_one_observed_connection() {
        let original = "(kicad_sch\r\n\t(version 20231120)\r\n\t(wire\r\n\t\t(pts (xy 0 0) (xy 10 0))\r\n\t\t(uuid \"wire-a\")\r\n\t)\r\n\t(wire\r\n\t\t(pts (xy 10.04 0) (xy 20 0))\r\n\t\t(uuid \"wire-b\")\r\n\t)\r\n)\r\n";
        let (result, file) = run_fix(original).await;

        assert!(!result.is_error, "{result:?}");
        let body = response(&result);
        assert_eq!(body["fixes_found"], 1);
        assert_eq!(body["fixes"][0]["wire_uuid"], "wire-b");
        assert_eq!(body["fixes"][0]["to"], json!({ "x": 10.0, "y": 0.0 }));

        let committed = std::fs::read_to_string(file.path()).unwrap();
        let left = observed_wire_endpoint(&committed, "wire-a", WireEndpoint::End).unwrap();
        let right = observed_wire_endpoint(&committed, "wire-b", WireEndpoint::Start).unwrap();
        assert_eq!(left, right);
    }

    #[test]
    fn duplicate_top_level_uuid_is_a_stale_refusal() {
        let content = "(kicad_sch\n  (wire (start 0 0) (end 1 0) (uuid \"dup\"))\n  (wire (start 2 0) (end 3 0) (uuid \"dup\"))\n)";
        let error = wire_endpoint_block(content, "dup", WireEndpoint::Start).unwrap_err();
        assert!(matches!(&error, ConnectivityTargetError::Ambiguous { .. }));
        assert_eq!(
            extract_error_kind(&error.into_result()).as_deref(),
            Some("stale_target")
        );
    }

    #[test]
    fn uuid_on_wrong_item_kind_is_stale() {
        let content =
            "(kicad_sch\n  (junction (at 1 2) (diameter 0) (color 0 0 0 0) (uuid \"not-wire\"))\n)";
        let error = wire_endpoint_block(content, "not-wire", WireEndpoint::Start).unwrap_err();
        assert!(matches!(error, ConnectivityTargetError::Stale { .. }));
    }

    #[test]
    fn legacy_endpoint_keeps_its_structural_tag() {
        let content = "(kicad_sch\n  (wire (start 1 2) (end 3 4) (uuid \"legacy\"))\n)";
        let (start, end) = wire_endpoint_block(content, "legacy", WireEndpoint::End).unwrap();
        assert_eq!(&content[start..end], "(end 3 4)");
        assert_eq!(
            observed_wire_endpoint(content, "legacy", WireEndpoint::End).unwrap(),
            (3.0, 4.0)
        );
    }

    #[test]
    fn stale_revision_maps_to_structured_refusal() {
        let path = Path::new("design.kicad_sch");
        let error = SexpError::Conflict {
            path: path.to_path_buf(),
        };
        let result = connectivity_write_refusal(path, &error).unwrap();
        assert_eq!(extract_error_kind(&result).as_deref(), Some("stale_target"));
    }
}

// ─── Project-root detection for ERC ───────────────────────────────────────────

/// The root schematic of the project that owns `file` as a sub-sheet, if any.
///
/// `kicad-cli` treats whatever file it is handed as the root of the hierarchy
/// and looks for a `.kicad_pro` named after it. A sub-sheet has no such file,
/// so the project's `sym-lib-table` is never read and every symbol from a
/// project library comes back as an unknown library. Those violations describe
/// the invocation rather than the design, and the obvious remedy — registering
/// the library again — is the wrong one, so the case is worth naming.
///
/// Returns `None` for a proven root or a loose schematic with no project
/// candidate. Unproven or ambiguous ownership is a structured conflict.
pub(crate) fn owning_project_root(
    file: &Path,
) -> Result<Option<PathBuf>, crate::tools::SchematicTargetError> {
    Ok(
        crate::tools::resolve_schematic_ownership(file)?.and_then(|ownership| {
            (!same_file(&ownership.root_schematic, file)).then_some(ownership.root_schematic)
        }),
    )
}

/// Path equality that survives `.\foo` versus `foo` and case-insensitive
/// filesystems. Falls back to a literal comparison for paths that do not exist.
fn same_file(a: &Path, b: &Path) -> bool {
    canonical(a) == canonical(b)
}

fn canonical(p: &Path) -> PathBuf {
    p.canonicalize().unwrap_or_else(|_| p.to_path_buf())
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    fn render_ctx() -> ToolContext {
        ToolContext::new(
            crate::tools::ServerConfig::default(),
            std::sync::Arc::new(crate::router::ToolRouter::new()),
        )
    }

    #[tokio::test]
    async fn render_png_refuses_an_out_of_range_width() {
        let result = handle_render_png(
            &json!({ "schematic": "unused.kicad_sch", "width_px": 9000 }),
            &render_ctx(),
        )
        .await
        .unwrap();
        assert!(result.is_error);
        let crate::mcp::protocol::ToolContent::Text { text } = &result.content[0] else {
            panic!("expected text");
        };
        assert!(text.contains("width_px"), "{text}");
    }

    #[test]
    fn render_and_baseline_tools_are_registered() {
        let names: Vec<&str> = tools().iter().map(|t| t.name).collect();
        assert!(names.contains(&"render_schematic_png"), "{names:?}");
        assert!(names.contains(&"set_visual_baseline"), "{names:?}");
        assert!(names.contains(&"compare_visual_baseline"), "{names:?}");
        assert_eq!(names.len(), 11, "sch_export tool count");
    }

    #[tokio::test]
    async fn compare_without_a_baseline_is_an_explicit_result_not_an_error() {
        let dir = tempfile::tempdir().unwrap();
        let sch = dir.path().join("fresh.kicad_sch");
        std::fs::write(&sch, "(kicad_sch)").unwrap();
        let result = handle_baseline_compare(
            &json!({ "schematic": sch.to_string_lossy() }),
            &render_ctx(),
        )
        .await
        .unwrap();
        assert!(!result.is_error, "no-baseline is a state, not a failure");
        let crate::mcp::protocol::ToolContent::Text { text } = &result.content[0] else {
            panic!("expected text");
        };
        let response: serde_json::Value = serde_json::from_str(text).unwrap();
        assert_eq!(response["status"], "no_baseline");
    }

    #[test]
    fn baseline_paths_live_under_the_projects_state_dir() {
        let (png, meta) = baseline_paths(std::path::Path::new("C:/proj/amp.kicad_sch")).unwrap();
        assert!(png
            .to_string_lossy()
            .replace('\\', "/")
            .ends_with(".copperpour/baselines/amp.png"));
        assert!(meta.to_string_lossy().ends_with("amp.json"));
    }

    /// A root sheet holding one sub-sheet reference. The `(sheet …)` block is
    /// shaped the way KiCad 10 writes one — trimmed to the fields the loader
    /// reads.
    fn root_with_child(dir: &Path, root: &str, child_file: &str) -> PathBuf {
        let path = dir.join(root);
        std::fs::write(
            &path,
            format!(
                r#"(kicad_sch
	(version 20250610)
	(generator "konnect")
	(generator_version "10.0")
	(uuid "00000000-0000-4000-8000-000000000001")
	(paper "A4")
	(sheet
		(at 40 50)
		(size 80 25)
		(uuid "00000000-0000-4000-8000-000000000002")
		(property "Sheetname" "Child"
			(at 40 49.365 0)
		)
		(property "Sheetfile" "{child_file}"
			(at 40 75.635 0)
		)
	)
	(sheet_instances
		(path "/" (page "1"))
	)
)
"#
            ),
        )
        .unwrap();
        path
    }

    fn write(dir: &Path, name: &str, body: &str) -> PathBuf {
        let path = dir.join(name);
        std::fs::write(&path, body).unwrap();
        path
    }

    fn blank(dir: &Path, name: &str) -> PathBuf {
        write(dir, name, &crate::tools::blank_schematic_template())
    }

    #[test]
    fn child_sheet_resolves_to_its_project_root() {
        let tmp = TempDir::new().unwrap();
        write(tmp.path(), "proj.kicad_pro", "{}");
        let root = root_with_child(tmp.path(), "proj.kicad_sch", "child.kicad_sch");
        let child = blank(tmp.path(), "child.kicad_sch");

        assert_eq!(owning_project_root(&child).unwrap(), Some(root));
    }

    #[test]
    fn a_root_of_its_own_is_left_alone() {
        let tmp = TempDir::new().unwrap();
        write(tmp.path(), "proj.kicad_pro", "{}");
        let root = root_with_child(tmp.path(), "proj.kicad_sch", "child.kicad_sch");
        blank(tmp.path(), "child.kicad_sch");

        assert_eq!(owning_project_root(&root).unwrap(), None);
    }

    #[test]
    fn a_sheet_belonging_to_no_project_is_left_alone() {
        let tmp = TempDir::new().unwrap();
        let loose = blank(tmp.path(), "loose.kicad_sch");

        assert_eq!(owning_project_root(&loose).unwrap(), None);
    }

    /// The refusal is a structured `invalid_argument` naming `schematic`, so a
    /// caller can react by retrying against the root the message names — the
    /// convention `mcp/error.rs` asks for on anything an LLM might branch on.
    #[tokio::test]
    async fn the_sub_sheet_refusal_is_structured_and_names_the_field() {
        let tmp = TempDir::new().unwrap();
        write(tmp.path(), "proj.kicad_pro", "{}");
        root_with_child(tmp.path(), "proj.kicad_sch", "child.kicad_sch");
        let child = blank(tmp.path(), "child.kicad_sch");

        let ctx = crate::tools::ToolContext::new(
            crate::tools::ServerConfig {
                kicad_cli: String::new(),
                kicad_binary: String::new(),
                ipc_address: String::new(),
                project_dir: None,
                jlcpcb_db_path: None,
                auto_load_toolsets: false,
                eager_toolsets: false,
            },
            std::sync::Arc::new(crate::router::ToolRouter::new()),
        );
        let result = handle_run_erc(
            &serde_json::json!({ "schematic": child.display().to_string() }),
            &ctx,
        )
        .await
        .expect("a refusal is a tool error, not a transport error");

        assert!(result.is_error);
        let text = match result.content.first() {
            Some(crate::mcp::protocol::ToolContent::Text { text }) => text.clone(),
            other => panic!("expected text content, got {other:?}"),
        };
        let output: serde_json::Value = serde_json::from_str(&text).unwrap();
        assert_eq!(output["error"]["kind"], "invalid_argument");
        assert_eq!(output["error"]["field"], "schematic");
        assert!(output["error"]["reason"]
            .as_str()
            .unwrap()
            .contains("proj.kicad_sch"));
    }

    /// Sitting beside a project is not the same as belonging to it — the file
    /// has to appear in the sheet tree.
    #[test]
    fn unrelated_neighbour_returns_ownership_conflict() {
        let tmp = TempDir::new().unwrap();
        write(tmp.path(), "proj.kicad_pro", "{}");
        root_with_child(tmp.path(), "proj.kicad_sch", "child.kicad_sch");
        blank(tmp.path(), "child.kicad_sch");
        let stranger = blank(tmp.path(), "stranger.kicad_sch");

        let result = owning_project_root(&stranger)
            .unwrap_err()
            .into_tool_result();
        assert_eq!(
            crate::mcp::error::extract_error_kind(&result).as_deref(),
            Some("conflict")
        );
    }

    #[test]
    fn sibling_project_does_not_bypass_erc_ownership_conflict() {
        let directory = TempDir::new().unwrap();
        let (outer, _) = crate::tools::schematic_target_tests::native_project(directory.path());
        let (inner, _) =
            crate::tools::schematic_target_tests::native_project(&directory.path().join("nested"));
        let content = std::fs::read_to_string(&outer).unwrap();
        std::fs::write(
            &outer,
            content.replace(
                "\"ampli_ht.kicad_sch\"",
                "\"nested/complex_hierarchy.kicad_sch\"",
            ),
        )
        .unwrap();
        let result = owning_project_root(&inner).unwrap_err().into_tool_result();
        assert_eq!(
            crate::mcp::error::extract_error_kind(&result).as_deref(),
            Some("conflict")
        );
    }

    /// A sheet cycle must not hang the walk.
    #[test]
    fn a_reference_cycle_terminates() {
        let tmp = TempDir::new().unwrap();
        write(tmp.path(), "proj.kicad_pro", "{}");
        root_with_child(tmp.path(), "proj.kicad_sch", "a.kicad_sch");
        root_with_child(tmp.path(), "a.kicad_sch", "proj.kicad_sch");
        let stranger = blank(tmp.path(), "stranger.kicad_sch");

        let result = owning_project_root(&stranger)
            .unwrap_err()
            .into_tool_result();
        assert_eq!(
            crate::mcp::error::extract_error_kind(&result).as_deref(),
            Some("conflict")
        );
    }
}

#[cfg(test)]
mod erc_copy_tests {
    use super::*;
    use crate::tools::ServerConfig;
    use std::sync::Arc;

    fn ctx(cli: &Path) -> ToolContext {
        ToolContext::new(
            ServerConfig {
                kicad_cli: cli.to_string_lossy().into_owned(),
                ..Default::default()
            },
            Arc::new(crate::router::ToolRouter::new()),
        )
    }

    fn body(result: &CallToolResult) -> serde_json::Value {
        let crate::mcp::protocol::ToolContent::Text { text } = &result.content[0] else {
            panic!("expected text content");
        };
        serde_json::from_str(text).unwrap_or_else(|_| json!({ "text": text }))
    }

    /// `run_erc` used to run kicad-cli on the project, which creates
    /// `<project>.kicad_prl` there. The fake kicad-cli does the same, records
    /// the file it was given, and checks that the project's library table is
    /// beside it with `${KIPRJMOD}` pointing at the project.
    #[cfg(unix)]
    #[tokio::test]
    async fn erc_runs_on_a_copy_that_carries_the_library_tables() {
        let tmp = tempfile::tempdir().unwrap();
        let project = tmp.path().join("project");
        std::fs::create_dir_all(&project).unwrap();
        std::fs::write(
            project.join("top.kicad_sch"),
            "(kicad_sch (version 20250114) (generator \"eeschema\") \
             (uuid \"00000000-0000-0000-0000-000000000001\") (paper \"A4\") \
             (property \"Sim.Library\" \"models/a.lib\" (at 0 0 0)))",
        )
        .unwrap();
        std::fs::write(project.join("top.kicad_pro"), "{}").unwrap();
        std::fs::write(
            project.join("sym-lib-table"),
            "(sym_lib_table (lib (name \"p\")(type \"KiCad\")(uri \"${KIPRJMOD}/p.kicad_sym\")))",
        )
        .unwrap();
        let record = tmp.path().join("input");
        let table = tmp.path().join("table");
        let sheet = tmp.path().join("sheet");
        // Arguments: sch erc --output <out> --format json --units mm <input>.
        let fake = cli::test_support::write_script(
            tmp.path(),
            "fake-kicad-cli",
            &format!(
                "#!/bin/sh\nprintf '%s' \"$9\" > \"{}\"\n\
                 cp \"$(dirname \"$9\")/sym-lib-table\" \"{}\"\n\
                 cp \"$9\" \"{}\"\n\
                 : > \"${{9%.kicad_sch}}.kicad_prl\"\n\
                 printf '%s' '{{\"kicad_version\":\"10.0.8\",\"coordinate_units\":\"mm\",\"sheets\":[{{\"path\":\"/\",\"violations\":[]}}]}}' > \"$4\"\n",
                record.display(),
                table.display(),
                sheet.display()
            ),
            "",
        );
        let before: Vec<_> = std::fs::read_dir(&project)
            .unwrap()
            .flatten()
            .map(|e| e.file_name())
            .collect();
        let result = handle_run_erc(
            &json!({ "schematic": project.join("top.kicad_sch") }),
            &ctx(&fake),
        )
        .await
        .unwrap();
        assert!(!result.is_error, "{}", body(&result));
        let after: Vec<_> = std::fs::read_dir(&project)
            .unwrap()
            .flatten()
            .map(|e| e.file_name())
            .collect();
        assert_eq!(before.len(), after.len(), "the project gained a file");
        let input = PathBuf::from(std::fs::read_to_string(&record).unwrap());
        assert!(!input.starts_with(&project), "{}", input.display());
        let copied_table = std::fs::read_to_string(&table).unwrap();
        let live = project.to_string_lossy();
        assert!(
            copied_table.contains(&format!("{live}/p.kicad_sym")),
            "{copied_table}"
        );
        assert!(!copied_table.contains("KIPRJMOD"), "{copied_table}");
        // Model paths resolve against the copy's folder, so they are made
        // absolute, pointing at the project.
        let copied_sheet = std::fs::read_to_string(&sheet).unwrap();
        assert!(!copied_sheet.contains("\"models/a.lib\""), "{copied_sheet}");
        assert!(
            copied_sheet.contains(&*project.join("models/a.lib").to_string_lossy()),
            "{copied_sheet}"
        );
    }

    #[test]
    fn both_spellings_of_kiprjmod_are_rewritten_and_a_missing_table_is_skipped() {
        let tmp = tempfile::tempdir().unwrap();
        let project = tmp.path().join("p");
        let copy = tmp.path().join("c");
        std::fs::create_dir_all(&project).unwrap();
        std::fs::create_dir_all(&copy).unwrap();
        std::fs::write(
            project.join("fp-lib-table"),
            "(fp_lib_table (lib (uri \"${KIPRJMOD}/a.pretty\")) (lib (uri \"$(KIPRJMOD)/b.pretty\")))",
        )
        .unwrap();
        crate::sheet_copy::copy_library_tables(&project, &copy).unwrap();
        let text = std::fs::read_to_string(copy.join("fp-lib-table")).unwrap();
        assert!(!text.contains("KIPRJMOD"), "{text}");
        assert_eq!(text.matches(&*project.to_string_lossy()).count(), 2);
        assert!(!copy.join("sym-lib-table").exists());
    }

    /// A row of type `Table` loads another table file, whose own
    /// `${KIPRJMOD}` rows would mean the copy: the nested table is copied
    /// with the same rewrite, and the row keeps naming it in the copy.
    #[test]
    fn a_nested_library_table_is_copied_with_its_rows_rewritten() {
        let tmp = tempfile::tempdir().unwrap();
        let project = tmp.path().join("p");
        let copy = tmp.path().join("c");
        std::fs::create_dir_all(project.join("tables")).unwrap();
        std::fs::create_dir_all(&copy).unwrap();
        std::fs::write(
            project.join("sym-lib-table"),
            "(sym_lib_table (lib (name \"sub\")(type \"Table\")(uri \"${KIPRJMOD}/tables/sub-sym-lib-table\")))",
        )
        .unwrap();
        std::fs::write(
            project.join("tables/sub-sym-lib-table"),
            "(sym_lib_table (lib (name \"a\")(type \"KiCad\")(uri \"${KIPRJMOD}/a.kicad_sym\")))",
        )
        .unwrap();
        crate::sheet_copy::copy_library_tables(&project, &copy).unwrap();
        let top = std::fs::read_to_string(copy.join("sym-lib-table")).unwrap();
        let nested_copy = copy.join(".copperpour-tables/0-sub-sym-lib-table");
        assert!(
            top.contains(&format!("\"{}\"", nested_copy.to_string_lossy())),
            "{top}"
        );
        let nested = std::fs::read_to_string(&nested_copy).unwrap();
        assert!(
            nested.contains(&format!("{}/a.kicad_sym", project.to_string_lossy())),
            "{nested}"
        );
    }

    /// A nested row whose path leaves the project (`..`) is copied like any
    /// other into the copy's own table folder: nothing is written outside the
    /// copy, and the shared table it names is left as it was. Before review 2
    /// the copy was written at the row's path, which could name any file.
    #[test]
    fn a_nested_table_outside_the_project_is_copied_inside_the_copy() {
        let tmp = tempfile::tempdir().unwrap();
        let project = tmp.path().join("p");
        let shared = tmp.path().join("shared");
        let copy = tmp.path().join("stage/c");
        std::fs::create_dir_all(&project).unwrap();
        std::fs::create_dir_all(&shared).unwrap();
        std::fs::create_dir_all(&copy).unwrap();
        let shared_text =
            "(sym_lib_table (lib (name \"a\")(type \"KiCad\")(uri \"${KIPRJMOD}/a.kicad_sym\")))";
        std::fs::write(shared.join("t"), shared_text).unwrap();
        std::fs::write(
            project.join("sym-lib-table"),
            "(sym_lib_table (lib (name \"s\")(type \"Table\")(uri \"${KIPRJMOD}/../shared/t\")))",
        )
        .unwrap();
        crate::sheet_copy::copy_library_tables(&project, &copy).unwrap();
        assert_eq!(
            std::fs::read_to_string(shared.join("t")).unwrap(),
            shared_text
        );
        let mut written: Vec<_> = walk(tmp.path());
        written.sort();
        assert!(
            written.iter().all(|path| path.starts_with(&project)
                || path.starts_with(&shared)
                || path.starts_with(&copy)),
            "{written:?}"
        );
        let nested = std::fs::read_to_string(copy.join(".copperpour-tables/0-t")).unwrap();
        assert!(
            nested.contains(&format!("{}/a.kicad_sym", project.to_string_lossy())),
            "{nested}"
        );
    }

    fn walk(dir: &Path) -> Vec<PathBuf> {
        let mut out = Vec::new();
        for entry in std::fs::read_dir(dir).unwrap().flatten() {
            let path = entry.path();
            if path.is_dir() {
                out.extend(walk(&path));
            } else {
                out.push(path);
            }
        }
        out
    }

    /// Tables naming themselves under many spellings are each copied once,
    /// so the copy ends at once. Before review 2 the copy was made again for
    /// each row at each level: four such rows took 1.9 s and seven passed the
    /// 300 s limit.
    #[test]
    fn a_table_naming_itself_many_times_is_copied_once() {
        let tmp = tempfile::tempdir().unwrap();
        let project = tmp.path().join("p");
        let copy = tmp.path().join("c");
        std::fs::create_dir_all(&project).unwrap();
        std::fs::create_dir_all(&copy).unwrap();
        let mut rows = String::new();
        for count in 1..=8 {
            let spelling = "./".repeat(count);
            rows.push_str(&format!(
                "(lib (name \"n{count}\")(type \"Table\")(uri \"${{KIPRJMOD}}/{spelling}sym-lib-table\"))"
            ));
        }
        std::fs::write(
            project.join("sym-lib-table"),
            format!("(sym_lib_table {rows})"),
        )
        .unwrap();
        let started = std::time::Instant::now();
        crate::sheet_copy::copy_library_tables(&project, &copy).unwrap();
        assert!(started.elapsed() < std::time::Duration::from_secs(2));
        assert_eq!(
            std::fs::read_dir(copy.join(".copperpour-tables"))
                .unwrap()
                .count(),
            1
        );
    }

    /// A nested row with an absolute path is copied too: its own
    /// `${KIPRJMOD}` rows would otherwise mean the copy.
    #[test]
    fn a_nested_table_named_by_an_absolute_path_is_copied() {
        let tmp = tempfile::tempdir().unwrap();
        let project = tmp.path().join("p");
        let copy = tmp.path().join("c");
        std::fs::create_dir_all(&project).unwrap();
        std::fs::create_dir_all(&copy).unwrap();
        let elsewhere = tmp.path().join("t");
        std::fs::write(
            &elsewhere,
            "(sym_lib_table (lib (name \"a\")(type \"KiCad\")(uri \"${KIPRJMOD}/a.kicad_sym\")))",
        )
        .unwrap();
        std::fs::write(
            project.join("sym-lib-table"),
            format!(
                "(sym_lib_table (lib (name \"s\")(type \"Table\")(uri \"{}\")))",
                elsewhere.to_string_lossy()
            ),
        )
        .unwrap();
        crate::sheet_copy::copy_library_tables(&project, &copy).unwrap();
        let nested = std::fs::read_to_string(copy.join(".copperpour-tables/0-t")).unwrap();
        assert!(!nested.contains("KIPRJMOD"), "{nested}");
    }

    /// A double quote cannot be written into a table string; such a project
    /// folder is refused rather than given a table kicad-cli skips.
    #[cfg(unix)]
    #[test]
    fn a_project_folder_with_a_double_quote_is_refused() {
        let tmp = tempfile::tempdir().unwrap();
        let project = tmp.path().join("q\"uote");
        let copy = tmp.path().join("c");
        std::fs::create_dir_all(&project).unwrap();
        std::fs::create_dir_all(&copy).unwrap();
        std::fs::write(project.join("sym-lib-table"), "(sym_lib_table)").unwrap();
        let error = crate::sheet_copy::copy_library_tables(&project, &copy).unwrap_err();
        assert!(error.to_string().contains("double quote"), "{error:#}");
    }

    /// ERC through the tool, on a copy, gives the report kicad-cli gives on
    /// the project itself, violation for violation, and leaves the project
    /// unchanged.
    ///
    ///     KICAD_DEMOS=... cargo test -p copperpour-core --lib erc_live -- --ignored
    #[tokio::test]
    #[ignore = "needs kicad-cli and KICAD_DEMOS"]
    async fn erc_live_on_a_copy_matches_the_project() {
        fn copy_tree(from: &Path, to: &Path) {
            std::fs::create_dir_all(to).unwrap();
            for entry in std::fs::read_dir(from).unwrap().flatten() {
                let path = entry.path();
                if path.is_dir() {
                    copy_tree(&path, &to.join(entry.file_name()));
                } else {
                    std::fs::copy(&path, to.join(entry.file_name())).unwrap();
                }
            }
        }
        let demos = PathBuf::from(std::env::var_os("KICAD_DEMOS").unwrap());
        let cli_path = std::env::var("KICAD_CLI").unwrap_or_else(|_| "kicad-cli".into());
        // Projects with project libraries, with relative SPICE model paths
        // (laser_driver, buck_conv), with an IBIS model, with the symbol table
        // loaded through a nested table, and with a sub-sheet named by an
        // absolute path whose relative model paths are checked (the last).
        for (demo, root, nested) in [
            ("pic_programmer", "pic_programmer.kicad_sch", false),
            (
                "royalblue54L_feather",
                "RoyalBlue54L-Feather.kicad_sch",
                false,
            ),
            ("simulation/laser_driver", "laser_driver.kicad_sch", false),
            (
                "simulation/power_supplies/buck_conv",
                "buck_conv.kicad_sch",
                false,
            ),
            ("simulation/ibis", "ibis.kicad_sch", false),
            ("pic_programmer", "pic_programmer.kicad_sch", true),
            ("absolute", "pic_programmer.kicad_sch", false),
        ] {
            let tmp = tempfile::tempdir().unwrap();
            let project = tmp.path().join("project");
            if demo == "absolute" {
                // pic_programmer whose sub-sheet is laser_driver's, named by
                // an absolute path, with the simulation-model check on, so
                // laser_driver's relative model paths are checked.
                copy_tree(&demos.join("pic_programmer"), &project);
                copy_tree(&demos.join("simulation/laser_driver"), &project.join("ld"));
                let sub = project.join("ld/laser_driver.kicad_sch");
                std::fs::rename(&sub, project.join("laser.kicad_sch")).unwrap();
                for model in ["ad8009.lib", "fzt1049a.lib", "laser.lib"] {
                    std::fs::rename(project.join("ld").join(model), project.join(model)).unwrap();
                }
                let root_file = project.join(root);
                let text = std::fs::read_to_string(&root_file).unwrap();
                let absolute = project
                    .join("laser.kicad_sch")
                    .to_string_lossy()
                    .replace('\\', "/");
                std::fs::write(
                    &root_file,
                    text.replace(
                        "\"Sheetfile\" \"pic_sockets.kicad_sch\"",
                        &format!("\"Sheetfile\" \"{absolute}\""),
                    ),
                )
                .unwrap();
                let pro = project.join("pic_programmer.kicad_pro");
                let mut settings: serde_json::Value =
                    serde_json::from_str(&std::fs::read_to_string(&pro).unwrap()).unwrap();
                settings["erc"]["rule_severities"]["simulation_model_issue"] = json!("error");
                std::fs::write(&pro, settings.to_string()).unwrap();
            } else {
                copy_tree(&demos.join(demo), &project);
            }
            if nested {
                std::fs::rename(
                    project.join("sym-lib-table"),
                    project.join("sub-sym-lib-table"),
                )
                .unwrap();
                std::fs::write(
                    project.join("sym-lib-table"),
                    "(sym_lib_table (version 7) (lib (name \"sub\")(type \"Table\")\
                     (uri \"${KIPRJMOD}/sub-sym-lib-table\")(options \"\")(descr \"\")))",
                )
                .unwrap();
            }
            let _ = std::fs::remove_file(project.join(root).with_extension("kicad_prl"));
            let before: Vec<_> = std::fs::read_dir(&project)
                .unwrap()
                .flatten()
                .map(|e| e.file_name())
                .collect();
            let result = handle_run_erc(
                &json!({ "schematic": project.join(root), "severity": "warning" }),
                &ctx(Path::new(&cli_path)),
            )
            .await
            .unwrap();
            assert!(!result.is_error, "{demo}: {}", body(&result));
            let after: Vec<_> = std::fs::read_dir(&project)
                .unwrap()
                .flatten()
                .map(|e| e.file_name())
                .collect();
            assert_eq!(
                before.len(),
                after.len(),
                "{demo}: the project gained a file"
            );
            let direct = cli::run_erc(&cli_path, &project.join(root)).await.unwrap();
            let on_copy = body(&result);
            assert_eq!(
                on_copy,
                erc_response(&direct, "warning"),
                "{demo}: the report on the copy differs"
            );
            assert!(
                !on_copy.to_string().contains("copperpour-erc-"),
                "{demo}: the report names the temporary copy"
            );
        }
    }
}

#[cfg(test)]
mod erc_response_tests {
    use super::*;

    const AFFECTED_REPORT: &str =
        include_str!("../../tests/fixtures/erc_coordinate_scale_kicad10_0_6.json");

    /// KiCad 10.0.6's own ERC JSON for the `single_pin_nets` hierarchy, with
    /// the version it claims swapped so one fixture covers both sides of the
    /// gate. See `tests/fixtures/erc_coordinate_scale.README.md`.
    fn erc_report(kicad_version: Option<&str>) -> cli::ErcReport {
        let mut raw: serde_json::Value = serde_json::from_str(AFFECTED_REPORT).unwrap();
        match kicad_version {
            Some(version) => raw["kicad_version"] = json!(version),
            None => {
                raw.as_object_mut().unwrap().remove("kicad_version");
            }
        }
        cli::parse_erc_json(&raw).unwrap()
    }

    /// A caller reading `x`/`y` gets a location it can find on the sheet, and
    /// the response says on which side of kicad#25582 that number was made.
    #[test]
    fn the_response_states_what_its_coordinates_are_worth() {
        let response = erc_response(&erc_report(Some("10.0.6")), "warning");

        assert_eq!(response["coordinates"]["status"], "corrected");
        assert_eq!(response["coordinates"]["kicad_version"], "10.0.6");
        assert_eq!(response["coordinates"]["scale_applied"], 100.0);

        let first = &response["violations"][0];
        // KiCad's own text report of this run: `@(69.85 mm, 180.34 mm)`.
        assert_eq!(first["x"], 69.85);
        assert_eq!(first["y"], 180.34);
        assert_eq!(first["items"][0]["x"], 69.85);
        assert!(first["items"][0]["kicad_reported_x"].is_null());
    }

    /// Withholding has to be visible in the response, not just in the parse:
    /// no `x`/`y` anywhere, and KiCad's own number under a name that cannot be
    /// mistaken for a location.
    #[test]
    fn a_withheld_coordinate_leaves_no_location_in_the_response() {
        let response = erc_response(&erc_report(None), "warning");

        assert_eq!(response["coordinates"]["status"], "withheld");
        assert!(response["coordinates"]["scale_applied"].is_null());
        assert!(response["coordinates"]["kicad_version"].is_null());

        for violation in response["violations"].as_array().unwrap() {
            assert!(violation["x"].is_null() && violation["y"].is_null());
            assert_eq!(
                violation["kicad_reported_x"],
                violation["items"][0]["kicad_reported_x"]
            );
            for item in violation["items"].as_array().unwrap() {
                assert!(item["x"].is_null() && item["y"].is_null());
                assert!(item["kicad_reported_x"].is_number());
                assert!(item["kicad_reported_y"].is_number());
            }
        }
        assert_eq!(
            response["violations"][0]["items"][0]["kicad_reported_x"],
            0.6985
        );
    }

    /// The `output` file is the copy that leaves Konnect, so it carries the
    /// same disclosure the response does. Writing the violation array alone
    /// put corrected — or withheld — coordinates in a file with nothing
    /// saying which.
    #[tokio::test]
    async fn the_output_file_carries_the_coordinate_provenance() {
        let project = tempfile::TempDir::new().unwrap();
        let control = tempfile::TempDir::new().unwrap();
        let schematic = project.path().join("board.kicad_sch");
        std::fs::write(&schematic, "(kicad_sch)").unwrap();
        let written = project.path().join("violations.json");

        // `sch erc --output <path>` puts the report path in $4; the fake CLI
        // writes an affected-version report there and exits.
        let report = r#"{"kicad_version":"10.0.6","sheets":[{"path":"/","violations":[{"description":"Pin not connected","items":[{"description":"Symbol R1 Pin 1","pos":{"x":1.0033,"y":1.0414}}],"severity":"error","type":"pin_not_connected"}]}]}"#;
        let cli = crate::tools::cli::test_support::write_script(
            control.path(),
            "fake-kicad-cli",
            &format!("#!/bin/sh\nprintf '%s' '{report}' > \"$4\"\nexit 0\n"),
            &format!("@echo off\r\n> \"%~4\" echo {report}\r\nexit /b 0\r\n"),
        );

        let ctx = crate::tools::ToolContext::new(
            crate::tools::ServerConfig {
                kicad_cli: cli.to_str().unwrap().to_string(),
                ..Default::default()
            },
            std::sync::Arc::new(crate::router::ToolRouter::new()),
        );

        handle_run_erc(
            &json!({
                "schematic": schematic.display().to_string(),
                "output": written.display().to_string(),
            }),
            &ctx,
        )
        .await
        .expect("the fake CLI reports one violation");

        let file: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(&written).unwrap()).unwrap();
        assert_eq!(file["coordinates"]["status"], "corrected");
        assert_eq!(file["coordinates"]["scale_applied"], 100.0);
        assert_eq!(file["violations"][0]["x"], 100.33);
        assert_eq!(file["violations"][0]["items"][0]["y"], 104.14);
    }

    /// The severity filter and the counts beside it are unchanged by any of
    /// this. `kicad-cli` printed "Found 11 violations" for this run, and its
    /// text report lists 3 errors and 8 warnings.
    #[test]
    fn the_counts_and_the_severity_filter_are_unchanged() {
        let all = erc_response(&erc_report(Some("10.0.6")), "warning");
        assert_eq!(all["total"], 11);
        assert_eq!(all["errors"], 3);
        assert_eq!(all["warnings"], 8);

        let errors_only = erc_response(&erc_report(Some("10.0.6")), "error");
        assert_eq!(errors_only["total"], 3);
        assert_eq!(errors_only["warnings"], 0);
    }
}
