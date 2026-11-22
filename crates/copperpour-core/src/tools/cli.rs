//! kicad-cli subprocess wrapper for KiCAD 10.
//!
//! All exports, ERC, DRC, and annotation operations shell out to kicad-cli.
//! This module provides a typed interface to those commands.
//!
//! VERIFIED against: kicad-cli from KiCAD 10.0 (C:\Program Files\KiCad\10.0\bin\kicad-cli.exe)
//! Commands validated: sch erc, sch export (bom/netlist/pdf/svg), pcb drc,
//!   pcb export (gerbers/drill/pdf/svg/step/vrml/pos/ipcd356/dxf/gencad/ipc2581/odb),
//!   pcb render

use anyhow::{Context, Result};
use copperpour_sexp::board::{ItemOwner, UuidIndexEntry};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;
use tokio::process::Command;
use tokio::time::timeout;
use tracing::{debug, info, warn};

/// Extended timeout for long operations (export, ERC, DRC).
const LONG_TIMEOUT: Duration = Duration::from_secs(600);

fn cli_failure_diagnostics(stdout: &[u8], stderr: &[u8]) -> String {
    let stdout = String::from_utf8_lossy(stdout);
    let stderr = String::from_utf8_lossy(stderr);
    let stdout = stdout.trim();
    let stderr = stderr.trim();

    match (stdout.is_empty(), stderr.is_empty()) {
        (false, false) => format!("stdout:\n{stdout}\nstderr:\n{stderr}"),
        (false, true) => format!("stdout:\n{stdout}"),
        (true, false) => format!("stderr:\n{stderr}"),
        (true, true) => "no diagnostic output".to_string(),
    }
}

// ─── Result Types ─────────────────────────────────────────────────────────────

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ErcViolation {
    pub severity: String,
    pub description: String,
    /// KiCad's rule key (`"pin_to_pin"`, `"pin_not_connected"`, …). Stable,
    /// unlike the prose description beside it.
    pub rule: String,
    pub sheet: Option<String>,
    /// Every item the rule caught, in report order. A `pin_to_pin` violation
    /// always names two pins and the second is regularly the actionable one,
    /// so keeping only the first hid what explains the violation.
    pub items: Vec<ReportItem>,
}

/// Everything `run_erc` answers with: the violations, and what was done to
/// their coordinates.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ErcReport {
    pub violations: Vec<ErcViolation>,
    pub coordinates: ErcCoordinates,
}

/// What happened to the coordinates in an ERC report, and why.
///
/// KiCad's ERC *JSON* writer divided every `pos` by 100, from the release that
/// introduced it (8.0) through 10.0.6: it formatted schematic internal units
/// through `pcbIUScale` (1e6 IU/mm) where the text report used `schIUScale`
/// (1e4 IU/mm). Upstream fixed exactly that line in `6d8e1fe` for 10.0.7
/// ([kicad#25582]). `pcb drc` has its own writer and never shared the fault,
/// so the correction is scoped to this one reader (#541).
///
/// [kicad#25582]: https://gitlab.com/kicad/code/kicad/-/issues/25582
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ErcCoordinates {
    pub status: ErcCoordinateStatus,
    /// The version that wrote this report, as the report itself states it.
    /// That is the binary which produced these numbers, which is what the
    /// classification needs — not whatever `kicad-cli --version` answers now.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub kicad_version: Option<String>,
    /// What every coordinate was multiplied by. Only set for `corrected`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub scale_applied: Option<f64>,
    pub reason: String,
}

/// Whether an ERC report's coordinates can be believed, after checking the
/// version that wrote them against the scaling defect described on
/// [`ErcCoordinates`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ErcCoordinateStatus {
    /// A version proven affected wrote the report; every coordinate was
    /// multiplied back by 100.
    Corrected,
    /// A version with the upstream fix wrote it; the coordinates are KiCad's
    /// own, untouched.
    Verbatim,
    /// The writing version could not be classified, so no coordinate is
    /// reported as a location. KiCad's own numbers are kept in
    /// [`ReportItem::kicad_reported_pos`], unscaled, for diagnosis.
    Withheld,
}

/// One item involved in an ERC or DRC violation. Both reports use the same
/// item shape, so both parsers decode it the same way.
///
/// The four ownership fields are filled in by [`enrich_drc_items`] on the DRC
/// path only — ERC has no board to index — and every one of them serialises
/// away when it was never set, so the ERC response and any caller that ignores
/// them see exactly the shape they saw before (#413).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ReportItem {
    pub description: String,
    pub pos: Option<ReportPos>,
    /// Absent rather than null when KiCad names no item id, which is the
    /// shape both the ERC and DRC responses have always had.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub uuid: Option<String>,
    /// The position exactly as KiCad wrote it, kept only when the ERC report's
    /// version could not be classified against the scaling defect and `pos`
    /// was therefore withheld. Never set on the DRC path.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kicad_reported_pos: Option<ReportPos>,
    /// Whether ownership was resolved, and if not, why. Absent when ownership
    /// enrichment did not run at all.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ownership_status: Option<OwnershipStatus>,
    /// The board node's head — `fp_circle`, `gr_line`, `pad`, `segment`, … —
    /// as the `.kicad_pcb` spells it. Only set when the item resolved.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub item_kind: Option<String>,
    /// The resolved item's single `(layer …)`, when it names one. Only set
    /// when the item resolved.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub layer: Option<String>,
    /// Three states, which is why this is nested:
    ///
    /// - outer `None` — enrichment never ran (ERC, or the board could not be
    ///   re-read); the key is absent from the JSON entirely.
    /// - `Some(None)` — enrichment ran and could not resolve the item; the key
    ///   serialises as `"owner": null`, paired with an `ownership_status` that
    ///   says why.
    /// - `Some(Some(owner))` — resolved.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub owner: Option<Option<ItemOwner>>,
}

/// Why a DRC report item does or does not name an owner.
///
/// Only ever set from an exact UUID lookup against the saved board. There is
/// deliberately no "guessed" state: inferring ownership from a description
/// like `"Circle of J1"` is what this field exists to replace.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OwnershipStatus {
    /// The item's UUID was found in the board; `owner` names what owns it.
    Resolved,
    /// KiCad reported this item without a UUID, so there is nothing to look
    /// up. `owner` is null.
    UuidMissing,
    /// The item's UUID is not in the board Konnect indexed — a stale report,
    /// or a board saved after the run. `owner` is null.
    NotFound,
    /// The same UUID appears on more than one board item, so file order cannot
    /// be used to choose an owner.
    Ambiguous,
    /// The board could not be reread or parsed, so no ownership lookup was
    /// possible.
    Unavailable,
}

impl ReportItem {
    /// Resolve this item against a board's UUID index, in place.
    ///
    /// Exact UUID match or nothing: an unmatched item is left explicitly
    /// unresolved rather than defaulted to `board`, because "we could not tell"
    /// and "the board owns it" lead to opposite repairs.
    fn resolve_ownership(&mut self, index: &HashMap<String, UuidIndexEntry>) {
        let Some(uuid) = self.uuid.as_deref() else {
            self.ownership_status = Some(OwnershipStatus::UuidMissing);
            self.owner = Some(None);
            return;
        };
        match index.get(uuid) {
            Some(UuidIndexEntry::Unique(identity)) => {
                self.ownership_status = Some(OwnershipStatus::Resolved);
                self.item_kind = Some(identity.item_kind.clone());
                self.layer = identity.layer.clone();
                self.owner = Some(Some(identity.owner.clone()));
            }
            Some(UuidIndexEntry::Ambiguous) => {
                self.ownership_status = Some(OwnershipStatus::Ambiguous);
                self.owner = Some(None);
            }
            None => {
                self.ownership_status = Some(OwnershipStatus::NotFound);
                self.owner = Some(None);
            }
        }
    }

    /// Put an ERC coordinate back where it belongs, or withhold it, according
    /// to what the report's version is worth. The DRC path never calls this.
    ///
    /// The correction is rounded to nanometre-scale precision because
    /// `0.6985 × 100.0` is `69.85000000000001` in binary floating point, and a
    /// coordinate that reads as 12 decimals of a millimetre invites a caller
    /// to believe a precision KiCad never had: the schematic grid is 1e4 IU/mm.
    fn apply_erc_coordinates(&mut self, coordinates: &ErcCoordinates) {
        fn corrected(value: f64) -> f64 {
            const ROUND_TO: f64 = 1e6;
            (value * ERC_JSON_SCALE_CORRECTION * ROUND_TO).round() / ROUND_TO
        }

        match coordinates.status {
            ErcCoordinateStatus::Verbatim => {}
            ErcCoordinateStatus::Corrected => {
                if let Some(pos) = self.pos.as_mut() {
                    pos.x = corrected(pos.x);
                    pos.y = corrected(pos.y);
                }
            }
            ErcCoordinateStatus::Withheld => self.kicad_reported_pos = self.pos.take(),
        }
    }
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
pub struct ReportPos {
    pub x: f64,
    pub y: f64,
}

/// DRC checks whose findings mean the board builds a different circuit from
/// the schematic, which no fabricator checks: copper of two nets joined, or
/// parts and pins that differ from the schematic. Their findings give NEEDS
/// REVIEW in the readiness check, and NEEDS ATTENTION in the design review,
/// wherever they do not block: open below error, excluded, or with the check
/// set to "ignore"
/// (decided 2026-11-22 by the author and an independent second opinion in
/// agreement). Which check reports a short depends on its shape, measured on
/// kicad-cli 10.0.8 (`scripts/measure_drc_short_reporting.py`): a track over a
/// pad of another net gives `shorting_items`, a track joining a track of
/// another net only `tracks_crossing`. Not here: `footprint_symbol_mismatch`
/// (a package difference caught at assembly); unconnected items (counted by a
/// second run).
pub const CIRCUIT_CHECKS: [&str; 6] = [
    "shorting_items",
    "tracks_crossing",
    "net_conflict",
    "missing_footprint",
    "extra_footprint",
    "duplicate_footprints",
];

/// Checks that give NEEDS REVIEW only when set to "ignore": a `clearance`
/// finding at distance 0 is copper of two nets touching, which a fabricator
/// working from Gerbers cannot see (measured on kicad-cli 10.0.8: a track
/// over a zone of another net is reported as `clearance`, actual 0, and
/// `tracks_crossing`, and both disappear when `shorting_items` and
/// `clearance` are ignored together). A short reported only through
/// `clearance` has not been measured. Most clearance findings
/// are tolerances, so an open or excluded one is not treated as a circuit
/// finding (telling them apart would need KiCad's description text;
/// docs/BACKLOG.md). Not here: `copper_edge_clearance` (the board edge is not
/// a net) and `hole_clearance` (not measured).
pub const IGNORED_CIRCUIT_CHECKS: [&str; 1] = ["clearance"];

/// The checks through which kicad-cli reports a short (measured, see
/// [`CIRCUIT_CHECKS`]); with any of them skipped, a short can go unreported,
/// so the SES evidence does not call a route clean. Ignoring `shorting_items`
/// and `clearance` together also hides `tracks_crossing` (measured).
pub const SHORT_CHECKS: [&str; 3] = ["shorting_items", "tracks_crossing", "clearance"];

/// How to leave the NEEDS REVIEW a finding of `rule` gives.
fn circuit_exit(rule: &str) -> &'static str {
    match rule {
        "shorting_items" | "tracks_crossing" | "clearance" => {
            "separate the copper of the two nets, or make an intended short with a net tie \
             footprint, which DRC accepts"
        }
        "net_conflict" => {
            "make the symbol's pins and the footprint's pads agree: add the pad, mark the pin \
             unconnected, or correct the net in the schematic, then update the PCB"
        }
        "missing_footprint" => {
            "place the footprint by updating the PCB from the schematic, or set the symbol to \
             exclude from board"
        }
        "extra_footprint" => {
            "delete the footprint, add it to the schematic, or set its \"not in schematic\" \
             attribute"
        }
        "duplicate_footprints" => "remove the duplicate footprint, or give it its own reference",
        _ => "fix it in the PCB editor",
    }
}

/// The rules of `rules`, each with its exit, as one fix text.
fn circuit_fix(rules: &std::collections::BTreeSet<&str>, before: &str) -> String {
    let exits: Vec<String> = rules
        .iter()
        .map(|rule| format!("{rule}: {}", circuit_exit(rule)))
        .collect();
    format!("{before}{}", exits.join("; "))
}

impl DrcReport {
    /// The issues, as (issue, fix) texts, for findings of [`CIRCUIT_CHECKS`]
    /// that do not block: open below error, excluded, the check set to
    /// "ignore" (also [`IGNORED_CIRCUIT_CHECKS`]), or skipped checks not
    /// known. Readiness and the design review both report them, as warnings,
    /// so the two tools agree.
    pub fn circuit_issues(&self) -> Vec<(String, String)> {
        use std::collections::{BTreeMap, BTreeSet};
        let mut issues = Vec::new();
        fn counted(findings: Vec<&DrcViolation>) -> (String, BTreeSet<&str>) {
            let mut by_rule = BTreeMap::<&str, usize>::new();
            for v in findings {
                *by_rule.entry(v.rule.as_str()).or_insert(0) += 1;
            }
            let text = by_rule
                .iter()
                .map(|(rule, n)| format!("{n} {rule}"))
                .collect::<Vec<_>>()
                .join(", ");
            (text, by_rule.into_keys().collect())
        }
        let open: Vec<_> = self
            .all()
            .filter(|v| v.severity != "error" && CIRCUIT_CHECKS.contains(&v.rule.as_str()))
            .collect();
        if !open.is_empty() {
            let (text, rules) = counted(open);
            issues.push((
                format!(
                    "DRC finding(s) at warning severity that mean connections differ from the \
                     schematic: {text}"
                ),
                circuit_fix(&rules, "To fix: "),
            ));
        }
        let excluded: Vec<_> = self
            .excluded
            .iter()
            .filter(|v| CIRCUIT_CHECKS.contains(&v.rule.as_str()))
            .collect();
        if !excluded.is_empty() {
            let (text, rules) = counted(excluded);
            issues.push((
                format!(
                    "DRC finding(s) that mean connections differ from the schematic, which the \
                     project's DRC exclusions waive: {text}"
                ),
                circuit_fix(
                    &rules,
                    "Confirm each is intended, then fix it and remove the exclusion (\
                     excluded_items lists them; run_drc lists all): ",
                ),
            ));
        }
        match &self.ignored_checks {
            Some(checks) => {
                let ignored: BTreeSet<&str> = checks
                    .iter()
                    .map(|check| check.key.as_str())
                    .filter(|key| {
                        CIRCUIT_CHECKS.contains(key) || IGNORED_CIRCUIT_CHECKS.contains(key)
                    })
                    .collect();
                if !ignored.is_empty() {
                    // The count of findings is not known: the private copy
                    // used for unconnected items has no schematic.
                    issues.push((
                        format!(
                            "DRC check(s) set to \"ignore\" in the project: {}; their findings, \
                             if any, are not reported",
                            ignored.iter().copied().collect::<Vec<_>>().join(", ")
                        ),
                        "Set each to warning or error in Board Setup > Design Rules > Violation \
                         Severity and re-run DRC; these checks find copper of two nets joined, or \
                         parts and pins that differ from the schematic, which a fabricator does \
                         not check"
                            .to_string(),
                    ));
                }
            }
            // Neither kicad-cli's report nor the project file said which
            // checks were skipped, so an ignored short check cannot be ruled
            // out; reported, not read as none.
            None => issues.push((
                "It is not known which DRC checks were skipped: kicad-cli's report did not list \
                 them, and the project file could not be read"
                    .to_string(),
                "Check Board Setup > Design Rules > Violation Severity for checks set to ignore, \
                 and make the project file readable"
                    .to_string(),
            )),
        }
        issues
    }

    /// The checks of [`SHORT_CHECKS`] this run skipped, or `None` when the
    /// skipped checks are not known.
    pub fn short_checks_skipped(&self) -> Option<Vec<&str>> {
        self.ignored_checks.as_ref().map(|checks| {
            checks
                .iter()
                .map(|check| check.key.as_str())
                .filter(|key| SHORT_CHECKS.contains(key))
                .collect()
        })
    }
}

/// Excluded findings each summary tool lists one by one (about 12 KB at the
/// 600 bytes per entry measured in review 2 of the exclusions step).
pub const EXCLUDED_ITEMS_IN_SUMMARIES: usize = 20;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DrcViolation {
    pub severity: String,
    pub description: String,
    /// KiCad's rule key (`"silk_edge_clearance"`, `"clearance"`, …). This is
    /// what a caller needs to fix or waive the rule; the prose description
    /// alone is not addressable.
    pub rule: String,
    /// Where to look. KiCad reports one position per *involved item*, not one
    /// per violation, so this is the first item's — which is what the report
    /// used to try to read from a top-level `pos` field that does not exist,
    /// making every position `null`.
    pub pos: Option<ReportPos>,
    /// Every item the rule caught, in report order. The prose description of
    /// an `unconnected_items` violation is a constant, so the pads and the net
    /// its items name are the only record of what is unrouted — and two
    /// violations sharing a rule, a description and a first position differ
    /// nowhere else.
    pub items: Vec<ReportItem>,
    /// For an excluded item ([`DrcReport::excluded`]), the comment the user
    /// gave the exclusion in KiCad. Absent for open findings and for an
    /// exclusion without a comment.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub exclusion_comment: Option<String>,
    /// For an excluded item, the report category kicad-cli listed it under
    /// (`violations`, `unconnected_items` or `schematic_parity`). Not
    /// serialised; the code uses it in place of guessing from the rule name.
    #[serde(skip)]
    pub excluded_from: Option<&'static str>,
}

/// Everything `kicad-cli pcb drc` reports, not just the part Konnect used to
/// read.
///
/// The JSON carries three sibling arrays. Konnect took `violations` and
/// dropped the other two, so a board with an unrouted net — which is what
/// `unconnected_items` is for — came back clean from every tool that gates on
/// DRC (#245).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DrcReport {
    pub violations: Vec<DrcViolation>,
    /// `None` means this kicad-cli did not report the category at all, or the
    /// board's project sets the check to "ignore" and the second run that
    /// counts them failed or its other findings differed from the first run's
    /// (`unconnected_items_diagnostic` says so). Neither is the same as "there are none", and neither may be
    /// rendered as zero.
    pub unconnected_items: Option<Vec<DrcViolation>>,
    /// `None` also when the parity test could not compare anything: kicad-cli
    /// writes an *empty* array when no schematic exists beside the board,
    /// which is not a checked zero (#516). `schematic_parity_diagnostic` says
    /// which of the two it was.
    pub schematic_parity: Option<Vec<DrcViolation>>,
    /// Why ownership enrichment was unavailable for this report. Absent when
    /// enrichment completed normally.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ownership_diagnostic: Option<String>,
    /// Why `schematic_parity` is `None` although the parity test was requested:
    /// there was no schematic beside the board for kicad-cli to compare against.
    /// Absent when parity was checked, or when this kicad-cli never reported the
    /// category at all.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub schematic_parity_diagnostic: Option<String>,
    /// Why `unconnected_items` is `None` although kicad-cli reported the
    /// category: the board's project sets that check's severity to "ignore",
    /// so kicad-cli reported none, and the second run that counts them failed
    /// or its other findings differed from the first run's. Absent otherwise.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub unconnected_items_diagnostic: Option<String>,
    /// Set when the project sets the unconnected-items check to "ignore" and
    /// `unconnected_items` therefore comes from a second DRC run on a private
    /// copy with that check at "error". The items are then reported as
    /// warnings, since the project waives them; this says so.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub unconnected_items_waiver: Option<String>,
    /// Findings the project's `drc_exclusions` exclude, from every category,
    /// with the user's comment. kicad-cli reports them only when asked
    /// (`--severity-exclusions`), marked `"excluded": true`; they are kept
    /// out of the other lists, so their counts are what KiCad shows as
    /// open findings. A waiver is shown, not hidden (2026-11-22).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub excluded: Vec<DrcViolation>,
    /// The checks kicad-cli skipped because their severity is "ignore", as
    /// its report lists them (`ignored_checks`, measured on 10.0.8). It names
    /// the checks the project sets to "ignore" and those KiCad ignores by
    /// default, so a zero in a skipped check is not read as checked. It is
    /// the first run's list: `unconnected_items` stays in it when a second
    /// run counted those items. Repeated keys are listed once; a list with an
    /// entry that has no string `key` is replaced by the fallback.
    /// When the report has no list, the runner fills it from the project
    /// file; `None` when that file cannot be read or parsed, has a non-string
    /// severity, or gives more than 200 entries (`project_ignored_checks`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ignored_checks: Option<Vec<IgnoredCheck>>,
}

/// One DRC check kicad-cli skipped: its key (the name in Board Setup's
/// severity table and in a violation's `rule`) and KiCad's description.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct IgnoredCheck {
    pub key: String,
    pub description: String,
}

impl DrcReport {
    /// Findings across every category, for a caller that just wants to know
    /// whether the board is clean.
    pub fn all(&self) -> impl Iterator<Item = &DrcViolation> {
        self.violations
            .iter()
            .chain(self.unconnected_items.iter().flatten())
            .chain(self.schematic_parity.iter().flatten())
    }

    /// Every finding across every category, mutably, excluded findings
    /// included — the enrichment pass walks this so no category can be left
    /// behind (#413). Unlike [`DrcReport::all`], which counts open findings.
    fn all_mut(&mut self) -> impl Iterator<Item = &mut DrcViolation> {
        self.violations
            .iter_mut()
            .chain(self.unconnected_items.iter_mut().flatten())
            .chain(self.schematic_parity.iter_mut().flatten())
            .chain(self.excluded.iter_mut())
    }

    /// The excluded findings as every tool reports them, bounded so a project
    /// with hundreds of exclusions cannot make the response too large for
    /// the client (review 2 measured 600 bytes per entry, and a 492 KB
    /// design review with 489 exclusions). Decided 2026-11-22 by the author
    /// and an independent second opinion in agreement:
    /// - `count`, and `errors`, the excluded findings at error severity;
    /// - `groups`: one per rule and severity, errors first, with its count
    ///   and the number of distinct comments (`commented` counts those with
    ///   one). Never cut: KiCad's rule set bounds it to about a hundred.
    /// - `items`: up to `limit` findings, chosen so that each group has one
    ///   listed before any group has two, errors first, then by rule and
    ///   position. Each has rule, severity, description, comment (`null`
    ///   when the exclusion has none), position and items (the items tell two
    ///   excluded unconnected items apart); `shown` and `truncated` say
    ///   whether any were left out;
    /// - `full_report`: where the complete list is, when the caller wrote it.
    pub fn excluded_summary(&self, limit: usize, full_report: Option<&str>) -> serde_json::Value {
        use std::collections::{BTreeMap, BTreeSet};
        let is_error = |v: &DrcViolation| v.severity == "error";
        let position = |v: &DrcViolation| v.pos.map_or((f64::MAX, f64::MAX), |p| (p.x, p.y));
        let mut ordered: Vec<&DrcViolation> = self.excluded.iter().collect();
        ordered.sort_by(|a, b| {
            (!is_error(a))
                .cmp(&!is_error(b))
                .then_with(|| a.rule.cmp(&b.rule))
                .then_with(|| a.severity.cmp(&b.severity))
                .then_with(|| {
                    position(a)
                        .partial_cmp(&position(b))
                        .unwrap_or(std::cmp::Ordering::Equal)
                })
        });
        // Groups in the same order; each entry: (count, commented, comments).
        type Group<'a> = (usize, usize, BTreeSet<&'a str>);
        let mut groups: BTreeMap<(bool, &str, &str), Group> = BTreeMap::new();
        for v in &ordered {
            let group = groups
                .entry((!is_error(v), v.rule.as_str(), v.severity.as_str()))
                .or_default();
            group.0 += 1;
            if let Some(comment) = v.exclusion_comment.as_deref() {
                group.1 += 1;
                group.2.insert(comment);
            }
        }
        // Round by round: the n-th finding of every group before the
        // (n+1)-th of any, so a large group cannot take every place.
        let mut rank: BTreeMap<(bool, &str, &str), usize> = BTreeMap::new();
        let mut ranked: Vec<(usize, usize, &DrcViolation)> = ordered
            .iter()
            .enumerate()
            .map(|(index, v)| {
                let r = rank
                    .entry((!is_error(v), v.rule.as_str(), v.severity.as_str()))
                    .or_insert(0);
                *r += 1;
                (*r, index, *v)
            })
            .collect();
        ranked.sort_by_key(|(r, index, _)| (*r, *index));
        let mut chosen: Vec<(usize, &DrcViolation)> = ranked
            .into_iter()
            .take(limit)
            .map(|(_, index, v)| (index, v))
            .collect();
        chosen.sort_by_key(|(index, _)| *index);
        let items: Vec<serde_json::Value> = chosen
            .iter()
            .map(|(_, v)| {
                serde_json::json!({
                    "rule": v.rule,
                    "severity": v.severity,
                    "description": v.description,
                    "comment": v.exclusion_comment,
                    "pos": v.pos,
                    "items": v.items,
                })
            })
            .collect();
        serde_json::json!({
            "count": self.excluded.len(),
            "errors": self.excluded.iter().filter(|v| is_error(v)).count(),
            "groups": groups
                .iter()
                .map(|((_, rule, severity), (count, commented, comments))| serde_json::json!({
                    "rule": rule,
                    "severity": severity,
                    "count": count,
                    "commented": commented,
                    "distinct_comments": comments.len(),
                }))
                .collect::<Vec<_>>(),
            "shown": items.len(),
            "truncated": items.len() < self.excluded.len(),
            "items": items,
            "full_report": full_report,
        })
    }

    pub fn error_count(&self) -> usize {
        self.all().filter(|v| v.severity == "error").count()
    }

    /// Categories this kicad-cli did not report, by name. A gate that wants to
    /// fail closed needs to know its evidence was incomplete.
    pub fn missing_categories(&self) -> Vec<&'static str> {
        let mut missing = Vec::new();
        if self.unconnected_items.is_none() {
            missing.push("unconnected_items");
        }
        if self.schematic_parity.is_none() {
            missing.push("schematic_parity");
        }
        missing
    }

    fn mark_ownership_unavailable(&mut self, reason: String) {
        self.ownership_diagnostic = Some(reason);
        for item in self
            .all_mut()
            .flat_map(|violation| violation.items.iter_mut())
        {
            item.ownership_status = Some(OwnershipStatus::Unavailable);
            item.item_kind = None;
            item.layer = None;
            item.owner = Some(None);
        }
    }
}

// ─── KiCAD CLI Runner ─────────────────────────────────────────────────────────

/// Turn the configured `kicad_cli` value into something `Command::new` can
/// actually start.
///
/// Turn the configured `kicad_cli` value into something `Command::new` can
/// actually start.
///
/// The default configuration is the bare filename, and KiCad 10's installer
/// does not put `kicad-cli` on PATH, so on a stock Windows install every
/// kicad-cli-backed tool failed until the user hand-edited the config (#460).
/// #344 taught `kicad_install` where KiCad lives, but only the library
/// resolver asked it; this spawn path kept passing the raw string through,
/// which is why the failure reproduced on a build that already had #344.
///
/// Three cases, and they are deliberately not one:
///
/// - **Empty** means "no kicad-cli". It stays empty so the spawn fails with
///   the familiar error. Sixty-odd test fixtures rely on that sentinel, and a
///   user who blanks the value has said something, not nothing.
/// - **A bare name** (the default) is discovered: PATH first, then the known
///   install locations, via `kicad_install::find_cli`. This is the #460 fix.
/// - **An explicit path** is the user's decision and passes through untouched.
///   If it does not exist the spawn fails on *that* path, so a typo is
///   reported rather than quietly replaced by a different KiCad — running a
///   binary the user did not name and reporting its results as theirs is the
///   request-versus-result defect this project keeps finding elsewhere.
pub(crate) fn resolve_cli_executable(configured: &str) -> std::path::PathBuf {
    let configured = configured.trim();
    let path = std::path::PathBuf::from(configured);
    if configured.is_empty() || path.components().count() > 1 {
        return path;
    }
    match crate::kicad_install::find_cli(configured) {
        Some(found) => {
            if found.as_os_str() != configured {
                info!("kicad-cli resolved to {}", found.display());
            }
            found
        }
        None => path,
    }
}

/// What a kicad-cli run wrote. `stderr` is where KiCad states what it could
/// not do while still exiting 0 — the parity test's "Failed to fetch schematic
/// netlist" is one such statement — so a caller that must not mistake a silent
/// skip for a clean result reads it.
struct CliOutput {
    stdout: String,
    stderr: String,
}

/// Run a kicad-cli command with arguments and capture stdout.
async fn run_cli(cli: &str, args: &[&str], timeout_dur: Duration) -> Result<String> {
    Ok(run_cli_captured(cli, args, timeout_dur).await?.stdout)
}

/// [`run_cli`], keeping stderr as well.
async fn run_cli_captured(cli: &str, args: &[&str], timeout_dur: Duration) -> Result<CliOutput> {
    run_cli_owned(cli, args, timeout_dur, false).await
}

/// `path` as a kicad-cli argument. kicad-cli takes its arguments as text, so
/// a path that is not valid UTF-8 is an error naming it rather than a panic
/// or an empty argument (an empty `--output` would make kicad-cli write into
/// the server's current folder).
fn cli_arg(path: &Path) -> Result<&str> {
    path.to_str().with_context(|| {
        format!(
            "the path {} is not valid UTF-8, which kicad-cli's arguments require",
            path.display()
        )
    })
}

/// How one kicad-cli call is run: its time limit, and whether it works on a
/// private copy or on the user's own files. Either way it is killed past the
/// limit (see [`run_cli_owned`]); on the user's files the timeout error also
/// says what the kill can leave there.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct CliRun {
    timeout: Duration,
    on_private_copy: bool,
}

impl CliRun {
    /// On the user's own files.
    pub(crate) const ON_PROJECT: Self = Self {
        timeout: LONG_TIMEOUT,
        on_private_copy: false,
    };
    /// On a copy nothing of the user's depends on.
    pub(crate) const ON_PRIVATE_COPY: Self = Self {
        timeout: LONG_TIMEOUT,
        on_private_copy: true,
    };
}

impl CliRun {
    /// The time limit. A test can shorten it for the calls inside
    /// [`test_support::with_cli_limit`], so the public functions are tested
    /// with the run they choose themselves.
    fn limit(self) -> Duration {
        #[cfg(test)]
        if let Ok(limit) = test_support::CLI_LIMIT.try_with(|limit| *limit) {
            return limit;
        }
        self.timeout
    }
}

/// How long a killed kicad-cli is waited for before the call returns.
const KILL_WAIT: Duration = Duration::from_secs(5);

/// A kicad-cli that did not finish within `limit`. A caller can tell it from
/// a kicad-cli that ran and failed with `downcast_ref`.
#[derive(Debug)]
pub(crate) struct CliTimedOut {
    pub limit: Duration,
    pub process: TimedOutProcess,
    /// Whether it worked on the user's own files rather than a private copy.
    pub on_project: bool,
}

/// What became of a kicad-cli that ran past its limit.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum TimedOutProcess {
    /// Killed and seen to exit.
    Stopped,
    /// Sent a kill signal, but not seen to exit within [`KILL_WAIT`].
    KillUnconfirmed,
}

impl std::fmt::Display for CliTimedOut {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let limit = self.limit.as_secs_f64();
        match self.process {
            TimedOutProcess::Stopped => write!(
                f,
                "kicad-cli did not finish within {limit} s and was stopped"
            )?,
            TimedOutProcess::KillUnconfirmed => write!(
                f,
                "kicad-cli did not finish within {limit} s; it was sent a kill signal but had \
                 not exited {} s later, so it may still be running",
                KILL_WAIT.as_secs()
            )?,
        }
        if self.on_project {
            // Measured on kicad-cli 10.0.7: the lock holds only the user and
            // host name; a later kicad-cli ignores it; KiCad opens the project
            // without asking, or, with another KiCad instance running, asks
            // once ("Open Anyway"). It is not removed here: KiCad may have
            // written a lock with the same contents during the run.
            write!(
                f,
                ". Files it was writing may be incomplete. Its lock file \
                 (~<project>.kicad_pro.lck beside the project) may remain; KiCad may then ask \
                 before opening the project, and the file can be deleted when no KiCad has the \
                 project open"
            )?;
        }
        Ok(())
    }
}

impl std::error::Error for CliTimedOut {}

/// Run kicad-cli, and kill it (on Unix, its whole process group) and wait for
/// it if it runs past `timeout_dur`.
///
/// Calls on the user's own files are killed too (decided 2026-11-21 in
/// review 3, with an independent second opinion in agreement; see
/// docs/development/2026-11-21-00-Snapshot_exports_and_UTF8_paths.md). They
/// used to be left running, because a killed kicad-cli leaves the project's
/// lock file behind. That did not hold: dropping the call closed kicad-cli's
/// output pipes, so one still printing progress died at its next line anyway,
/// and one that never exited held the same lock with no limit and no report.
/// `on_private_copy` only changes what the timeout error says.
async fn run_cli_owned(
    cli: &str,
    args: &[&str],
    timeout_dur: Duration,
    on_private_copy: bool,
) -> Result<CliOutput> {
    info!("[BETA] kicad-cli {} {}", cli, args.join(" "));

    let exe = resolve_cli_executable(cli);
    let mut cmd = Command::new(&exe);
    // Stdin is the MCP pipe in stdio mode; a child must not hold it.
    cmd.args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        // A cancelled call kills it too.
        .kill_on_drop(true);
    // A killed process's own children are not killed with it: a configured
    // `kicad_cli` that is a wrapper script starting kicad-cli as a child would
    // leave kicad-cli running. In its own process group, the whole group is
    // killed on timeout.
    #[cfg(unix)]
    cmd.process_group(0);

    #[cfg(test)]
    let mut child = test_support::spawn_cli(&mut cmd)
        .with_context(|| format!("Failed to spawn kicad-cli: {}", cli))?;
    #[cfg(not(test))]
    let mut child = cmd
        .spawn()
        .with_context(|| format!("Failed to spawn kicad-cli: {}", cli))?;

    // Read the pipes here rather than through `wait_with_output`, which takes
    // the child: on timeout it must be killed and waited for before the caller
    // removes a private copy. On Windows a process still running in that
    // folder makes the removal fail, and `TempDir` ignores the failure. The
    // wait has its own limit, so a kicad-cli that cannot be ended is reported
    // rather than holding the call.
    // A cancelled call drops this future. `kill_on_drop` then kills only the
    // started process; this guard kills its whole process group as well.
    #[cfg(unix)]
    let mut group = GroupKillOnDrop(child.id().and_then(|pid| i32::try_from(pid).ok()));
    let mut stdout = child.stdout.take().context("kicad-cli has no stdout")?;
    let mut stderr = child.stderr.take().context("kicad-cli has no stderr")?;
    let finished = timeout(timeout_dur, async {
        use tokio::io::AsyncReadExt;
        let (mut out, mut err) = (Vec::new(), Vec::new());
        let (read_out, read_err) =
            tokio::join!(stdout.read_to_end(&mut out), stderr.read_to_end(&mut err));
        read_out?;
        read_err?;
        let status = child.wait().await?;
        Ok::<_, std::io::Error>(std::process::Output {
            status,
            stdout: out,
            stderr: err,
        })
    })
    .await;
    // From here the call is not cancelled; the arms below end the process
    // themselves, and a waited-for group's id may be reused.
    #[cfg(unix)]
    {
        if matches!(finished, Ok(Ok(_))) {
            group.0 = None;
        }
    }
    let output = match finished {
        Ok(Ok(output)) => output,
        Ok(Err(error)) => {
            // Reading its output failed: end it, as on a timeout.
            kill_and_wait(&mut child).await;
            return Err(error).context("kicad-cli process failed");
        }
        Err(_) => {
            let process = if kill_and_wait(&mut child).await {
                TimedOutProcess::Stopped
            } else {
                TimedOutProcess::KillUnconfirmed
            };
            return Err(CliTimedOut {
                limit: timeout_dur,
                process,
                on_project: !on_private_copy,
            }
            .into());
        }
    };

    if !output.stderr.is_empty() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        for line in stderr.lines() {
            if line.contains("Error") || line.contains("error") {
                warn!("[BETA] kicad-cli: {}", line);
            } else {
                debug!("[BETA] kicad-cli stderr: {}", line);
            }
        }
    }

    if !output.status.success() {
        anyhow::bail!(
            "kicad-cli exited with {}:\n{}",
            output.status.code().unwrap_or(-1),
            cli_failure_diagnostics(&output.stdout, &output.stderr)
        );
    }

    Ok(CliOutput {
        stdout: String::from_utf8_lossy(&output.stdout).to_string(),
        stderr: String::from_utf8_lossy(&output.stderr).to_string(),
    })
}

/// Kills the process group `.0` when dropped, unless cleared first. Only for
/// a group whose leader has not been waited for, so its id is not reused.
#[cfg(unix)]
struct GroupKillOnDrop(Option<i32>);

#[cfg(unix)]
impl Drop for GroupKillOnDrop {
    fn drop(&mut self) {
        if let Some(pid) = self.0 {
            // SAFETY: `kill` has no memory effects; a negative pid names the
            // process group the child leads (`process_group(0)` at spawn).
            unsafe {
                libc::kill(-pid, libc::SIGKILL);
            }
        }
    }
}

/// Kill `child` (on Unix, its whole process group; see [`run_cli_owned`]) and
/// wait up to [`KILL_WAIT`] for it to exit. Returns whether it exited.
async fn kill_and_wait(child: &mut tokio::process::Child) -> bool {
    #[cfg(unix)]
    if let Some(pid) = child.id().and_then(|pid| i32::try_from(pid).ok()) {
        // SAFETY: `kill` has no memory effects; a negative pid names the
        // process group the child leads (`process_group(0)` at spawn).
        unsafe {
            libc::kill(-pid, libc::SIGKILL);
        }
    }
    matches!(timeout(KILL_WAIT, child.kill()).await, Ok(Ok(())))
}

/// An export command returning success is necessary but not sufficient: KiCad
/// can exit successfully without creating the path a caller asked for. Every
/// path Konnect reports as an artifact passes this check first (#252).
async fn verify_nonempty_file(path: &Path, artifact: &str) -> Result<u64> {
    let metadata = tokio::fs::metadata(path).await.with_context(|| {
        format!(
            "{artifact} export reported success but did not create {}",
            path.display()
        )
    })?;
    if !metadata.is_file() {
        anyhow::bail!(
            "{artifact} export reported success but {} is not a file",
            path.display()
        );
    }
    if metadata.len() == 0 {
        anyhow::bail!(
            "{artifact} export reported success but created an empty file at {}",
            path.display()
        );
    }
    Ok(metadata.len())
}

fn export_staging_dir(destination: &Path) -> Result<tempfile::TempDir> {
    let parent = destination
        .parent()
        .filter(|path| !path.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    std::fs::create_dir_all(parent)?;
    tempfile::Builder::new()
        .prefix(".konnect-export-")
        .tempdir_in(parent)
        .context("failed to create an export staging directory")
}

/// Publish a verified artifact without letting a stale destination stand in
/// for output from the current command. The staging directory is a sibling of
/// the destination, so every rename remains on the same filesystem.
async fn publish_verified_file(staged: &Path, destination: &Path, artifact: &str) -> Result<u64> {
    let size = verify_nonempty_file(staged, artifact).await?;
    if let Some(parent) = destination.parent() {
        tokio::fs::create_dir_all(parent).await?;
    }

    if !destination.exists() {
        tokio::fs::rename(staged, destination).await?;
        return Ok(size);
    }

    let file_name = destination
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("artifact");
    let backup = staged.with_file_name(format!(".konnect-previous-{file_name}"));
    tokio::fs::rename(destination, &backup)
        .await
        .with_context(|| {
            format!(
                "cannot preserve the previous artifact at {} before publishing",
                destination.display()
            )
        })?;
    if let Err(install_error) = tokio::fs::rename(staged, destination).await {
        if let Err(restore_error) = tokio::fs::rename(&backup, destination).await {
            anyhow::bail!(
                "failed to publish {} ({install_error}) and restore its previous contents ({restore_error})",
                destination.display()
            );
        }
        return Err(install_error).with_context(|| {
            format!(
                "failed to publish verified artifact {}",
                destination.display()
            )
        });
    }
    tokio::fs::remove_file(backup).await?;
    Ok(size)
}

/// Publish generated bytes through the same verified, replacement-safe boundary
/// used by kicad-cli exports. Vendor adapters use this after structurally
/// translating a native KiCad artifact in memory.
pub(crate) async fn publish_verified_bytes(
    output: &Path,
    bytes: &[u8],
    artifact: &str,
) -> Result<()> {
    let staging = export_staging_dir(output)?;
    let staged = staging
        .path()
        .join(output.file_name().context("output has no file name")?);
    tokio::fs::write(&staged, bytes).await?;
    publish_verified_file(&staged, output, artifact).await?;
    Ok(())
}

async fn publish_verified_files(
    staged_files: &[PathBuf],
    output_dir: &Path,
    artifact: &str,
) -> Result<Vec<PathBuf>> {
    for staged in staged_files {
        verify_nonempty_file(staged, artifact).await?;
    }

    let mut published = Vec::with_capacity(staged_files.len());
    for staged in staged_files {
        let file_name = staged
            .file_name()
            .context("export produced a path without a file name")?;
        let destination = output_dir.join(file_name);
        publish_verified_file(staged, &destination, artifact).await?;
        published.push(destination);
    }
    Ok(published)
}

#[cfg(test)]
pub(crate) mod test_support {
    use super::*;

    // Linux returns ETXTBSY (errno 26) when a parallel test forks while a
    // freshly written fake CLI still has a writer inherited across the fork.
    // Production never executes a file it just created, so keep this bounded
    // mitigation inside test support rather than hiding real kicad-cli errors.
    const ETXTBSY_RAW_OS_ERROR: i32 = 26;
    const TEST_CLI_SPAWN_ATTEMPTS: usize = 5;
    const TEST_CLI_SPAWN_RETRY_DELAY: Duration = Duration::from_millis(10);

    fn spawn_with_executable_busy_retry<T>(
        mut spawn: impl FnMut() -> std::io::Result<T>,
        mut pause: impl FnMut(Duration),
    ) -> std::io::Result<T> {
        for attempt in 1..=TEST_CLI_SPAWN_ATTEMPTS {
            match spawn() {
                Err(error)
                    if error.raw_os_error() == Some(ETXTBSY_RAW_OS_ERROR)
                        && attempt < TEST_CLI_SPAWN_ATTEMPTS =>
                {
                    pause(TEST_CLI_SPAWN_RETRY_DELAY);
                }
                result => return result,
            }
        }
        unreachable!("the final spawn attempt always returns")
    }

    pub(crate) fn spawn_cli(cmd: &mut Command) -> std::io::Result<tokio::process::Child> {
        spawn_with_executable_busy_retry(|| cmd.spawn(), std::thread::sleep)
    }

    pub(crate) fn write_script(
        dir: &Path,
        stem: &str,
        unix_body: &str,
        windows_body: &str,
    ) -> PathBuf {
        #[cfg(windows)]
        let path = dir.join(format!("{stem}.cmd"));
        #[cfg(not(windows))]
        let path = dir.join(stem);

        #[cfg(windows)]
        {
            let _ = unix_body;
            std::fs::write(&path, windows_body).unwrap();
        }
        #[cfg(not(windows))]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = windows_body;
            std::fs::write(&path, unix_body).unwrap();
            let mut permissions = std::fs::metadata(&path).unwrap().permissions();
            permissions.set_mode(0o755);
            std::fs::set_permissions(&path, permissions).unwrap();
        }
        path
    }

    pub(crate) fn noop_cli(dir: &Path) -> PathBuf {
        write_script(
            dir,
            "fake-kicad-cli",
            "#!/bin/sh\nexit 0\n",
            "@exit /b 0\r\n",
        )
    }

    pub(crate) fn schematic_only_cli(dir: &Path) -> PathBuf {
        write_script(
            dir,
            "fake-kicad-cli",
            "#!/bin/sh\nif [ \"$1\" = \"sch\" ]; then\n  while [ \"$#\" -gt 0 ]; do\n    if [ \"$1\" = \"--output\" ]; then\n      shift\n      printf '%s' 'PDF-test' > \"$1\"\n      break\n    fi\n    shift\n  done\nfi\nexit 0\n",
            "@echo off\r\nif not \"%1\"==\"sch\" exit /b 0\r\n:loop\r\nif \"%1\"==\"\" goto done\r\nif not \"%1\"==\"--output\" goto next\r\nshift\r\necho PDF-test>\"%1\"\r\ngoto done\r\n:next\r\nshift\r\ngoto loop\r\n:done\r\nexit /b 0\r\n",
        )
    }

    /// A cancelled call (its future dropped, as the HTTP transport does when
    /// a client disconnects) kills the wrapper's child too, not only the
    /// started process.
    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn a_cancelled_call_kills_the_children_of_a_wrapper() {
        let dir = tempfile::tempdir().unwrap();
        let pid_file = dir.path().join("pid");
        let cli = write_script(
            dir.path(),
            "wrapper-kicad-cli",
            &format!(
                "#!/bin/sh\nsleep 30 &\necho $! > \"{}\"\nwait\n",
                pid_file.display()
            ),
            "",
        );
        let call = run_cli_owned(cli.to_str().unwrap(), &[], Duration::from_secs(60), true);
        assert!(tokio::time::timeout(Duration::from_secs(2), call)
            .await
            .is_err());
        let pid = std::fs::read_to_string(&pid_file).unwrap();
        let gone = || process_is_gone(pid.trim());
        for _ in 0..50 {
            if gone() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        assert!(
            gone(),
            "the wrapper's child (pid {}) still runs",
            pid.trim()
        );
    }

    /// On the user's project, a kicad-cli that outlives its timeout is killed
    /// too, and the error says what the kill can leave in the project. It
    /// used to be left running; see [`run_cli_owned`] for why that changed.
    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn a_timed_out_kicad_cli_on_a_live_project_is_killed_and_reported() {
        let dir = tempfile::tempdir().unwrap();
        let pid_file = dir.path().join("pid");
        let cli = write_script(
            dir.path(),
            "fake-kicad-cli",
            &format!(
                "#!/bin/sh\necho $$ > \"{}\"\nexec sleep 30\n",
                pid_file.display()
            ),
            "@exit /b 0\r\n",
        );
        let Err(error) = run_cli_captured(cli.to_str().unwrap(), &[], Duration::from_secs(2)).await
        else {
            panic!("the fake kicad-cli sleeps past the timeout");
        };
        let timed_out = error.downcast_ref::<CliTimedOut>().expect("a timeout");
        assert_eq!(timed_out.process, TimedOutProcess::Stopped);
        assert!(timed_out.on_project);
        let message = error.to_string();
        assert!(message.contains("kicad_pro.lck"), "{message}");
        assert!(message.contains("may be incomplete"), "{message}");
        let pid = std::fs::read_to_string(&pid_file).unwrap();
        assert!(
            !Path::new(&format!("/proc/{}", pid.trim())).exists(),
            "kicad-cli (pid {}) still exists",
            pid.trim()
        );
    }

    /// On a private copy, a kicad-cli that outlives its timeout must be
    /// killed, not left running while the caller deletes the copy.
    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn a_timed_out_kicad_cli_is_killed() {
        let dir = tempfile::tempdir().unwrap();
        let pid_file = dir.path().join("pid");
        let cli = write_script(
            dir.path(),
            "fake-kicad-cli",
            &format!(
                "#!/bin/sh\necho $$ > \"{}\"\nexec sleep 30\n",
                pid_file.display()
            ),
            "@exit /b 0\r\n",
        );
        let result = run_cli_owned(cli.to_str().unwrap(), &[], Duration::from_secs(2), true).await;
        let Err(error) = result else {
            panic!("the fake kicad-cli sleeps past the timeout");
        };
        assert!(error.downcast_ref::<CliTimedOut>().is_some(), "{error:#}");
        // Waited for before returning, so the caller can remove its copy at
        // once: the process has already been reaped.
        let pid = std::fs::read_to_string(&pid_file).unwrap();
        assert!(
            !std::path::Path::new(&format!("/proc/{}", pid.trim())).exists(),
            "kicad-cli (pid {}) still exists when the call returns",
            pid.trim()
        );
    }

    tokio::task_local! {
        /// See [`CliRun::limit`].
        pub(super) static CLI_LIMIT: Duration;
    }

    /// Run `call` with the limit of every kicad-cli call inside it that takes a
    /// [`CliRun`] set to `limit`. Calls with a fixed limit ignore it.
    pub(crate) async fn with_cli_limit<T>(
        limit: Duration,
        call: impl std::future::Future<Output = T>,
    ) -> T {
        CLI_LIMIT.scope(limit, call).await
    }

    /// Whether process `pid` has ended: its `/proc` entry is gone, or no
    /// longer readable (seen while a killed process is torn down; the folder
    /// can outlast its `stat` file by more than a second under load), or it
    /// is a zombie or dead.
    #[cfg(target_os = "linux")]
    fn process_is_gone(pid: &str) -> bool {
        match std::fs::read_to_string(format!("/proc/{pid}/stat")) {
            Err(_) => true,
            Ok(stat) => matches!(
                stat.rsplit(')')
                    .next()
                    .and_then(|rest| rest.split_whitespace().next()),
                Some("Z" | "X")
            ),
        }
    }

    /// A fake `kicad-cli pcb drc` that behaves as the real one does with a
    /// board that has one unrouted connection: it reports that item unless
    /// the `<stem>.kicad_pro` beside the board it is given sets the
    /// unconnected-items check to "ignore" (with any spacing), and then
    /// reports none. With no project file beside the board it fails, so a
    /// second run whose copy lacks one cannot pass for a counted one. Before it
    /// exits it runs `after` (shell), for a test to change files.
    pub(crate) fn severity_aware_drc_cli(dir: &Path, after: &str) -> PathBuf {
        write_script(
            dir,
            "fake-kicad-cli",
            &format!(
                "#!/bin/sh\nall=\"$*\"\nout=''\nboard=''\nwhile [ \"$#\" -gt 0 ]; do\n  \
                 if [ \"$1\" = \"--output\" ]; then shift; out=\"$1\"; else board=\"$1\"; fi\n  \
                 shift\ndone\n\
                 pro=\"${{board%.kicad_pcb}}.kicad_pro\"\n\
                 test -f \"$pro\" || exit 7\n\
                 if grep -Eq 'unconnected_items\" *: *\"ignore' \"$pro\"; \
                 then items=''; else \
                 items='{{\"type\":\"unconnected_items\",\"severity\":\"error\",\"description\":\"Missing connection between items\",\"items\":[]}}'; fi\n\
                 printf '{{\"violations\":[],\"unconnected_items\":[%s],\"schematic_parity\":[]}}' \"$items\" > \"$out\"\n\
                 {after}\nexit 0\n"
            ),
            "",
        )
    }

    /// A fake kicad-cli that records its process id in `pid_file` and sleeps.
    #[cfg(target_os = "linux")]
    fn sleeping_cli(dir: &Path, pid_file: &Path) -> String {
        write_script(
            dir,
            "fake-kicad-cli",
            &format!(
                "#!/bin/sh\necho $$ > \"{}\"\nexec sleep 30\n",
                pid_file.display()
            ),
            "",
        )
        .to_str()
        .unwrap()
        .to_string()
    }

    /// The three exports the manufacturing package runs on its JLCPCB
    /// snapshot, called as the package calls them, kill kicad-cli past the
    /// limit and wait for it, so the call returns with no kicad-cli still
    /// working in the staging folders it is about to remove.
    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn exports_on_a_private_copy_kill_a_timed_out_kicad_cli() {
        let dir = tempfile::tempdir().unwrap();
        let pid_file = dir.path().join("pid");
        let cli = sleeping_cli(dir.path(), &pid_file);
        let board = dir.path().join("board.kicad_pcb");
        std::fs::write(&board, "(kicad_pcb)").unwrap();
        let check = |name: &str, result: Result<()>| {
            let Err(error) = result else {
                panic!("{name}: the fake kicad-cli sleeps past the limit");
            };
            assert!(
                error.downcast_ref::<CliTimedOut>().is_some(),
                "{name}: {error:#}"
            );
            let pid = std::fs::read_to_string(&pid_file).unwrap();
            assert!(
                !Path::new(&format!("/proc/{}", pid.trim())).exists(),
                "{name}: kicad-cli (pid {}) still exists",
                pid.trim()
            );
            std::fs::remove_file(&pid_file).unwrap();
        };
        let out = dir.path().join("out");
        std::fs::create_dir(&out).unwrap();
        // Long enough that the fake has written its pid on a loaded machine.
        let limit = Duration::from_secs(2);
        let run = CliRun::ON_PRIVATE_COPY;
        let result = with_cli_limit(
            limit,
            export_gerber_with(&cli, &board, &out, &["F.Cu"], run),
        )
        .await;
        check("gerber", result.map(|_| ()));
        let result = with_cli_limit(limit, export_drill_with(&cli, &board, &out, run)).await;
        check("drill", result.map(|_| ()));
        let result = with_cli_limit(
            limit,
            export_position_file_excluding_dnp_on_private_copy(
                &cli,
                &board,
                &out.join("pos.csv"),
                "csv",
                "mm",
                "both",
            ),
        )
        .await;
        check("positions", result);
    }

    /// A configured `kicad_cli` that is a wrapper script starting kicad-cli as
    /// a child, not replacing itself with it: the kill reaches the child too,
    /// so no kicad-cli keeps writing into the copy the caller then removes.
    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn a_kill_on_timeout_reaches_the_children_of_a_wrapper() {
        let dir = tempfile::tempdir().unwrap();
        let pid_file = dir.path().join("pid");
        let cli = write_script(
            dir.path(),
            "wrapper-kicad-cli",
            &format!(
                "#!/bin/sh
sleep 30 &
echo $! > \"{}\"
wait
",
                pid_file.display()
            ),
            "",
        );
        let result = run_cli_owned(cli.to_str().unwrap(), &[], Duration::from_secs(2), true).await;
        let Err(error) = result else {
            panic!("the wrapper waits past the limit");
        };
        let timed_out = error.downcast_ref::<CliTimedOut>().expect("a timeout");
        assert_eq!(timed_out.process, TimedOutProcess::Stopped, "{error:#}");
        let pid = std::fs::read_to_string(&pid_file).unwrap();
        // Reaped by init once killed; give it a moment.
        let gone = || process_is_gone(pid.trim());
        for _ in 0..50 {
            if gone() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        assert!(
            gone(),
            "the wrapper's child (pid {}) still runs",
            pid.trim()
        );
    }

    /// A kicad-cli still printing progress when the limit passes is stopped
    /// at once, not left to die at its next line of output. Before, the call
    /// on the user's files dropped the pipes, and such a process died of
    /// SIGPIPE at an unchosen moment while the error said it was left running
    /// (measured on kicad-cli 10.0.7 in review 3).
    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn a_kicad_cli_still_writing_output_is_stopped_and_reported() {
        let dir = tempfile::tempdir().unwrap();
        let pid_file = dir.path().join("pid");
        let cli = write_script(
            dir.path(),
            "talking-kicad-cli",
            &format!(
                "#!/bin/sh\necho $$ > \"{}\"\nwhile true; do echo Plotted; sleep 0.2; done\n",
                pid_file.display()
            ),
            "",
        );
        let board = dir.path().join("board.kicad_pcb");
        std::fs::write(&board, "(kicad_pcb)").unwrap();
        let out = dir.path().join("out");
        std::fs::create_dir(&out).unwrap();
        let result = with_cli_limit(
            Duration::from_secs(2),
            export_gerber_with(
                cli.to_str().unwrap(),
                &board,
                &out,
                &["F.Cu"],
                CliRun::ON_PROJECT,
            ),
        )
        .await;
        let Err(error) = result else {
            panic!("the fake never finishes");
        };
        let timed_out = error.downcast_ref::<CliTimedOut>().expect("a timeout");
        assert_eq!(timed_out.process, TimedOutProcess::Stopped);
        assert!(timed_out.on_project, "{error:#}");
        let pid = std::fs::read_to_string(&pid_file).unwrap();
        assert!(
            !Path::new(&format!("/proc/{}", pid.trim())).exists(),
            "kicad-cli (pid {}) still exists",
            pid.trim()
        );
    }

    const IGNORE: &str =
        r#"{"board":{"design_settings":{"rule_severities":{"unconnected_items":"ignore"}}}}"#;
    const ERROR: &str =
        r#"{"board":{"design_settings":{"rule_severities":{"unconnected_items":"error"}}}}"#;

    /// kicad-cli 10.0.8 skips a byte-order mark and allows `//` comments
    /// (measured in review 2) and `/* */` comments (review 3), so the same
    /// file must read as "ignore" here.
    #[tokio::test]
    async fn a_project_file_is_read_as_kicad_cli_reads_it() {
        let dir = tempfile::tempdir().unwrap();
        let project = dir.path().join("b.kicad_pro");
        assert_eq!(
            unconnected_severity(&project).await,
            UnconnectedSeverity::Absent
        );
        for text in [
            format!("\u{feff}{IGNORE}"),
            format!("// written by a script\n{IGNORE}\n// end"),
            IGNORE.replace("\"ignore\"", "\"ignore\" // switched off\n"),
            format!("/* written by a script */ {IGNORE}"),
        ] {
            std::fs::write(&project, &text).unwrap();
            assert_eq!(
                unconnected_severity(&project).await,
                UnconnectedSeverity::Ignore,
                "{text}"
            );
        }
        // A `//` inside a string is not a comment.
        std::fs::write(
            &project,
            r#"{"meta":{"url":"http://x"},"board":{"design_settings":{"rule_severities":{"unconnected_items":"ignore"}}}}"#,
        )
        .unwrap();
        assert_eq!(
            unconnected_severity(&project).await,
            UnconnectedSeverity::Ignore
        );
        std::fs::write(&project, ERROR).unwrap();
        assert_eq!(
            unconnected_severity(&project).await,
            UnconnectedSeverity::Reported
        );
        std::fs::write(&project, "{ truncated").unwrap();
        assert!(matches!(
            unconnected_severity(&project).await,
            UnconnectedSeverity::Unreadable(_)
        ));
    }

    /// A project file that is not a regular file is not read: a FIFO would
    /// block the call, and a link to a device would fill memory.
    #[cfg(unix)]
    #[tokio::test]
    async fn a_project_file_that_is_a_device_is_not_read() {
        let dir = tempfile::tempdir().unwrap();
        let project = dir.path().join("b.kicad_pro");
        std::os::unix::fs::symlink("/dev/zero", &project).unwrap();
        let started = std::time::Instant::now();
        assert!(matches!(
            unconnected_severity(&project).await,
            UnconnectedSeverity::Unreadable(_)
        ));
        assert!(started.elapsed() < Duration::from_secs(1));
    }

    /// The project says "ignore" when kicad-cli starts and "error" when it ends,
    /// as if the user saved Board Setup during the run. kicad-cli applied
    /// "ignore" and reported none, so the count comes from the second run
    /// with the check at "error", shown as waived. A count straight from the
    /// first run would be right only if neither read said "ignore" (the
    /// control).
    #[cfg(unix)]
    #[tokio::test]
    async fn a_severity_changed_during_the_run_still_gets_the_real_count() {
        let dir = tempfile::tempdir().unwrap();
        let board = dir.path().join("b.kicad_pcb");
        std::fs::write(&board, "(kicad_pcb)").unwrap();
        let project = board.with_extension("kicad_pro");
        std::fs::write(&project, IGNORE).unwrap();
        let error_file = dir.path().join("error.json");
        std::fs::write(&error_file, ERROR).unwrap();
        let cli = severity_aware_drc_cli(
            dir.path(),
            &format!("cp \"{}\" \"{}\"", error_file.display(), project.display()),
        );
        let report = run_drc(cli.to_str().unwrap(), &board, false).await.unwrap();
        let items = report.unconnected_items.as_ref().expect("a count");
        assert_eq!(items.len(), 1, "{report:?}");
        assert_eq!(items[0].severity, "warning");
        assert!(report.unconnected_items_waiver.is_some(), "{report:?}");
        assert!(report.unconnected_items_diagnostic.is_none());
        // Control: "error" before and after gives the first run's count.
        let report = run_drc(cli.to_str().unwrap(), &board, false).await.unwrap();
        let items = report.unconnected_items.as_ref().expect("a count");
        assert_eq!(items[0].severity, "error");
        assert!(report.unconnected_items_waiver.is_none());
    }

    /// The second run gets the caller's refill flag, and the board's custom
    /// rules file beside its copy: with zones refilled, a zone-connection
    /// rule changes what the refill connects (measured in review 1).
    #[cfg(unix)]
    #[tokio::test]
    async fn the_second_run_gets_the_refill_flag_and_the_rules_file() {
        let dir = tempfile::tempdir().unwrap();
        let board = dir.path().join("b.kicad_pcb");
        std::fs::write(&board, "(kicad_pcb)").unwrap();
        std::fs::write(board.with_extension("kicad_pro"), IGNORE).unwrap();
        std::fs::write(board.with_extension("kicad_dru"), "(version 1)").unwrap();
        let record = dir.path().join("second-run");
        let cli = severity_aware_drc_cli(
            dir.path(),
            &format!(
                "case \"$board\" in */copperpour-drc-*) \
                 echo \"$all\" > \"{record}\"; \
                 test -f \"${{board%.kicad_pcb}}.kicad_dru\" && echo rules >> \"{record}\";; esac",
                record = record.display()
            ),
        );
        let report = run_drc(cli.to_str().unwrap(), &board, true).await.unwrap();
        assert!(report.unconnected_items_waiver.is_some(), "{report:?}");
        assert_eq!(report.unconnected_items.as_ref().map(Vec::len), Some(1));
        let seen = std::fs::read_to_string(&record).unwrap();
        assert!(seen.contains("--refill-zones"), "{seen}");
        assert!(seen.contains("rules"), "{seen}");
    }

    /// A project file replaced between reads by one of another shape gives
    /// an error from the second run, never a panic.
    #[tokio::test]
    async fn a_project_of_another_shape_fails_the_second_run_without_a_panic() {
        let dir = tempfile::tempdir().unwrap();
        let board = dir.path().join("b.kicad_pcb");
        std::fs::write(&board, "(kicad_pcb)").unwrap();
        let project = board.with_extension("kicad_pro");
        for text in [
            r#"{"board":"x"}"#,
            "[1]",
            r#"{"board":{"design_settings":[]}}"#,
        ] {
            std::fs::write(&project, text).unwrap();
            let error = forced_drc("unused", &board, &project, false)
                .await
                .unwrap_err();
            assert!(
                error.to_string().contains("rule_severities"),
                "{text}: {error:#}"
            );
        }
    }

    /// A FIFO in place of a file is refused at once, through the open
    /// handle: opening it would otherwise block until a writer appears.
    #[cfg(unix)]
    #[tokio::test]
    async fn a_fifo_is_refused_without_blocking() {
        let dir = tempfile::tempdir().unwrap();
        let fifo = dir.path().join("b.kicad_pro");
        let path = std::ffi::CString::new(fifo.to_str().unwrap()).unwrap();
        // SAFETY: a valid NUL-terminated path; mkfifo has no memory effects.
        assert_eq!(unsafe { libc::mkfifo(path.as_ptr(), 0o600) }, 0);
        let started = std::time::Instant::now();
        assert!(read_regular_file(&fifo, 1024).await.is_err());
        assert!(started.elapsed() < Duration::from_secs(1));
    }

    /// A rules file that exists but is not a regular file fails the second
    /// run, so the category stays unchecked: without the rules the count
    /// would not be the project's when zones are refilled.
    #[cfg(unix)]
    #[tokio::test]
    async fn a_rules_file_that_cannot_be_copied_leaves_the_category_unchecked() {
        let dir = tempfile::tempdir().unwrap();
        let board = dir.path().join("b.kicad_pcb");
        std::fs::write(&board, "(kicad_pcb)").unwrap();
        std::fs::write(board.with_extension("kicad_pro"), IGNORE).unwrap();
        std::fs::create_dir(board.with_extension("kicad_dru")).unwrap();
        let cli = severity_aware_drc_cli(dir.path(), "");
        let report = run_drc(cli.to_str().unwrap(), &board, false).await.unwrap();
        assert!(report.unconnected_items.is_none(), "{report:?}");
        assert!(report
            .unconnected_items_diagnostic
            .as_deref()
            .is_some_and(|text| text.contains("kicad_dru")));
    }

    /// The second run's other findings are compared with the first run's
    /// on each call: here the board gains a violation between the runs (the
    /// fake reports one only on the copy), so the copy did not see what the
    /// project saw and its count is not used. Using it would be right only
    /// when both runs agree, which every other second-run test covers.
    #[cfg(unix)]
    #[tokio::test]
    async fn a_second_run_that_saw_something_else_is_not_used() {
        let dir = tempfile::tempdir().unwrap();
        let board = dir.path().join("b.kicad_pcb");
        std::fs::write(&board, "(kicad_pcb)").unwrap();
        std::fs::write(board.with_extension("kicad_pro"), IGNORE).unwrap();
        let cli = severity_aware_drc_cli(
            dir.path(),
            r#"case "$board" in */copperpour-drc-*) sed -i 's/"violations":\[\]/"violations":[{"type":"clearance","severity":"error","description":"x","items":[]}]/' "$out";; esac"#,
        );
        let report = run_drc(cli.to_str().unwrap(), &board, false).await.unwrap();
        assert!(report.unconnected_items.is_none(), "{report:?}");
        assert!(report
            .unconnected_items_diagnostic
            .as_deref()
            .is_some_and(|text| text.contains("differ")));
    }

    /// At "ignore", excluded findings are taken from the first run, and the
    /// excluded unconnected items from the second run only, at the
    /// project's reporting severity. Here both runs report one excluded
    /// clearance error and one excluded unconnected item, as when kicad-cli
    /// applied "error" because the file was saved during the run: two
    /// excluded findings result, not three or four.
    #[cfg(unix)]
    #[tokio::test]
    async fn excluded_items_at_ignore_are_listed_once() {
        let dir = tempfile::tempdir().unwrap();
        let board = dir.path().join("b.kicad_pcb");
        std::fs::write(&board, "(kicad_pcb)").unwrap();
        std::fs::write(board.with_extension("kicad_pro"), IGNORE).unwrap();
        let cli = severity_aware_drc_cli(
            dir.path(),
            r#"printf '%s' '{"violations":[{"type":"clearance","severity":"error","description":"c","excluded":true,"comment":"ok","items":[]}],"unconnected_items":[{"type":"unconnected_items","severity":"error","description":"Missing connection between items","excluded":true,"comment":"","items":[]}],"schematic_parity":[]}' > "$out""#,
        );
        let report = run_drc(cli.to_str().unwrap(), &board, false).await.unwrap();
        assert_eq!(
            report.unconnected_items.as_ref().map(Vec::len),
            Some(0),
            "{report:?}"
        );
        let rules: Vec<(&str, &str)> = report
            .excluded
            .iter()
            .map(|item| (item.rule.as_str(), item.severity.as_str()))
            .collect();
        assert_eq!(
            rules,
            [("clearance", "error"), ("unconnected_items", "warning")]
        );
        let listed = &report.excluded_summary(20, None)["items"];
        assert!(listed[1]["comment"].is_null(), "{listed}");
        assert!(listed[0]["items"].is_array());
    }

    /// The two runs' comparison counts excluded violations too, so an edit
    /// between the runs that only adds an excluded finding is seen. Treating
    /// the reports as equal would be right only if the excluded findings
    /// matched as well.
    #[test]
    fn the_run_comparison_sees_excluded_violations() {
        let raw = |excluded: bool| {
            serde_json::json!({"violations": [{"type": "clearance", "severity": "error",
                "description": "c", "excluded": excluded, "items": []}]})
        };
        let open = parse_drc_report(&raw(false)).unwrap();
        let excluded = parse_drc_report(&raw(true)).unwrap();
        let none = parse_drc_report(&serde_json::json!({"violations": []})).unwrap();
        assert_ne!(comparable_findings(&excluded), comparable_findings(&none));
        assert_ne!(comparable_findings(&excluded), comparable_findings(&open));
    }

    /// The listing is bounded: every excluded finding is counted and grouped
    /// by rule and severity, and at most `limit` are listed, errors first, with the
    /// cut declared. Listing all would be right only while the response fits
    /// the client, which 489 entries (293 KB) did not in review 2.
    #[test]
    fn the_excluded_listing_is_bounded_and_counts_every_finding() {
        let finding = |rule: &str, severity: &str, comment: Option<&str>| DrcViolation {
            severity: severity.into(),
            description: String::new(),
            rule: rule.into(),
            pos: None,
            items: Vec::new(),
            exclusion_comment: comment.map(str::to_string),
            excluded_from: Some("violations"),
        };
        let mut report = parse_drc_report(&serde_json::json!({"violations": []})).unwrap();
        for n in 0..30 {
            report.excluded.push(finding(
                "courtyards_overlap",
                "error",
                Some(&format!("item {n}")),
            ));
        }
        for _ in 0..30 {
            report.excluded.push(finding("text_height", "error", None));
        }
        report
            .excluded
            .push(finding("via_dangling", "warning", Some("testpoint")));
        let summary = report.excluded_summary(5, Some("/tmp/report.json"));
        assert_eq!(summary["count"], 61);
        assert_eq!(summary["errors"], 60);
        assert_eq!(summary["shown"], 5);
        assert_eq!(summary["truncated"], true);
        // Every group is listed, errors first, and none is cut.
        let groups: Vec<_> = summary["groups"]
            .as_array()
            .unwrap()
            .iter()
            .map(|g| (g["rule"].as_str().unwrap(), g["count"].as_u64().unwrap()))
            .collect();
        assert_eq!(
            groups,
            [
                ("courtyards_overlap", 30),
                ("text_height", 30),
                ("via_dangling", 1)
            ]
        );
        assert_eq!(summary["groups"][0]["distinct_comments"], 30);
        assert_eq!(summary["groups"][1]["commented"], 0);
        // Each group gets a listed item before any gets two.
        let rules: Vec<_> = summary["items"]
            .as_array()
            .unwrap()
            .iter()
            .map(|i| i["rule"].as_str().unwrap())
            .collect();
        assert!(
            rules.contains(&"text_height") && rules.contains(&"via_dangling"),
            "{rules:?}"
        );
        assert!(summary["items"]
            .as_array()
            .unwrap()
            .iter()
            .any(|i| i["comment"].is_null()));
        assert_eq!(summary["full_report"], "/tmp/report.json");
    }

    /// The project changes from "error" to "ignore" during the run. The read
    /// after the run says "ignore", so the second run counts the items: if
    /// kicad-cli read the file after the save, it applied "ignore" and its
    /// empty list is not a checked zero. Here the fake read "error", but its
    /// report is replaced by an empty one, as if it had applied "ignore"; the
    /// read after the run says "ignore", so the second run supplies the
    /// count, as a waiver.
    #[cfg(unix)]
    #[tokio::test]
    async fn a_save_to_ignore_during_the_run_does_not_hide_items() {
        let dir = tempfile::tempdir().unwrap();
        let board = dir.path().join("b.kicad_pcb");
        std::fs::write(&board, "(kicad_pcb)").unwrap();
        let project = board.with_extension("kicad_pro");
        std::fs::write(&project, ERROR).unwrap();
        let ignore_file = dir.path().join("ignore.json");
        std::fs::write(&ignore_file, IGNORE).unwrap();
        // The fake reads the project, then the project file is changed, then it reports
        // as if it had read "ignore": the case the read after the run is for.
        let cli = severity_aware_drc_cli(
            dir.path(),
            &format!(
                "case \"$board\" in */copperpour-drc-*) ;; *) cp \"{}\" \"{}\"; \
                 printf '%s' '{{\"violations\":[],\"unconnected_items\":[],\"schematic_parity\":[]}}' > \"$out\";; esac",
                ignore_file.display(),
                project.display()
            ),
        );
        let report = run_drc(cli.to_str().unwrap(), &board, false).await.unwrap();
        assert_eq!(
            report.unconnected_items.as_ref().map(Vec::len),
            Some(1),
            "{report:?}"
        );
        assert!(report.unconnected_items_waiver.is_some());
    }

    /// When the project ignores the check and the second run fails, the
    /// category stays unchecked, never a zero: here the fake kicad-cli fails
    /// on the private copy. Leaving it unchecked would be wrong only with a
    /// count from that run, which the other second-run tests have.
    #[cfg(unix)]
    #[tokio::test]
    async fn a_failed_second_run_leaves_the_category_unchecked() {
        let dir = tempfile::tempdir().unwrap();
        let board = dir.path().join("b.kicad_pcb");
        std::fs::write(&board, "(kicad_pcb)").unwrap();
        std::fs::write(board.with_extension("kicad_pro"), IGNORE).unwrap();
        let cli = write_script(
            dir.path(),
            "fake-kicad-cli",
            "#!/bin/sh\nfor last; do :; done\ncase \"$last\" in */copperpour-drc-*) exit 1;; esac\n\
             while [ \"$#\" -gt 0 ]; do\n  if [ \"$1\" = \"--output\" ]; then\n    shift\n    \
             printf '%s' '{\"violations\":[],\"unconnected_items\":[],\"schematic_parity\":[]}' > \"$1\"\n  \
             fi\n  shift\ndone\nexit 0\n",
            "",
        );
        let report = run_drc(cli.to_str().unwrap(), &board, false).await.unwrap();
        assert!(report.unconnected_items.is_none(), "{report:?}");
        assert!(report
            .unconnected_items_diagnostic
            .as_deref()
            .is_some_and(|text| text.contains("second run")));
    }

    /// A list kicad-cli reported with items is kept whatever the project
    /// file says when it is read: the items are findings kicad-cli made.
    /// Discarding them would be wrong in every state; at "ignore" kicad-cli
    /// reports none, so items mean the file changed after kicad-cli read it.
    /// (A project file that cannot be parsed, with an empty list, is
    /// `an_unreadable_project_file_keeps_an_empty_count`.)
    #[cfg(unix)]
    #[tokio::test]
    async fn reported_unconnected_items_are_kept_whatever_the_file_says() {
        let dir = tempfile::tempdir().unwrap();
        let board = dir.path().join("b.kicad_pcb");
        std::fs::write(&board, "(kicad_pcb)").unwrap();
        let project = board.with_extension("kicad_pro");
        let item = r#"{"type":"unconnected_items","severity":"error","description":"Missing connection between items","items":[]}"#;
        let cli = write_script(
            dir.path(),
            "fake-kicad-cli",
            &format!(
                "#!/bin/sh\nwhile [ \"$#\" -gt 0 ]; do\n  if [ \"$1\" = \"--output\" ]; then\n    \
                 shift\n    printf '%s' '{{\"violations\":[],\"unconnected_items\":[{item}],\"schematic_parity\":[]}}' > \"$1\"\n  \
                 fi\n  shift\ndone\nexit 0\n"
            ),
            "",
        );
        std::fs::write(&project, IGNORE).unwrap();
        let report = run_drc(cli.to_str().unwrap(), &board, false).await.unwrap();
        assert_eq!(report.unconnected_items.map(|items| items.len()), Some(1));
        assert!(report.unconnected_items_diagnostic.is_none());
        std::fs::write(&project, "{ truncated").unwrap();
        let report = run_drc(cli.to_str().unwrap(), &board, false).await.unwrap();
        assert_eq!(report.unconnected_items.map(|items| items.len()), Some(1));
    }

    /// An empty list with a project file that cannot be parsed stays a count
    /// of 0: kicad-cli then used its default severities and ran the check
    /// (measured on kicad-cli 10.0.8 with a truncated file). Reporting it as
    /// unchecked would be right only if a read before or after the run said
    /// "ignore".
    #[cfg(unix)]
    #[tokio::test]
    async fn an_unreadable_project_file_keeps_an_empty_count() {
        let dir = tempfile::tempdir().unwrap();
        let board = dir.path().join("b.kicad_pcb");
        std::fs::write(&board, "(kicad_pcb)").unwrap();
        std::fs::write(board.with_extension("kicad_pro"), "{ truncated").unwrap();
        let cli = write_script(
            dir.path(),
            "fake-kicad-cli",
            "#!/bin/sh\nwhile [ \"$#\" -gt 0 ]; do\n  if [ \"$1\" = \"--output\" ]; then\n    \
             shift\n    printf '%s' '{\"violations\":[],\"unconnected_items\":[],\"schematic_parity\":[]}' > \"$1\"\n  \
             fi\n  shift\ndone\nexit 0\n",
            "",
        );
        let report = run_drc(cli.to_str().unwrap(), &board, false).await.unwrap();
        assert_eq!(report.unconnected_items.map(|items| items.len()), Some(0));
        assert!(report.unconnected_items_diagnostic.is_none());
    }

    /// The circuit issues readiness and the design review share: an ignored
    /// `tracks_crossing` (the only report of a track joining a track of
    /// another net, measured) or `clearance` (a clearance at distance 0 is a
    /// short) is named; an ignored tolerance check is not. Leaving
    /// `missing_courtyard` out is right because a missing courtyard does not
    /// change which copper is joined; it would be wrong for a check that
    /// reports copper of two nets touching.
    #[test]
    fn circuit_issues_name_checks_that_can_hide_a_short() {
        let mut report = parse_drc_report(&serde_json::json!({"violations": []})).unwrap();
        let ignore = |keys: &[&str]| {
            Some(
                keys.iter()
                    .map(|key| IgnoredCheck {
                        key: key.to_string(),
                        description: String::new(),
                    })
                    .collect(),
            )
        };
        report.ignored_checks = ignore(&["tracks_crossing", "clearance", "missing_courtyard"]);
        let issues = report.circuit_issues();
        assert_eq!(issues.len(), 1, "{issues:?}");
        assert!(
            issues[0].0.contains("clearance, tracks_crossing"),
            "{issues:?}"
        );
        assert!(!issues[0].0.contains("missing_courtyard"));
        report.ignored_checks = ignore(&["missing_courtyard"]);
        assert!(report.circuit_issues().is_empty());
        // An open clearance finding at warning is a tolerance, not named.
        report.violations.push(DrcViolation {
            severity: "warning".into(),
            description: String::new(),
            rule: "clearance".into(),
            pos: None,
            items: Vec::new(),
            exclusion_comment: None,
            excluded_from: None,
        });
        assert!(report.circuit_issues().is_empty());
        // A pin without a pad gets its own exit, not the net tie.
        report.violations[0].rule = "net_conflict".into();
        let issues = report.circuit_issues();
        assert!(
            issues[0].1.contains("pins and the footprint's pads agree"),
            "{issues:?}"
        );
        assert!(!issues[0].1.contains("net tie"), "{issues:?}");
    }

    /// kicad-cli's list of skipped checks is kept, so a zero in one of them
    /// is reported as not checked rather than read as clean.
    #[test]
    fn ignored_checks_are_kept_from_the_report() {
        let raw = serde_json::json!({
            "violations": [],
            "ignored_checks": [
                {"key": "missing_courtyard", "description": "Footprint has no courtyard defined"},
                {"key": "net_conflict", "description": "Net conflict"}
            ]
        });
        let report = parse_drc_report(&raw).unwrap();
        let keys: Vec<_> = report
            .ignored_checks
            .as_ref()
            .unwrap()
            .iter()
            .map(|check| check.key.as_str())
            .collect();
        assert_eq!(keys, ["missing_courtyard", "net_conflict"]);
        let without = parse_drc_report(&serde_json::json!({"violations": []})).unwrap();
        assert!(without.ignored_checks.is_none());
    }

    /// The fallback for a report without a list of skipped checks: KiCad's
    /// default ignores are added, and a non-string severity, which kicad-cli
    /// applies only in part, makes the list unknown rather than wrong.
    #[tokio::test]
    async fn the_project_file_fallback_matches_kicad_defaults_or_says_unknown() {
        let dir = tempfile::tempdir().unwrap();
        let project = dir.path().join("p.kicad_pro");
        let keys = |checks: Option<Vec<IgnoredCheck>>| {
            checks.map(|c| c.into_iter().map(|check| check.key).collect::<Vec<_>>())
        };
        assert_eq!(
            keys(project_ignored_checks(&project).await).map(|k| k.len()),
            Some(5)
        );
        std::fs::write(
            &project,
            r#"{"board":{"design_settings":{"rule_severities":{"missing_courtyard":"error","net_conflict":"ignore"}}}}"#,
        )
        .unwrap();
        let listed = keys(project_ignored_checks(&project).await).unwrap();
        assert!(listed.contains(&"net_conflict".to_string()));
        assert!(
            !listed.contains(&"missing_courtyard".to_string()),
            "{listed:?}"
        );
        assert_eq!(listed.len(), 5);
        std::fs::write(
            &project,
            r#"{"board":{"design_settings":{"rule_severities":{"shorting_items":null}}}}"#,
        )
        .unwrap();
        assert!(project_ignored_checks(&project).await.is_none());
        // A report list with a malformed entry is not trusted; repeats are merged.
        let raw = serde_json::json!({"violations": [], "ignored_checks": [{"description": "x"}]});
        assert!(parse_drc_report(&raw).unwrap().ignored_checks.is_none());
        let raw =
            serde_json::json!({"violations": [], "ignored_checks": [{"key": "a"}, {"key": "a"}]});
        assert_eq!(
            parse_drc_report(&raw)
                .unwrap()
                .ignored_checks
                .unwrap()
                .len(),
            1
        );
    }

    /// Excluded findings come marked `"excluded": true` with the user's
    /// comment (kicad-cli 10.0.8 with `--severity-exclusions`); they are kept
    /// out of every other list, so those counts are the open findings, and
    /// listed with their comment.
    #[test]
    fn excluded_findings_are_split_out_with_their_comment() {
        let raw = serde_json::json!({
            "violations": [
                {"type": "clearance", "severity": "error", "description": "open", "items": []},
                {"type": "clearance", "severity": "error", "description": "waived",
                 "excluded": true, "comment": "checked by hand", "items": []}
            ],
            "unconnected_items": [
                {"type": "unconnected_items", "severity": "error",
                 "description": "Missing connection between items", "items": []},
                {"type": "unconnected_items", "severity": "error",
                 "description": "Missing connection between items",
                 "excluded": true, "comment": "test pad", "items": []}
            ],
            "schematic_parity": []
        });
        let report = parse_drc_report(&raw).unwrap();
        assert_eq!(report.violations.len(), 1);
        assert_eq!(report.unconnected_items.as_ref().map(Vec::len), Some(1));
        assert_eq!(report.excluded.len(), 2);
        let comments: Vec<_> = report
            .excluded
            .iter()
            .map(|item| item.exclusion_comment.as_deref().unwrap())
            .collect();
        assert_eq!(comments, ["checked by hand", "test pad"]);
        // All three: with `--severity-exclusions` alone kicad-cli reports
        // only the excluded findings, so every board would look clean
        // (measured on 10.0.8 in review 1).
        let args = drc_args("o", false, "b");
        for flag in [
            "--severity-error",
            "--severity-warning",
            "--severity-exclusions",
        ] {
            assert!(args.contains(&flag), "{flag}");
        }
    }

    /// kicad-cli takes its arguments as text. A board path that is not
    /// valid UTF-8 is an error naming the path; it used to panic in
    /// `run_drc`, and other exports passed an empty argument instead.
    #[cfg(unix)]
    #[tokio::test]
    async fn a_path_that_is_not_utf8_is_an_error_not_a_panic() {
        use std::os::unix::ffi::OsStrExt;
        let dir = tempfile::tempdir().unwrap();
        let cli = noop_cli(dir.path());
        let cli = cli.to_str().unwrap();
        let board = dir
            .path()
            .join(std::ffi::OsStr::from_bytes(b"bo\xffard.kicad_pcb"));
        let error = run_drc(cli, &board, false).await.unwrap_err();
        assert!(error.to_string().contains("not valid UTF-8"), "{error:#}");
        // It names the board the caller gave, not the report path made from it.
        assert!(error.to_string().contains("ard.kicad_pcb"), "{error:#}");
        let out = dir.path().join("out");
        std::fs::create_dir(&out).unwrap();
        let error = export_drill(cli, &board, &out).await.unwrap_err();
        assert!(error.to_string().contains("not valid UTF-8"), "{error:#}");
    }

    #[test]
    fn fake_cli_spawn_retries_only_executable_busy_errors() {
        let mut attempts = 0;
        let mut pauses = Vec::new();
        let result = spawn_with_executable_busy_retry(
            || {
                attempts += 1;
                if attempts < 3 {
                    Err(std::io::Error::from_raw_os_error(26))
                } else {
                    Ok("spawned")
                }
            },
            |delay| pauses.push(delay),
        );

        assert_eq!(result.unwrap(), "spawned");
        assert_eq!(attempts, 3);
        assert_eq!(pauses.len(), 2);

        let mut other_attempts = 0;
        let other_error = spawn_with_executable_busy_retry(
            || -> std::io::Result<()> {
                other_attempts += 1;
                Err(std::io::Error::from_raw_os_error(2))
            },
            |_| panic!("non-ETXTBSY errors must not be retried"),
        )
        .unwrap_err();
        assert_eq!(other_error.raw_os_error(), Some(2));
        assert_eq!(other_attempts, 1);

        let mut busy_attempts = 0;
        let mut busy_pauses = 0;
        let busy_error = spawn_with_executable_busy_retry(
            || -> std::io::Result<()> {
                busy_attempts += 1;
                Err(std::io::Error::from_raw_os_error(ETXTBSY_RAW_OS_ERROR))
            },
            |_| busy_pauses += 1,
        )
        .unwrap_err();
        assert_eq!(busy_error.raw_os_error(), Some(ETXTBSY_RAW_OS_ERROR));
        assert_eq!(busy_attempts, TEST_CLI_SPAWN_ATTEMPTS);
        assert_eq!(busy_pauses, TEST_CLI_SPAWN_ATTEMPTS - 1);
    }

    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn fake_cli_spawn_survives_a_real_executable_busy_window() {
        let dir = tempfile::tempdir().unwrap();
        let cli = write_script(
            dir.path(),
            "temporarily-busy-kicad-cli",
            "#!/bin/sh\nprintf 'ready'\n",
            "",
        );
        let writer = std::fs::OpenOptions::new().write(true).open(&cli).unwrap();
        let release_writer = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(15));
            drop(writer);
        });

        let output = run_cli(cli.to_str().unwrap(), &[], Duration::from_secs(1))
            .await
            .expect("the fake CLI should start after the inherited writer closes");
        release_writer.join().unwrap();

        assert_eq!(output, "ready");
    }
}

// ─── ERC ─────────────────────────────────────────────────────────────────────

/// Ratio between KiCad's PCB and schematic internal-unit scales — 1e6 against
/// 1e4 IU/mm — which is exactly what the defective ERC JSON writer divided
/// every coordinate by.
const ERC_JSON_SCALE_CORRECTION: f64 = 100.0;

/// First KiCad release whose ERC JSON writer reports true coordinates.
const ERC_JSON_SCALE_FIXED_IN: (u64, u64, u64) = (10, 0, 7);

/// KiCad's development branches carry minor version 99 — 10.99.0 is the work
/// toward 11.0. Only the branch whose major matches the fixed release is
/// undatable: the fix reached master and the 10.0 branch on the same day, so a
/// 10.99 nightly may sit on either side of it. Every other development branch
/// is wholly before or wholly after, and its version orders like any other.
const KICAD_DEVELOPMENT_MINOR: u64 = 99;

/// Run ERC on a schematic and return parsed violations.
/// KiCAD 10: `sch erc --output <path> --format json <input>`
pub async fn run_erc(cli: &str, schematic: &Path) -> Result<ErcReport> {
    run_erc_with_temp_root(cli, schematic, None).await
}

async fn run_erc_with_temp_root(
    cli: &str,
    schematic: &Path,
    temp_root: Option<&Path>,
) -> Result<ErcReport> {
    let report_dir = match temp_root {
        Some(root) => tempfile::Builder::new()
            .prefix("konnect-erc-")
            .tempdir_in(root),
        None => tempfile::Builder::new().prefix("konnect-erc-").tempdir(),
    }
    .context("failed to create temporary ERC report directory")?;
    let out_path = report_dir.path().join("report.json");

    let operation = async {
        let args = [
            "sch",
            "erc",
            "--output",
            cli_arg(&out_path)?,
            "--format",
            "json",
            // kicad-cli defaults to millimetres, but the response states the
            // unit, so it is pinned here rather than inherited.
            "--units",
            "mm",
            cli_arg(schematic)?,
        ];
        run_cli(cli, &args, LONG_TIMEOUT).await?;

        let json_str = tokio::fs::read_to_string(&out_path)
            .await
            .context("ERC output file not found")?;
        let raw: serde_json::Value =
            serde_json::from_str(&json_str).context("kicad-cli's ERC report is not valid JSON")?;
        parse_erc_json(&raw)
    }
    .await;

    let cleanup = report_dir
        .close()
        .context("failed to clean up temporary ERC report directory");
    match (operation, cleanup) {
        (Ok(violations), Ok(())) => Ok(violations),
        (Err(error), Ok(())) => Err(error),
        (Ok(_), Err(cleanup_error)) => Err(cleanup_error),
        (Err(operation_error), Err(cleanup_error)) => Err(operation_error.context(format!(
            "also failed to clean up the temporary ERC report: {cleanup_error:#}"
        ))),
    }
}

/// Decide what the coordinates of a report written by `kicad_version` are
/// worth. A version that cannot be placed on either side of the upstream fix
/// yields `Withheld`: a coordinate that may be off by 100× cannot be told from
/// a true one by the caller, so none is offered.
fn classify_erc_coordinates(kicad_version: Option<&str>) -> ErcCoordinates {
    let (fixed_major, fixed_minor, fixed_patch) = ERC_JSON_SCALE_FIXED_IN;
    let fixed_in = format!("{fixed_major}.{fixed_minor}.{fixed_patch}");
    // Every withheld reason ends the same way, because the caller's next move
    // is the same whichever way the version defeated the check.
    let withheld = |cause: String| ErcCoordinates {
        status: ErcCoordinateStatus::Withheld,
        kicad_version: kicad_version.map(String::from),
        scale_applied: None,
        reason: format!(
            "{cause} Coordinates are in kicad_reported_x/kicad_reported_y, exactly as KiCad \
             wrote them, and may be {ERC_JSON_SCALE_CORRECTION}× too small."
        ),
    };

    let Some(version) = kicad_version else {
        return withheld(format!(
            "The ERC report names no kicad_version, so it cannot be placed against the \
             coordinate scaling defect KiCad fixed in {fixed_in} (kicad#25582)."
        ));
    };
    let Some((major, minor, patch)) = parse_kicad_version(version) else {
        return withheld(format!(
            "The ERC report's kicad_version '{version}' is not a major.minor.patch version, so \
             it cannot be placed against the coordinate scaling defect KiCad fixed in \
             {fixed_in} (kicad#25582)."
        ));
    };
    if (major, minor) == (fixed_major, KICAD_DEVELOPMENT_MINOR) {
        return withheld(format!(
            "KiCad {version} is a development build of the branch the fix for the ERC coordinate \
             scaling defect (kicad#25582) landed on mid-cycle, so the version cannot say whether \
             this build predates it."
        ));
    }

    let kicad_version = Some(version.to_string());
    if (major, minor, patch) < ERC_JSON_SCALE_FIXED_IN {
        ErcCoordinates {
            status: ErcCoordinateStatus::Corrected,
            kicad_version,
            scale_applied: Some(ERC_JSON_SCALE_CORRECTION),
            reason: format!(
                "KiCad {version} writes every ERC JSON coordinate at 1/{ERC_JSON_SCALE_CORRECTION} \
                 of its true value (kicad#25582, fixed in {fixed_in}); Copperpour multiplied it \
                 back. A length quoted inside KiCad's own violation text is scaled the same way \
                 and is left as KiCad wrote it."
            ),
        }
    } else {
        ErcCoordinates {
            status: ErcCoordinateStatus::Verbatim,
            kicad_version,
            scale_applied: None,
            reason: format!(
                "KiCad {version} carries the fix for the ERC JSON coordinate scaling defect \
                 (kicad#25582, fixed in {fixed_in}), so its coordinates are passed through \
                 unchanged."
            ),
        }
    }
}

/// Read KiCad's `major.minor.patch` version, which is how both the ERC and DRC
/// reports spell the version that wrote them. Anything else is no version:
/// guessing at a shape KiCad does not write would be guessing at the fix
/// boundary too.
fn parse_kicad_version(version: &str) -> Option<(u64, u64, u64)> {
    let mut parts = version.split('.');
    let mut next = || {
        parts
            .next()
            .filter(|part| !part.is_empty() && part.bytes().all(|byte| byte.is_ascii_digit()))
            .and_then(|part| part.parse::<u64>().ok())
    };
    let version = (next()?, next()?, next()?);
    parts.next().is_none().then_some(version)
}

/// Decode `kicad-cli sch erc --format json`.
///
/// A report Konnect does not recognise is an error, never an empty list. Zero
/// violations is what a clean schematic looks like, so a missing `sheets`
/// array, an empty one, or a sheet without a `violations` array would each
/// read as "ERC passed" (#581). kicad-cli writes all three for every
/// schematic — a blank sheet still reports its root with `"violations": []`
/// (measured on 10.0.5) — so their absence means this is not an ERC report.
/// `parse_drc_report` makes the same decision for DRC. Fields the schema
/// leaves optional (`items`, `pos`, `uuid`, `kicad_version`) stay optional.
pub(crate) fn parse_erc_json(raw: &serde_json::Value) -> Result<ErcReport> {
    // KiCAD's ERC report (https://schemas.kicad.org/erc.v1.json) nests
    // violations per sheet — { "sheets": [ { "path": …, "violations": […] } ] }
    // — with positions on the affected items. There is no top-level
    // "violations" key (that's the DRC report's shape), so reading one here
    // silently returned zero violations for every schematic (#31).
    let sheets = raw
        .get("sheets")
        .and_then(|s| s.as_array())
        .with_context(|| {
            format!(
                "ERC report has no 'sheets' array; kicad-cli did not produce an ERC report ({})",
                describe_report_root(raw)
            )
        })?;
    if sheets.is_empty() {
        anyhow::bail!(
            "ERC report lists no sheets, so nothing was checked; kicad-cli reports at least the \
             root sheet for every schematic"
        );
    }
    let coordinates = classify_erc_coordinates(raw.get("kicad_version").and_then(|v| v.as_str()));

    let mut out = Vec::new();
    for (index, sheet) in sheets.iter().enumerate() {
        let sheet_path = sheet.get("path").and_then(|p| p.as_str()).map(String::from);
        let violations = sheet
            .get("violations")
            .and_then(|v| v.as_array())
            .with_context(|| {
                let which = match &sheet_path {
                    Some(path) => format!("'{path}'"),
                    None => format!("#{index}"),
                };
                format!(
                    "ERC report sheet {which} has no 'violations' array, so its result is unknown"
                )
            })?;
        for v in violations {
            let items: Vec<ReportItem> = v
                .get("items")
                .and_then(|i| i.as_array())
                .map(|items| {
                    items
                        .iter()
                        .map(|item| {
                            let mut item = parse_report_item(item);
                            item.apply_erc_coordinates(&coordinates);
                            item
                        })
                        .collect()
                })
                .unwrap_or_default();
            let mut description = v["description"].as_str().unwrap_or("").to_string();
            // The per-item description names the offender ("Symbol R1 Pin 1…")
            // — without it "Pin not connected" is unactionable.
            if let Some(detail) = items
                .first()
                .map(|item| item.description.as_str())
                .filter(|detail| !detail.is_empty())
            {
                description = format!("{}: {}", description, detail);
            }
            out.push(ErcViolation {
                severity: v["severity"].as_str().unwrap_or("error").to_string(),
                description,
                rule: v["type"].as_str().unwrap_or("").to_string(),
                sheet: sheet_path.clone(),
                items,
            });
        }
    }
    Ok(ErcReport {
        violations: out,
        coordinates,
    })
}

/// What the top of an unrecognised report looks like, for the refusal.
fn describe_report_root(raw: &serde_json::Value) -> String {
    match raw.as_object() {
        Some(object) if object.is_empty() => "the document is an empty object".to_string(),
        Some(object) => format!(
            "top-level keys: {}",
            object.keys().cloned().collect::<Vec<_>>().join(", ")
        ),
        None => "the document root is not an object".to_string(),
    }
}

/// Decode one item of an ERC or DRC violation — the two reports spell it the
/// same way.
fn parse_report_item(item: &serde_json::Value) -> ReportItem {
    ReportItem {
        description: item["description"].as_str().unwrap_or("").to_string(),
        pos: parse_item_pos(item),
        uuid: item["uuid"].as_str().map(String::from),
        // Set on the ERC path only, by `apply_erc_coordinates`, and only when
        // the report's version left `pos` unusable.
        kicad_reported_pos: None,
        // Filled in on the DRC path by `enrich_drc_items`; ERC leaves them
        // unset and they serialise away.
        ownership_status: None,
        item_kind: None,
        layer: None,
        owner: None,
    }
}

fn parse_item_pos(item: &serde_json::Value) -> Option<ReportPos> {
    let pos = item.get("pos")?;
    Some(ReportPos {
        x: pos["x"].as_f64()?,
        y: pos["y"].as_f64()?,
    })
}

// ─── DRC ─────────────────────────────────────────────────────────────────────

/// Run DRC on a PCB and return parsed violations.
/// KiCAD 10: `pcb drc --output <path> --format json --schematic-parity
/// [--refill-zones] <input>`
pub async fn run_drc(cli: &str, pcb: &Path, refill_zones: bool) -> Result<DrcReport> {
    run_drc_with(cli, pcb, refill_zones, false).await
}

/// [`run_drc`] on a private copy of a board, whose timeout error therefore
/// says nothing about the user's project (see [`run_cli_owned`]).
pub(crate) async fn run_drc_on_private_copy(
    cli: &str,
    pcb: &Path,
    refill_zones: bool,
) -> Result<DrcReport> {
    run_drc_with(cli, pcb, refill_zones, true).await
}

async fn run_drc_with(
    cli: &str,
    pcb: &Path,
    refill_zones: bool,
    on_private_copy: bool,
) -> Result<DrcReport> {
    let project_file = pcb.with_extension("kicad_pro");
    let before = unconnected_severity(&project_file).await;
    let (mut report, kicad_output) = run_drc_once(cli, pcb, refill_zones, on_private_copy).await?;
    let after = unconnected_severity(&project_file).await;
    // kicad-cli 10.0.8 lists the checks it skipped; a report without that
    // list falls back to the project file's "ignore" settings, so that a
    // missing list is not read as "nothing skipped".
    if report.ignored_checks.is_none() {
        report.ignored_checks = project_ignored_checks(&project_file).await;
    }
    apply_parity_evidence(&mut report, &kicad_output, pcb);
    // An empty list from a check the project switched off is not a routed
    // board (step 2b review 3; the SES import had this, plain DRC did not).
    // The project file is read just before and just after the run, and the
    // second run below is made when either read says "ignore". kicad-cli
    // reads the file about 0.7 s after it starts (strace on vme-wren, review
    // 3 of the waiver step), so a save in that time can change what it
    // applies. If it applied "error", the second run finds the same items,
    // and the project does waive them by then; if it applied "ignore", the
    // second run gives the real count. A read that fails does not make the
    // list unchecked: kicad-cli then used its default severities and ran
    // the check (measured on 10.0.8 with a truncated file and with one it
    // could not open). Only an empty list is affected: at "ignore"
    // kicad-cli reports none.
    let ignored = before == UnconnectedSeverity::Ignore || after == UnconnectedSeverity::Ignore;
    if ignored && report.unconnected_items.as_ref().is_some_and(Vec::is_empty) {
        let ignore_text = format!(
            "{} sets the unconnected-items check to \"ignore\"",
            project_file.display()
        );
        // The count kicad-cli computes with the check at "error", from a
        // private copy of the board with the project file (that one value
        // changed) and the custom rules file beside it. The rules matter
        // when zones are refilled: a zone-connection rule changes what the
        // refill connects (measured in review 1). Decided with the second
        // opinion; see docs/development/2026-11-22-00-DRC_waived_unconnected_items.md.
        // Checked on each call, as the contract's rule for copies asks: the
        // second run's other findings must equal the first run's, leaving
        // out the footprint-library checks, which differ because the copy
        // has no footprint library table. A difference means the copy did
        // not see what the project sees (a board or rules file saved between
        // the runs, or a setting the copy lacks), so its count is not used.
        let forced = forced_drc(cli, pcb, &project_file, refill_zones)
            .await
            .and_then(|forced| {
                if comparable_findings(&forced) != comparable_findings(&report) {
                    anyhow::bail!(
                        "its other findings differ from the first run's, so the copy did not \
                         see what the project sees"
                    );
                }
                // Unconnected items the project also excludes appear only in
                // the second run, at "error"; they join the report's
                // excluded list, as in a project that does not ignore them.
                let excluded: Vec<DrcViolation> = forced
                    .excluded
                    .into_iter()
                    .filter(|item| item.excluded_from == Some("unconnected_items"))
                    .collect();
                forced
                    .unconnected_items
                    .map(|items| (items, excluded))
                    .context("the second run did not report unconnected items")
            });
        // If kicad-cli applied "error" after all (the project was saved at
        // "ignore" during the run), the first run already listed the excluded
        // unconnected items. They are dropped either way: on success the
        // second run's list replaces them, so none is counted twice; on
        // failure the category is unchecked, and a partial list at the
        // copy's severity would contradict that.
        report
            .excluded
            .retain(|item| item.excluded_from != Some("unconnected_items"));
        match forced {
            Ok((mut items, excluded)) => {
                report.excluded.extend(excluded);
                // Both lists get the project's reporting severity, not the
                // copy's "error".
                for item in items.iter_mut().chain(
                    report
                        .excluded
                        .iter_mut()
                        .filter(|item| item.excluded_from == Some("unconnected_items")),
                ) {
                    item.severity = "warning".to_string();
                }
                report.unconnected_items = Some(items);
                report.unconnected_items_waiver = Some(format!(
                    "{ignore_text}; these items come from a second DRC run on a private copy \
                     with the check at \"error\", and are reported as warnings the project \
                     waives"
                ));
            }
            Err(error) => {
                report.unconnected_items = None;
                report.unconnected_items_diagnostic = Some(format!(
                    "{ignore_text}, so kicad-cli reports none whether or not the board is \
                     routed; a second run with the check at \"error\" failed ({}), so \
                     connectivity was not checked",
                    short_error(&error)
                ));
            }
        }
    }

    // Ownership comes from the exact board this DRC ran on, and it is attached
    // here — the one path `run_drc` and `get_drc_violations` share — so the two
    // tools cannot report different ownership for the same violation (#413).
    //
    // A report with nothing to annotate does not pay for the board re-read and
    // parse: a clean board is the common case.
    if report
        .all()
        .chain(report.excluded.iter())
        .any(|violation| !violation.items.is_empty())
    {
        match tokio::fs::read_to_string(pcb).await {
            Ok(source) => enrich_drc_items(&mut report, &source),
            Err(error) => {
                let reason = format!("could not re-read {}: {error}", pcb.display());
                warn!("[BETA] DRC ownership enrichment unavailable: {reason}");
                report.mark_ownership_unavailable(reason);
            }
        }
    }

    Ok(report)
}

/// `error`'s outermost message, cut to one line of at most 300 characters:
/// a kicad-cli failure carries all of kicad-cli's output, which is noise in
/// a one-line diagnostic.
fn short_error(error: &anyhow::Error) -> String {
    let text = error.to_string();
    let line = text.lines().next().unwrap_or_default();
    if line.chars().count() > 300 {
        format!("{}…", line.chars().take(300).collect::<String>())
    } else {
        line.to_string()
    }
}

/// Run kicad-cli DRC on `pcb` and parse its report; also returns kicad-cli's
/// output, for the parity evidence.
async fn run_drc_once(
    cli: &str,
    pcb: &Path,
    refill_zones: bool,
    on_private_copy: bool,
) -> Result<(DrcReport, String)> {
    let out_path = pcb.with_extension("drc.json");
    // The board first, so an error names the path the caller gave.
    let pcb_arg = cli_arg(pcb)?;
    let args = drc_args(cli_arg(&out_path)?, refill_zones, pcb_arg);
    let output = run_cli_owned(cli, &args, LONG_TIMEOUT, on_private_copy).await?;
    let json_str = tokio::fs::read_to_string(&out_path)
        .await
        .context("DRC output file not found")?;
    let raw: serde_json::Value = serde_json::from_str(&json_str)?;
    let _ = tokio::fs::remove_file(&out_path).await;
    let report = parse_drc_report(&raw)?;
    // KiCad's reporter may write the not-run message to either stream.
    Ok((report, format!("{}\n{}", output.stderr, output.stdout)))
}

/// The DRC report of `pcb` with the unconnected-items check at "error": DRC on a private
/// copy of the board beside a copy of `project_file` with only that severity
/// changed, and a copy of the board's `.kicad_dru` if there is one.
/// kicad-cli is killed past its limit; nothing is written beside the user's
/// board.
async fn forced_drc(
    cli: &str,
    pcb: &Path,
    project_file: &Path,
    refill_zones: bool,
) -> Result<DrcReport> {
    let bytes = read_regular_file(project_file, MAX_SETTINGS_FILE_BYTES)
        .await?
        .with_context(|| format!("{} is gone", project_file.display()))?;
    let mut project = parse_project_json(&bytes)
        .map_err(|error| anyhow::anyhow!("{} does not parse: {error}", project_file.display()))?;
    let severities = project
        .pointer_mut("/board/design_settings/rule_severities")
        .and_then(serde_json::Value::as_object_mut)
        .with_context(|| {
            format!(
                "{} has no board.design_settings.rule_severities object",
                project_file.display()
            )
        })?;
    severities.insert("unconnected_items".to_string(), serde_json::json!("error"));
    let dir = tempfile::Builder::new()
        .prefix("copperpour-drc-")
        .tempdir()?;
    let copy = dir
        .path()
        .join(pcb.file_name().context("board has no file name")?);
    copy_regular_file(pcb, &copy, MAX_BOARD_FILE_BYTES)
        .await?
        .with_context(|| format!("{} is gone", pcb.display()))?;
    tokio::fs::write(
        copy.with_extension("kicad_pro"),
        serde_json::to_vec(&project)?,
    )
    .await
    .context("cannot write the project file for the second run")?;
    // A rules file that exists but cannot be copied fails the second run:
    // without it the count would not be the project's when zones are
    // refilled.
    let rules = pcb.with_extension("kicad_dru");
    copy_regular_file(
        &rules,
        &copy.with_extension("kicad_dru"),
        MAX_SETTINGS_FILE_BYTES,
    )
    .await?;
    let (report, _) = run_drc_once(cli, &copy, refill_zones, true).await?;
    Ok(report)
}

/// The count of each kind of DRC violation in `report`, open and excluded
/// counted apart, leaving out the
/// footprint-library checks (`lib_footprint_*`): a private copy without the
/// project's footprint library table reports those differently (measured on
/// ecc83 and video in review 3 of the waiver step), and nothing else.
fn comparable_findings(
    report: &DrcReport,
) -> std::collections::BTreeMap<(bool, String, String), usize> {
    let mut counts = std::collections::BTreeMap::new();
    // Open violations, and excluded ones from the same category, so an edit
    // between the runs that adds or removes only excluded findings is seen
    // too. Excluded unconnected items differ by design (the first run at
    // "ignore" has none), and the copy has no schematic, so excluded parity
    // findings are left out.
    let excluded = report
        .excluded
        .iter()
        .filter(|item| item.excluded_from == Some("violations"));
    for (is_excluded, violation) in report
        .violations
        .iter()
        .map(|v| (false, v))
        .chain(excluded.map(|v| (true, v)))
    {
        if violation.rule.starts_with("lib_footprint") {
            continue;
        }
        *counts
            .entry((
                is_excluded,
                violation.rule.clone(),
                violation.severity.clone(),
            ))
            .or_insert(0) += 1;
    }
    counts
}

/// Open `path` for reading without blocking on a FIFO, and check through the
/// open handle that it is a regular file of at most `limit` bytes, so a file
/// replaced after a check by a FIFO or a device link cannot block or fill
/// memory. `Ok(None)` when it does not exist.
async fn open_regular_file(path: &Path, limit: u64) -> Result<Option<tokio::fs::File>> {
    let mut options = tokio::fs::OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    options.custom_flags(libc::O_NONBLOCK);
    let file = match options.open(path).await {
        Ok(file) => file,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error).with_context(|| format!("cannot open {}", path.display())),
    };
    let metadata = file
        .metadata()
        .await
        .with_context(|| format!("cannot read {}", path.display()))?;
    if !metadata.is_file() || metadata.len() > limit {
        anyhow::bail!(
            "{} is not a regular file of at most {limit} bytes",
            path.display()
        );
    }
    Ok(Some(file))
}

/// The contents of `path`, read as [`open_regular_file`] opens it.
async fn read_regular_file(path: &Path, limit: u64) -> Result<Option<Vec<u8>>> {
    use tokio::io::AsyncReadExt;
    let Some(file) = open_regular_file(path, limit).await? else {
        return Ok(None);
    };
    let mut bytes = Vec::new();
    file.take(limit)
        .read_to_end(&mut bytes)
        .await
        .with_context(|| format!("cannot read {}", path.display()))?;
    Ok(Some(bytes))
}

/// Copy `from` to `to`, opened as [`open_regular_file`] opens it. `Ok(None)`
/// when `from` does not exist.
async fn copy_regular_file(from: &Path, to: &Path, limit: u64) -> Result<Option<()>> {
    let Some(file) = open_regular_file(from, limit).await? else {
        return Ok(None);
    };
    let mut destination = tokio::fs::File::create(to)
        .await
        .with_context(|| format!("cannot create {}", to.display()))?;
    tokio::io::copy(
        &mut tokio::io::AsyncReadExt::take(file, limit),
        &mut destination,
    )
    .await
    .with_context(|| format!("cannot copy {}", from.display()))?;
    Ok(Some(()))
}

/// What a project file says about the unconnected-items check.
#[derive(Debug, PartialEq)]
enum UnconnectedSeverity {
    /// No project file: kicad-cli uses its defaults.
    Absent,
    /// The check is set to "ignore".
    Ignore,
    /// Set to anything else, which kicad-cli treats as reporting.
    Reported,
    /// The file exists but could not be read as kicad-cli reads it.
    Unreadable(String),
}

/// Larger than any real project file or custom rules file.
const MAX_SETTINGS_FILE_BYTES: u64 = 16 * 1024 * 1024;

/// Larger than any real board file (the largest KiCad demo is 85 MB).
const MAX_BOARD_FILE_BYTES: u64 = 1024 * 1024 * 1024;

/// Read `project_file` for [`UnconnectedSeverity`]. It is read only when it
/// is a regular file of at most 16 MB: a FIFO would block the read, and a
/// link to a device would fill memory.
async fn unconnected_severity(project_file: &Path) -> UnconnectedSeverity {
    match read_regular_file(project_file, MAX_SETTINGS_FILE_BYTES).await {
        Ok(None) => UnconnectedSeverity::Absent,
        Err(error) => UnconnectedSeverity::Unreadable(format!("{error:#}")),
        Ok(Some(bytes)) => match parse_project_json(&bytes) {
            Err(error) => UnconnectedSeverity::Unreadable(error),
            Ok(project) => {
                if project["board"]["design_settings"]["rule_severities"]["unconnected_items"]
                    .as_str()
                    == Some("ignore")
                {
                    UnconnectedSeverity::Ignore
                } else {
                    UnconnectedSeverity::Reported
                }
            }
        },
    }
}

/// The checks KiCad 10.0.8 ignores when the project file sets nothing for
/// them: measured with `rule_severities` empty, absent, or not an object
/// (review 2 of the ignored-checks step). None is a circuit check.
const KICAD_DEFAULT_IGNORES: [&str; 5] = [
    "missing_courtyard",
    "track_not_centered_on_via",
    "tuning_profile_track_geometries",
    "footprint_filters_mismatch",
    "footprint_type_mismatch",
];

/// The most entries a fallback list may hold; KiCad 10.0.8 has 58 checks.
const MAX_IGNORED_CHECKS: usize = 200;

/// The checks `project_file` sets to "ignore", plus KiCad's default ignores
/// it sets nothing for, for a kicad-cli report that does not list the checks
/// it skipped. This is never reached with kicad-cli 10.0.8, which always
/// writes the list. `None`, so the caller says the list is not known, when:
/// - the file cannot be read or parsed;
/// - a value in `rule_severities` is not a string: kicad-cli then applies the
///   file's values only to the checks before that key in its own order
///   (measured), which this function cannot reproduce;
/// - there are more than [`MAX_IGNORED_CHECKS`] entries.
///
/// No project file gives the default ignores. The file is read once, after
/// the run, so a save during the run can make the list disagree with what
/// kicad-cli applied.
async fn project_ignored_checks(project_file: &Path) -> Option<Vec<IgnoredCheck>> {
    let default_ignore = |key: &str| IgnoredCheck {
        key: key.to_string(),
        description: "ignored by KiCad's default severity (kicad-cli's report did not list the \
                      checks it skipped)"
            .to_string(),
    };
    let severities = match read_regular_file(project_file, MAX_SETTINGS_FILE_BYTES).await {
        Ok(None) => serde_json::Map::new(),
        Err(_) => return None,
        Ok(Some(bytes)) => {
            let project = parse_project_json(&bytes).ok()?;
            project["board"]["design_settings"]["rule_severities"]
                .as_object()
                .cloned()
                .unwrap_or_default()
        }
    };
    if severities.values().any(|severity| !severity.is_string()) {
        return None;
    }
    let mut checks: Vec<IgnoredCheck> = KICAD_DEFAULT_IGNORES
        .iter()
        .filter(|key| !severities.contains_key(**key))
        .map(|key| default_ignore(key))
        .collect();
    checks.extend(
        severities
            .iter()
            .filter(|(_, severity)| severity.as_str() == Some("ignore"))
            .map(|(key, _)| IgnoredCheck {
                key: key.clone(),
                description: "set to \"ignore\" in the project file (kicad-cli's report did not \
                              list the checks it skipped)"
                    .to_string(),
            }),
    );
    (checks.len() <= MAX_IGNORED_CHECKS).then_some(checks)
}

/// A project file parsed as kicad-cli 10.0.8 reads it: a leading UTF-8
/// byte-order mark is skipped, and `//` and `/* */` comments are allowed (all
/// measured: kicad-cli applied the file's settings).
fn parse_project_json(bytes: &[u8]) -> Result<serde_json::Value, String> {
    let text = std::str::from_utf8(bytes).map_err(|error| error.to_string())?;
    let text = text.strip_prefix('\u{feff}').unwrap_or(text);
    serde_json::from_str(text)
        .or_else(|_| serde_json::from_str(&without_comments(text)))
        .map_err(|error| error.to_string())
}

/// `text` with every `//` and `/* */` comment outside a JSON string removed.
fn without_comments(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars().peekable();
    let (mut in_string, mut escaped) = (false, false);
    while let Some(c) = chars.next() {
        if in_string {
            out.push(c);
            match c {
                _ if escaped => escaped = false,
                '\\' => escaped = true,
                '"' => in_string = false,
                _ => {}
            }
        } else if c == '/' && chars.peek() == Some(&'/') {
            for next in chars.by_ref() {
                if next == '\n' {
                    out.push('\n');
                    break;
                }
            }
        } else if c == '/' && chars.peek() == Some(&'*') {
            chars.next();
            let mut previous = ' ';
            for next in chars.by_ref() {
                if previous == '*' && next == '/' {
                    break;
                }
                previous = next;
            }
            out.push(' ');
        } else {
            if c == '"' {
                in_string = true;
            }
            out.push(c);
        }
    }
    out
}

/// The `kicad-cli pcb drc` argument list. Split out so a test can pin what is
/// sent without running kicad-cli.
///
/// `--schematic-parity` is always requested: without it KiCad 10 still writes
/// the `schematic_parity` key, as an empty array, so the parser read "never
/// asked" as "checked, none found" and a board whose footprints disagreed with
/// its schematic in 129 places reported parity `0` (#516).
fn drc_args<'a>(out_path: &'a str, refill_zones: bool, pcb: &'a str) -> Vec<&'a str> {
    let mut args = vec![
        "pcb",
        "drc",
        "--output",
        out_path,
        "--format",
        "json",
        "--schematic-parity",
        // Excluded findings too, marked `"excluded": true` with the user's
        // comment, so a waiver is reported rather than hidden; errors and
        // warnings are what kicad-cli reports without these flags (measured
        // on 10.0.8).
        "--severity-error",
        "--severity-warning",
        "--severity-exclusions",
    ];
    if refill_zones {
        args.push("--refill-zones");
    }
    args.push(pcb);
    args
}

/// KiCad's own statement that the parity test compared nothing, written to
/// stderr with exit 0 and an empty `schematic_parity` array when the board's
/// project has no root schematic to read. Not every KiCad release prints it:
/// measured on kicad-cli 10.0.7 (scripts/measure_parity_stderr.sh), a board
/// with no root schematic beside it gives exit 0, an empty array and no
/// message. [`apply_parity_evidence`] therefore also checks for the file.
const PARITY_NOT_RUN: &str = "Failed to fetch schematic netlist for parity tests";

/// The schematic kicad-cli's parity test reads: the root of the board's own
/// project, which shares the board's file stem — the same project↔root
/// relation `resolve_schematic_ownership` uses (`<project>.kicad_pro` ↔
/// `<project>.kicad_sch`). Measured on KiCad 10: the root beside a board is
/// read with or without its `.kicad_pro`, and a project of a different name
/// in the same directory is *not* consulted (KiCad reports
/// [`PARITY_NOT_RUN`] and writes an empty array). So this names one path and
/// never scans the directory: a root found under another project's name
/// would be a schematic KiCad did not compare against.
fn parity_root_schematic(pcb: &Path) -> std::path::PathBuf {
    pcb.with_extension("kicad_pro").with_extension("kicad_sch")
}

/// Turn kicad-cli's "nothing to compare" back into "not checked".
///
/// With `--schematic-parity` and no root schematic for the board's project,
/// kicad-cli exits 0, writes `"schematic_parity": []` and, in some releases,
/// prints [`PARITY_NOT_RUN`] — the same unchecked result reported as zero that
/// #245 removed from Copperpour's side (then Konnect), now produced by KiCad. KiCad's own statement is the signal, not a
/// filesystem guess when KiCad reports failure; an absent exact root is also
/// sufficient to withhold an empty result when KiCad stays silent.
///
/// A **non-empty** array is KiCad's evidence and is kept whatever stderr or
/// the filesystem say: findings cannot be un-found by a lookup failing.
///
/// `kicad_output` is kicad-cli's stderr and stdout together.
///
/// Measured on kicad-cli 10.0.7 (scripts/measure_parity_stderr.sh): a board
/// with no root schematic beside it gives exit 0, an empty array and no
/// message, so the file check below is what catches it. A root that exists
/// but cannot be used (empty, unparsable, truncated, unreadable, or a
/// directory) makes kicad-cli exit 255 with no report at all, so that state
/// never reaches this function on 10.0.7.
///
/// Only `<board stem>.kicad_sch` counts as the root. A project whose root is
/// a legacy `.sch` file is reported as not checked even if KiCad compared it:
/// the result is withheld, never invented.
///
/// The file is checked once. A root created after kicad-cli finished but
/// before this check would turn KiCad's silent "not compared" into a checked
/// zero; that cannot be closed without KiCad stating what it compared.
fn apply_parity_evidence(report: &mut DrcReport, kicad_output: &str, pcb: &Path) {
    let Some(parity) = report.schematic_parity.as_ref() else {
        return;
    };
    let expected = parity_root_schematic(pcb);
    let root_present = expected.is_file();
    let native_not_run = kicad_output.contains(PARITY_NOT_RUN);
    // A missing root cannot be positive parity evidence, even when KiCad
    // prints nothing.
    if !parity.is_empty() || (!native_not_run && root_present) {
        return;
    }
    let root_state = if root_present {
        "which exists but could not be read for parity"
    } else {
        "which does not exist"
    };
    report.schematic_parity = None;
    let reason = if native_not_run {
        format!("kicad-cli reported \"{PARITY_NOT_RUN}\"")
    } else {
        "the expected root schematic is unavailable".to_string()
    };
    report.schematic_parity_diagnostic = Some(format!(
        "{reason} for {}: the parity test reads the project's root \
         schematic {} ({root_state}), so the empty parity result it wrote is not a checked zero",
        pcb.display(),
        expected.display()
    ));
}

/// Name what owns every item of every violation, by exact UUID.
///
/// A `copper_edge_clearance` item reads identically whether the offending
/// `Edge.Cuts` geometry is the board outline or a cutout that a footprint
/// carries in its own artwork, and the repairs are opposite: move the part, or
/// edit the part's footprint. Footprint ownership does not make the finding
/// false — a footprint-owned cutout is still fabrication geometry, still cut
/// out of the board — it selects the remedy (#413).
///
/// Best effort by design: a board that will not parse leaves every item exactly
/// as KiCad reported it, because withholding DRC results over a failed lookup
/// would be a worse answer than an unannotated one. Split out of [`run_drc`] so
/// it is testable against a board/report pair with no `kicad-cli` present.
fn enrich_drc_items(report: &mut DrcReport, board_source: &str) {
    let tree = match copperpour_sexp::parse_sexp(board_source) {
        Ok(tree) => tree,
        Err(error) => {
            let reason = format!("board did not parse: {error}");
            warn!("[BETA] DRC ownership enrichment unavailable: {reason}");
            report.mark_ownership_unavailable(reason);
            return;
        }
    };
    let index = copperpour_sexp::board::uuid_index(&tree);
    for violation in report.all_mut() {
        for item in &mut violation.items {
            item.resolve_ownership(&index);
        }
    }
}

/// Split out so it can be tested against a real `kicad-cli` report without
/// running kicad-cli.
fn parse_drc_report(raw: &serde_json::Value) -> Result<DrcReport> {
    fn violation(v: &serde_json::Value) -> DrcViolation {
        let items: Vec<ReportItem> = v["items"]
            .as_array()
            .map(|items| items.iter().map(parse_report_item).collect())
            .unwrap_or_default();
        DrcViolation {
            severity: v["severity"].as_str().unwrap_or("error").to_string(),
            description: v["description"].as_str().unwrap_or("").to_string(),
            rule: v["type"].as_str().unwrap_or("").to_string(),
            // The position lives on each involved item; a violation
            // has no `pos` of its own.
            pos: items.iter().find_map(|item| item.pos),
            items,
            // kicad-cli writes "" for an exclusion without a comment; that
            // is stored as no comment, so every output gives null.
            exclusion_comment: v["comment"]
                .as_str()
                .filter(|comment| !comment.is_empty())
                .map(str::to_string),
            excluded_from: None,
        }
    }
    let mut excluded = Vec::new();
    // `"excluded"` counts only as the boolean true kicad-cli writes; any
    // other value leaves the finding open, which errs toward counting it.
    let mut category = |key: &'static str| -> Option<Vec<DrcViolation>> {
        let mut open = Vec::new();
        for v in raw.get(key)?.as_array()? {
            let mut finding = violation(v);
            if v["excluded"].as_bool() == Some(true) {
                finding.excluded_from = Some(key);
                excluded.push(finding);
            } else {
                open.push(finding);
            }
        }
        Some(open)
    };

    // A report without this key is not a DRC report. Defaulting it to an
    // empty list would render as a clean board, which is the failure mode
    // this whole change exists to remove.
    let violations = category("violations")
        .context("DRC report has no 'violations' array; kicad-cli did not produce a report")?;
    let unconnected_items = category("unconnected_items");
    let schematic_parity = category("schematic_parity");
    Ok(DrcReport {
        violations,
        unconnected_items,
        schematic_parity,
        ownership_diagnostic: None,
        schematic_parity_diagnostic: None,
        unconnected_items_diagnostic: None,
        unconnected_items_waiver: None,
        excluded,
        // A list with an entry that has no string key is not trusted as
        // the whole list: `None`, so the runner falls back to the project
        // file. Repeated keys are listed once.
        ignored_checks: raw.get("ignored_checks").and_then(|checks| {
            let mut seen = std::collections::BTreeSet::new();
            let mut list = Vec::new();
            for check in checks.as_array()? {
                let key = check["key"].as_str()?;
                if seen.insert(key.to_string()) {
                    list.push(IgnoredCheck {
                        key: key.to_string(),
                        description: check["description"].as_str().unwrap_or("").to_string(),
                    });
                }
            }
            Some(list)
        }),
    })
}

// ─── Schematic Export ────────────────────────────────────────────────────────

#[derive(Debug, Default, Clone)]
pub struct SchematicSvgOptions<'a> {
    pub black_and_white: bool,
    pub theme: Option<&'a str>,
}

fn schematic_svg_args<'a>(
    output_dir: &'a str,
    schematic: &'a str,
    options: &'a SchematicSvgOptions<'a>,
) -> Vec<&'a str> {
    let mut args = vec!["sch", "export", "svg", "--output", output_dir];
    if options.black_and_white {
        args.push("--black-and-white");
    }
    if let Some(theme) = options.theme {
        args.push("--theme");
        args.push(theme);
    }
    args.push(schematic);
    args
}

/// KiCAD 10: `sch export svg --output <dir> [--black-and-white]
/// [--theme <name>] <input>`
pub async fn export_schematic_svg(
    cli: &str,
    schematic: &Path,
    output_dir: &Path,
    options: &SchematicSvgOptions<'_>,
) -> Result<PathBuf> {
    let staging = export_staging_dir(output_dir)?;
    let args = schematic_svg_args(cli_arg(staging.path())?, cli_arg(schematic)?, options);
    run_cli(cli, &args, LONG_TIMEOUT).await?;
    let stem = schematic.file_stem().unwrap_or_default().to_string_lossy();
    let staged_root = staging.path().join(format!("{}.svg", stem));

    let mut staged_files = Vec::new();
    let mut entries = tokio::fs::read_dir(staging.path()).await?;
    while let Some(entry) = entries.next_entry().await? {
        let path = entry.path();
        if path.extension().and_then(|value| value.to_str()) == Some("svg") {
            staged_files.push(path);
        }
    }
    staged_files.sort();
    verify_nonempty_file(&staged_root, "schematic SVG").await?;
    publish_verified_files(&staged_files, output_dir, "schematic SVG").await?;
    Ok(output_dir.join(format!("{}.svg", stem)))
}

#[derive(Debug, Clone)]
pub struct SchematicPdfOptions {
    pub black_and_white: bool,
    pub all_sheets: bool,
}

impl Default for SchematicPdfOptions {
    fn default() -> Self {
        Self {
            black_and_white: false,
            all_sheets: true,
        }
    }
}

fn schematic_pdf_args<'a>(
    output: &'a str,
    schematic: &'a str,
    options: &SchematicPdfOptions,
) -> Vec<&'a str> {
    let mut args = vec!["sch", "export", "pdf", "--output", output];
    if options.black_and_white {
        args.push("--black-and-white");
    }
    if !options.all_sheets {
        args.extend(["--pages", "1"]);
    }
    args.push(schematic);
    args
}

/// KiCAD 10: `sch export pdf --output <path> [--black-and-white]
/// [--pages 1] <input>`
pub async fn export_schematic_pdf(
    cli: &str,
    schematic: &Path,
    output: &Path,
    options: &SchematicPdfOptions,
) -> Result<()> {
    let staging = export_staging_dir(output)?;
    let staged = staging.path().join(
        output
            .file_name()
            .context("schematic PDF output has no file name")?,
    );
    let args = schematic_pdf_args(cli_arg(&staged)?, cli_arg(schematic)?, options);
    run_cli(cli, &args, LONG_TIMEOUT).await?;
    publish_verified_file(&staged, output, "schematic PDF").await?;
    Ok(())
}

/// Column and filtering options for `sch export bom`.
///
/// All-`None`/`false` reproduces kicad-cli's own defaults: the fixed
/// `Reference,Value,Footprint,QUANTITY,DNP` column set, ungrouped, DNP rows
/// included.
#[derive(Debug, Default, Clone)]
pub struct BomOptions<'a> {
    /// Ordered field list, e.g. `Reference,Value,Footprint,MPN,${QUANTITY}`.
    /// Any schematic field name works, which is how MPN/LCSC columns reach the
    /// fab; generated fields (`QUANTITY`, `DNP`, `ITEM_NUMBER`, …) may be
    /// written with or without `${}`.
    pub fields: Option<&'a str>,
    /// Ordered column headings. When omitted KiCad labels each column with its
    /// field name.
    pub labels: Option<&'a str>,
    /// Fields whose matching references collapse into one row, e.g.
    /// `Value,Footprint`.
    pub group_by: Option<&'a str>,
    /// Drop Do-Not-Populate symbols.
    pub exclude_dnp: bool,
}

/// Argument vector for the BOM export, factored out so the flags can be
/// asserted without a kicad-cli on the machine.
#[cfg(test)]
fn bom_args<'a>(output: &'a str, schematic: &'a str, options: &BomOptions<'a>) -> Vec<&'a str> {
    bom_args_with_ref_range_delimiter(output, schematic, options, None)
}

fn bom_args_with_ref_range_delimiter<'a>(
    output: &'a str,
    schematic: &'a str,
    options: &BomOptions<'a>,
    ref_range_delimiter: Option<&'a str>,
) -> Vec<&'a str> {
    let mut args = vec!["sch", "export", "bom", "--output", output];
    if let Some(fields) = options.fields {
        args.push("--fields");
        args.push(fields);
    }
    if let Some(labels) = options.labels {
        args.push("--labels");
        args.push(labels);
    }
    if let Some(group_by) = options.group_by {
        args.push("--group-by");
        args.push(group_by);
    }
    if options.exclude_dnp {
        args.push("--exclude-dnp");
    }
    if let Some(delimiter) = ref_range_delimiter {
        args.push("--ref-range-delimiter");
        args.push(delimiter);
    }
    args.push(schematic);
    args
}

/// KiCAD 10: `sch export bom --output <path> [--fields …] [--labels …]
/// [--group-by …] [--exclude-dnp] <input>`
///
/// Note: v10 BOM does NOT use `--format`. Without `--fields` kicad-cli emits
/// its fixed `Reference,Value,Footprint,QUANTITY,DNP` set, so every custom
/// schematic field (MPN, LCSC, supplier part numbers) is dropped.
pub async fn export_bom(
    cli: &str,
    schematic: &Path,
    output: &Path,
    options: &BomOptions<'_>,
) -> Result<()> {
    export_bom_with_options(cli, schematic, output, options, None).await
}

/// Export a BOM while overriding KiCad's reference-range delimiter. This is
/// intentionally crate-private so vendor policy does not expand the public
/// Rust API used by generic callers.
pub(crate) async fn export_bom_with_ref_range_delimiter(
    cli: &str,
    schematic: &Path,
    output: &Path,
    options: &BomOptions<'_>,
    delimiter: &str,
) -> Result<()> {
    export_bom_with_options(cli, schematic, output, options, Some(delimiter)).await
}

async fn export_bom_with_options(
    cli: &str,
    schematic: &Path,
    output: &Path,
    options: &BomOptions<'_>,
    ref_range_delimiter: Option<&str>,
) -> Result<()> {
    let staging = export_staging_dir(output)?;
    let staged = staging
        .path()
        .join(output.file_name().context("BOM output has no file name")?);
    let args = bom_args_with_ref_range_delimiter(
        cli_arg(&staged)?,
        cli_arg(schematic)?,
        options,
        ref_range_delimiter,
    );
    run_cli(cli, &args, LONG_TIMEOUT).await?;
    publish_verified_file(&staged, output, "BOM").await?;
    Ok(())
}

/// KiCAD 10: `sch export netlist --output <path> --format <fmt> <input>`
/// Valid formats: kicadsexpr, kicadxml, cadstar, orcadpcb2, spice, spicemodel, pads, allegro
pub async fn export_netlist(
    cli: &str,
    schematic: &Path,
    output: &Path,
    format: &str,
) -> Result<()> {
    export_netlist_with(cli, schematic, output, format, false).await
}

/// [`export_netlist`] on a private copy of a project, whose timeout error
/// therefore says nothing about the user's project (see [`run_cli_owned`]).
pub(crate) async fn export_netlist_on_private_copy(
    cli: &str,
    schematic: &Path,
    output: &Path,
    format: &str,
) -> Result<()> {
    export_netlist_with(cli, schematic, output, format, true).await
}

async fn export_netlist_with(
    cli: &str,
    schematic: &Path,
    output: &Path,
    format: &str,
    on_private_copy: bool,
) -> Result<()> {
    // Map friendly names to v10 format values
    let lower = format.to_lowercase();
    let v10_format = match lower.as_str() {
        "kicad" | "kicadsexpr" | "sexp" => "kicadsexpr",
        "xml" | "kicadxml" => "kicadxml",
        "spice" => "spice",
        "cadstar" => "cadstar",
        "orcad" | "orcadpcb2" => "orcadpcb2",
        "pads" => "pads",
        "allegro" => "allegro",
        _ => &lower,
    };
    let args = [
        "sch",
        "export",
        "netlist",
        "--output",
        cli_arg(output)?,
        "--format",
        v10_format,
        cli_arg(schematic)?,
    ];
    run_cli_owned(cli, &args, LONG_TIMEOUT, on_private_copy).await?;
    Ok(())
}

/// Both netlists of one schematic, as `kicad-cli` wrote them.
pub(crate) struct SimulationNetlists {
    pub spice: String,
    pub kicad: String,
}

/// Export a snapshot's KiCad-format and SPICE netlists into `directory`.
///
/// Any nonzero exit fails: KiCad exits 2 after a library problem but still
/// writes a file. The SPICE export runs last, and its caller must read any
/// includes at once, because it can wipe KiCad's per-user IBIS cache.
pub(crate) async fn export_simulation_netlists(
    cli: &str,
    schematic: &Path,
    directory: &Path,
    timeout_dur: Duration,
) -> Result<SimulationNetlists> {
    let kicad = directory.join("netlist.net");
    let spice = directory.join("netlist.cir");
    for (format, output) in [("kicadsexpr", &kicad), ("spice", &spice)] {
        let args = [
            "sch",
            "export",
            "netlist",
            "--output",
            cli_arg(output)?,
            "--format",
            format,
            cli_arg(schematic)?,
        ];
        run_cli_owned(cli, &args, timeout_dur, true).await?;
        verify_nonempty_file(output, "Netlist").await?;
    }
    Ok(SimulationNetlists {
        spice: tokio::fs::read_to_string(&spice).await?,
        kicad: tokio::fs::read_to_string(&kicad).await?,
    })
}

// ─── PCB Export ──────────────────────────────────────────────────────────────

/// Argument vector for Gerber export. KiCad's plural `gerbers` subcommand
/// accepts the complete selection as one comma-separated `--layers` value.
fn gerber_args<'a>(output_dir: &'a str, pcb: &'a str, layers_csv: &'a str) -> Vec<&'a str> {
    let mut args = vec!["pcb", "export", "gerbers", "--output", output_dir];
    if !layers_csv.is_empty() {
        args.push("--layers");
        args.push(layers_csv);
    }
    args.push(pcb);
    args
}

/// KiCad 10: `pcb export gerbers --output <dir> [--layers <csv>] <input>`
/// (PLURAL!)
pub async fn export_gerber(
    cli: &str,
    pcb: &Path,
    output_dir: &Path,
    layers: &[&str],
) -> Result<Vec<PathBuf>> {
    export_gerber_with(cli, pcb, output_dir, layers, CliRun::ON_PROJECT).await
}

/// [`export_gerber`] with the run the caller chooses: [`CliRun::ON_PRIVATE_COPY`]
/// only for a board that is a private copy, since it changes what a timeout
/// error says about the user's project.
pub(crate) async fn export_gerber_with(
    cli: &str,
    pcb: &Path,
    output_dir: &Path,
    layers: &[&str],
    run: CliRun,
) -> Result<Vec<PathBuf>> {
    let staging = export_staging_dir(output_dir)?;
    let layers_csv = layers.join(",");
    let args = gerber_args(cli_arg(staging.path())?, cli_arg(pcb)?, &layers_csv);
    run_cli_owned(cli, &args, run.limit(), run.on_private_copy).await?;

    let board_stem = pcb.file_stem().unwrap_or_default().to_string_lossy();
    let mut files = Vec::new();
    let mut entries = tokio::fs::read_dir(staging.path()).await.with_context(|| {
        format!(
            "Gerber export reported success but output directory {} is missing",
            staging.path().display()
        )
    })?;
    while let Some(entry) = entries.next_entry().await? {
        let path = entry.path();
        let name = entry.file_name().to_string_lossy().to_string();
        let is_gerber = path
            .extension()
            .and_then(|extension| extension.to_str())
            .is_some_and(|extension| extension.to_ascii_lowercase().starts_with('g'));
        if name.starts_with(board_stem.as_ref()) && is_gerber {
            verify_nonempty_file(&path, "Gerber").await?;
            files.push(path);
        }
    }
    files.sort();
    let plot_count = files
        .iter()
        .filter(|path| path.extension().and_then(|value| value.to_str()) != Some("gbrjob"))
        .count();
    if plot_count < layers.len().max(1) {
        anyhow::bail!(
            "Gerber export reported success but produced {plot_count} non-empty plot file(s) for {} requested layer(s) in {}",
            layers.len(),
            staging.path().display()
        );
    }
    publish_verified_files(&files, output_dir, "Gerber").await
}

/// `--output` for a drill export names a *directory*, and some kicad-cli
/// versions decide directory-vs-file by the trailing separator alone. An empty
/// string is left alone so we never hand kicad-cli a bare separator, which
/// would mean the filesystem root. Credit to @anyn99 (#161) for catching this.
fn drill_output_dir_arg(output_dir: &str) -> String {
    let mut arg = output_dir.to_string();
    if !arg.is_empty() && !arg.ends_with(['/', '\\']) {
        arg.push(std::path::MAIN_SEPARATOR);
    }
    arg
}

/// Argument vector for the drill export, factored out so the flags can be
/// asserted without a kicad-cli on the machine.
fn drill_args<'a>(output_dir: &'a str, pcb: &'a str) -> Vec<&'a str> {
    vec![
        "pcb",
        "export",
        "drill",
        // Plated and non-plated holes as separate files. Without this flag
        // KiCad emits ONE `MixedPlating` file in which the NPTH tools are
        // distinguished only by an `#@! TA.AperFunction ... NonPlated`
        // comment — a comment most Excellon readers drop, so the fab plates
        // holes that must stay unplated (connector flanges, mounting holes).
        "--excellon-separate-th",
        "--output",
        output_dir,
        pcb,
    ]
}

/// The `.drl` files in `dir`, sorted.
async fn drill_files_in(dir: &Path) -> Vec<PathBuf> {
    let mut files = Vec::new();
    if let Ok(mut rd) = tokio::fs::read_dir(dir).await {
        while let Ok(Some(entry)) = rd.next_entry().await {
            let path = entry.path();
            if path.extension().and_then(|e| e.to_str()) == Some("drl") {
                files.push(path);
            }
        }
    }
    files.sort();
    files
}

/// KiCAD 10: `pcb export drill --output <dir> <input>`
///
/// `--output` is a **directory**, not a file: kicad-cli names the outputs after
/// the board (`<board>-PTH.drl` and `<board>-NPTH.drl`). Handing it a filename
/// makes KiCad create a *directory* of that name and hide the real drill files
/// one level down.
///
/// Returns the `.drl` files produced, sorted.
pub async fn export_drill(cli: &str, pcb: &Path, output_dir: &Path) -> Result<Vec<PathBuf>> {
    export_drill_with(cli, pcb, output_dir, CliRun::ON_PROJECT).await
}

/// [`export_drill`] with the run the caller chooses: [`CliRun::ON_PRIVATE_COPY`]
/// only for a board that is a private copy, since it changes what a timeout
/// error says about the user's project.
pub(crate) async fn export_drill_with(
    cli: &str,
    pcb: &Path,
    output_dir: &Path,
    run: CliRun,
) -> Result<Vec<PathBuf>> {
    let staging = export_staging_dir(output_dir)?;
    let dir_arg = drill_output_dir_arg(cli_arg(staging.path())?);
    let args = drill_args(&dir_arg, cli_arg(pcb)?);
    run_cli_owned(cli, &args, run.limit(), run.on_private_copy).await?;
    let files = drill_files_in(staging.path()).await;
    if files.is_empty() {
        anyhow::bail!(
            "drill export reported success but produced no .drl files in {}",
            staging.path().display()
        );
    }
    for file in &files {
        verify_nonempty_file(file, "drill").await?;
    }
    publish_verified_files(&files, output_dir, "drill").await
}

fn single_file_pcb_export_args(
    format: &str,
    output: &str,
    layers: &[&str],
    black_and_white: bool,
    pcb: &str,
) -> Result<Vec<String>> {
    // kicad-cli 10 refuses a single-file plot without layers (#465).
    anyhow::ensure!(
        !layers.is_empty(),
        "a PCB {format} plot needs at least one layer"
    );
    let mut args = vec![
        "pcb".to_string(),
        "export".to_string(),
        format.to_string(),
        "--output".to_string(),
        output.to_string(),
        "--mode-single".to_string(),
        "--layers".to_string(),
        layers.join(","),
    ];
    if black_and_white {
        args.push("--black-and-white".to_string());
    }
    args.push(pcb.to_string());
    Ok(args)
}

/// KiCAD 10: `pcb export pdf --output <path> --mode-single --layers <a,b>
/// [--black-and-white] <input>`
pub async fn export_pdf(
    cli: &str,
    pcb: &Path,
    output: &Path,
    layers: &[&str],
    black_and_white: bool,
) -> Result<()> {
    let staging = export_staging_dir(output)?;
    let staged = staging.path().join(
        output
            .file_name()
            .context("PCB PDF output has no file name")?,
    );
    let args = single_file_pcb_export_args(
        "pdf",
        cli_arg(&staged)?,
        layers,
        black_and_white,
        cli_arg(pcb)?,
    )?;
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    run_cli(cli, &args, LONG_TIMEOUT).await?;
    publish_verified_file(&staged, output, "PCB PDF").await?;
    Ok(())
}

/// KiCAD 10: `pcb export svg --output <path> --mode-single --layers <a,b>
/// [--black-and-white] <input>`
pub async fn export_svg_pcb(
    cli: &str,
    pcb: &Path,
    output: &Path,
    layers: &[&str],
    black_and_white: bool,
) -> Result<()> {
    let args = single_file_pcb_export_args(
        "svg",
        cli_arg(output)?,
        layers,
        black_and_white,
        cli_arg(pcb)?,
    )?;
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    run_cli(cli, &args, LONG_TIMEOUT).await?;
    Ok(())
}

/// KiCAD 10: `pcb export <format> --output <path> [--no-unspecified] <input>`
/// Supported 3D formats: step, vrml, glb, brep, stl, ply, stpz, u3d, xao, 3dpdf
fn export_3d_args<'a>(
    pcb: &'a str,
    output: &'a str,
    format: &str,
    include_unspecified: bool,
) -> Result<Vec<&'a str>> {
    let subcommand = match format.to_lowercase().as_str() {
        "step" | "stp" => "step",
        "vrml" | "wrl" => "vrml",
        "glb" | "gltf" => "glb",
        "brep" => "brep",
        "stl" => "stl",
        "ply" => "ply",
        "stpz" => "stpz",
        "u3d" => "u3d",
        "xao" => "xao",
        "3dpdf" | "pdf3d" => "3dpdf",
        other => anyhow::bail!(
            "Unsupported 3D format: '{}'. Supported: step, vrml, glb, brep, stl, ply, stpz, u3d, xao, 3dpdf",
            other
        ),
    };
    let mut args = vec!["pcb", "export", subcommand, "--output", output];
    if !include_unspecified {
        args.push("--no-unspecified");
    }
    args.push(pcb);
    Ok(args)
}

pub async fn export_3d(
    cli: &str,
    pcb: &Path,
    output: &Path,
    format: &str,
    include_unspecified: bool,
) -> Result<()> {
    let args = export_3d_args(cli_arg(pcb)?, cli_arg(output)?, format, include_unspecified)?;
    run_cli(cli, &args, LONG_TIMEOUT).await?;
    Ok(())
}

/// Argument vector for position export, factored out so the public options can
/// be regression-tested without a kicad-cli installation.
fn position_args<'a>(
    output: &'a str,
    pcb: &'a str,
    format: &'a str,
    units: &'a str,
    side: &'a str,
    exclude_dnp: bool,
) -> Vec<&'a str> {
    let mut args = vec![
        "pcb", "export", "pos", "--output", output, "--format", format, "--side", side,
    ];
    // Gerber coordinates have format-defined units; KiCad only accepts this
    // option for its ASCII and CSV position formats.
    if format != "gerber" {
        args.push("--units");
        args.push(units);
    }
    if exclude_dnp {
        args.push("--exclude-dnp");
    }
    args.push(pcb);
    args
}

/// KiCad 10: `pcb export pos --output <path> --format <fmt> --side <side>
/// [--units <units>] [--exclude-dnp] <input>`
///
/// KiCad itself omits footprints carrying `exclude_from_pos_files`; Konnect
/// deliberately leaves that source-of-truth filtering to the exporter rather
/// than trying to post-process CSV and Gerber output differently.
pub async fn export_position_file(
    cli: &str,
    pcb: &Path,
    output: &Path,
    format: &str,
    units: &str,
    side: &str,
) -> Result<()> {
    export_position_file_with_options(
        cli,
        pcb,
        output,
        format,
        units,
        side,
        false,
        CliRun::ON_PROJECT,
    )
    .await
}

/// Export a position file while asking KiCad to omit DNP footprints. Kept
/// crate-private because this policy is currently specific to matched vendor
/// assembly packages, whose board is always a private copy (the JLCPCB
/// snapshot).
pub(crate) async fn export_position_file_excluding_dnp_on_private_copy(
    cli: &str,
    pcb: &Path,
    output: &Path,
    format: &str,
    units: &str,
    side: &str,
) -> Result<()> {
    export_position_file_with_options(
        cli,
        pcb,
        output,
        format,
        units,
        side,
        true,
        CliRun::ON_PRIVATE_COPY,
    )
    .await
}

#[allow(clippy::too_many_arguments)]
async fn export_position_file_with_options(
    cli: &str,
    pcb: &Path,
    output: &Path,
    format: &str,
    units: &str,
    side: &str,
    exclude_dnp: bool,
    run: CliRun,
) -> Result<()> {
    let staging = export_staging_dir(output)?;
    let staged = staging.path().join(
        output
            .file_name()
            .context("position output has no file name")?,
    );
    let args = position_args(
        cli_arg(&staged)?,
        cli_arg(pcb)?,
        format,
        units,
        side,
        exclude_dnp,
    );
    run_cli_owned(cli, &args, run.limit(), run.on_private_copy).await?;
    publish_verified_file(&staged, output, "position file").await?;
    Ok(())
}

/// KiCAD 10: `pcb export ipcd356 --output <path> <input>`
pub async fn export_ipcd356(cli: &str, pcb: &Path, output: &Path) -> Result<()> {
    let args = [
        "pcb",
        "export",
        "ipcd356",
        "--output",
        cli_arg(output)?,
        cli_arg(pcb)?,
    ];
    run_cli(cli, &args, LONG_TIMEOUT).await?;
    Ok(())
}

/// KiCAD 10: `fp upgrade --output <dir> <dir>` on the text of one pre-6.0
/// `(module …)` footprint, returning the modern `(footprint …)` text.
///
/// The user's library is never touched: the text is copied into a private
/// temporary `.pretty` directory and the upgraded copy is read back. A
/// directory, not the file itself, is what `fp upgrade` converts — given a
/// lone `.kicad_mod` it answers "Unable to convert library" (measured on
/// KiCad 10.0.6) — and its output directory must not exist beforehand.
///
/// This is KiCad's own converter, so legacy forms such as the
/// centre/start/angle `fp_arc` are translated by the code that defines them
/// rather than by a second reading of an old grammar here.
pub(crate) async fn upgrade_legacy_footprint(
    cli: &str,
    source: &str,
    entry_name: &str,
) -> Result<String> {
    let staging = tempfile::tempdir().context("could not create a staging directory")?;
    let input = staging.path().join("legacy.pretty");
    let output = staging.path().join("upgraded.pretty");
    std::fs::create_dir(&input)?;
    // The entry name only names the staged file; KiCad reads the footprint
    // from its contents. Anything path-like is replaced so the copy cannot
    // escape the staging directory.
    let file_stem: String = entry_name
        .chars()
        .map(|c| {
            if c.is_alphanumeric() || "-_.".contains(c) {
                c
            } else {
                '_'
            }
        })
        .collect();
    let file_stem = if file_stem.is_empty() {
        "footprint".to_string()
    } else {
        file_stem
    };
    std::fs::write(input.join(format!("{file_stem}.kicad_mod")), source)?;
    let args = [
        "fp",
        "upgrade",
        "--output",
        cli_arg(&output)?,
        cli_arg(&input)?,
    ];
    // The input and output are in a private temporary folder with no
    // project, so a kill past the limit leaves nothing in the user's files.
    run_cli_owned(cli, &args, Duration::from_secs(60), true).await?;
    let mut upgraded = std::fs::read_dir(&output)
        .with_context(|| "kicad-cli fp upgrade reported success but wrote no output directory")?
        .filter_map(|entry| entry.ok().map(|entry| entry.path()))
        .filter(|path| path.extension().is_some_and(|ext| ext == "kicad_mod"))
        .collect::<Vec<_>>();
    if upgraded.len() != 1 {
        anyhow::bail!(
            "kicad-cli fp upgrade wrote {} footprints for one input",
            upgraded.len()
        );
    }
    let text = std::fs::read_to_string(upgraded.remove(0))?;
    let root = copperpour_sexp::parse_sexp(&text)
        .context("kicad-cli fp upgrade wrote a footprint that does not parse")?;
    if root.head() != Some("footprint") {
        anyhow::bail!("kicad-cli fp upgrade did not produce a (footprint …) root");
    }
    Ok(text)
}

/// KiCAD 10: `pcb upgrade --force <board>`, which loads the board and saves it
/// in place through KiCad's own reader and writer, whatever its version
/// (`PCBNEW_JOBS_HANDLER::JobUpgrade`).
pub(crate) async fn resave_board(cli: &str, board: &Path) -> Result<()> {
    let board = cli_arg(board)?;
    // The callers pass a private copy, so a kill past the limit leaves its
    // lock file and partial output out of the user's project. kicad-cli is
    // waited for after the kill; otherwise it keeps the copy open, and on
    // Windows its temporary folder cannot be removed. 120 s: the 85 MB jetson-agx-thor-baseboard demo
    // re-saves in 6.2 s and 6.9 s in two runs (KiCad 10.0.7, measured 2026-11-01).
    run_cli_owned(
        cli,
        &["pcb", "upgrade", "--force", board],
        RESAVE_TIMEOUT,
        true,
    )
    .await?;
    Ok(())
}

/// [`RESAVE_TIMEOUT`] in seconds, for messages.
pub(crate) const RESAVE_TIMEOUT_SECS: u64 = RESAVE_TIMEOUT.as_secs();

/// Limit for [`resave_board`].
const RESAVE_TIMEOUT: Duration = Duration::from_secs(120);

/// KiCAD 10: `pcb export dxf --output <dir> [--layers <csv>] --mode-multi <input>`
///
/// `--layers` takes a single comma-separated value, the same as every PCB
/// exporter (the pdf/svg wrappers used to repeat the flag per layer, which
/// KiCAD 10 rejects — #250). DXF differs in output shape only: one file per
/// requested layer is written into `output_dir` (verified against KiCAD 10.0).
pub async fn export_dxf(cli: &str, pcb: &Path, output_dir: &Path, layers: &[&str]) -> Result<()> {
    let output_str = cli_arg(output_dir)?;
    let pcb_str = cli_arg(pcb)?;
    let layers_csv = layers.join(",");

    let mut args: Vec<&str> = vec!["pcb", "export", "dxf", "--output", output_str];
    if !layers_csv.is_empty() {
        args.push("--layers");
        args.push(&layers_csv);
    }
    args.push("--mode-multi");
    args.push(pcb_str);

    run_cli(cli, &args, LONG_TIMEOUT).await?;
    Ok(())
}

/// KiCAD 10: `pcb export gencad --output <path> <input>`
pub async fn export_gencad(cli: &str, pcb: &Path, output: &Path) -> Result<()> {
    let args = [
        "pcb",
        "export",
        "gencad",
        "--output",
        cli_arg(output)?,
        cli_arg(pcb)?,
    ];
    run_cli(cli, &args, LONG_TIMEOUT).await?;
    Ok(())
}

/// KiCAD 10: `pcb export ipc2581 --output <path> --units <mm|in> [--compress] <input>`
pub async fn export_ipc2581(
    cli: &str,
    pcb: &Path,
    output: &Path,
    units: &str,
    compress: bool,
) -> Result<()> {
    let output_str = cli_arg(output)?;
    let pcb_str = cli_arg(pcb)?;

    let mut args: Vec<&str> = vec![
        "pcb", "export", "ipc2581", "--output", output_str, "--units", units,
    ];
    if compress {
        args.push("--compress");
    }
    args.push(pcb_str);

    run_cli(cli, &args, LONG_TIMEOUT).await?;
    Ok(())
}

/// KiCAD 10: `pcb export odb --output <path> --units <mm|in> --compression <mode> <input>`
/// Compression modes (verified against KiCAD 10.0): `zip`, `none`, `tgz`.
pub async fn export_odb(
    cli: &str,
    pcb: &Path,
    output: &Path,
    units: &str,
    compression: &str,
) -> Result<()> {
    let args = [
        "pcb",
        "export",
        "odb",
        "--output",
        cli_arg(output)?,
        "--units",
        units,
        "--compression",
        compression,
        cli_arg(pcb)?,
    ];
    run_cli(cli, &args, LONG_TIMEOUT).await?;
    Ok(())
}

// ─── Render to image ─────────────────────────────────────────────────────────

/// Render schematic to SVG (no bitmap export in KiCAD 10 CLI).
/// KiCAD 10: `sch export svg --output <dir> <input>`
pub async fn render_schematic_svg(cli: &str, schematic: &Path, output: &Path) -> Result<PathBuf> {
    let output_dir = output.parent().unwrap_or(Path::new("."));
    export_schematic_svg(cli, schematic, output_dir, &SchematicSvgOptions::default()).await
}

/// KiCAD 10: `pcb render --output <path> --width <w> --height <h> <input>`
///
/// `pcb render` is the 3-D renderer and takes **no** `--layers`: passing it
/// makes kicad-cli exit non-zero with `Unknown argument: --layers`, which is
/// how this was broken from 1ec5b81 (2026-07-08) through v0.2.0 and v0.2.1 —
/// every call failed, and nothing tested it. Layer-aware 2-D output is
/// `pcb export svg`, tracked separately.
pub async fn render_pcb_png(
    cli: &str,
    pcb: &Path,
    output: &Path,
    width: u32,
    height: u32,
) -> Result<()> {
    let width_str = width.to_string();
    let height_str = height.to_string();
    let args = vec![
        "pcb",
        "render",
        "--output",
        cli_arg(output)?,
        "--width",
        &width_str,
        "--height",
        &height_str,
        cli_arg(pcb)?,
    ];
    run_cli(cli, &args, LONG_TIMEOUT).await?;
    Ok(())
}

#[cfg(test)]
mod schematic_export_option_tests {
    use super::*;

    #[test]
    fn svg_theme_and_monochrome_flags_reach_kicad() {
        let options = SchematicSvgOptions {
            black_and_white: true,
            theme: Some("Solarized Dark"),
        };
        let args = schematic_svg_args("/out", "/tmp/design.kicad_sch", &options);

        assert!(args.contains(&"--black-and-white"));
        let theme = args
            .iter()
            .position(|argument| *argument == "--theme")
            .map(|index| args[index + 1]);
        assert_eq!(theme, Some("Solarized Dark"));
        assert_eq!(args.last().copied(), Some("/tmp/design.kicad_sch"));
    }

    #[test]
    fn pdf_can_limit_the_export_to_the_root_sheet() {
        let options = SchematicPdfOptions {
            black_and_white: true,
            all_sheets: false,
        };
        let args = schematic_pdf_args("/out/design.pdf", "/tmp/design.kicad_sch", &options);

        assert!(args.contains(&"--black-and-white"));
        let pages = args
            .iter()
            .position(|argument| *argument == "--pages")
            .map(|index| args[index + 1]);
        assert_eq!(pages, Some("1"));
    }

    #[test]
    fn schematic_defaults_leave_kicad_theme_and_page_selection_alone() {
        let svg_options = SchematicSvgOptions::default();
        let svg = schematic_svg_args("/out", "/tmp/design.kicad_sch", &svg_options);
        assert!(!svg.contains(&"--black-and-white"));
        assert!(!svg.contains(&"--theme"));

        let pdf_options = SchematicPdfOptions::default();
        let pdf = schematic_pdf_args("/out/design.pdf", "/tmp/design.kicad_sch", &pdf_options);
        assert!(!pdf.contains(&"--black-and-white"));
        assert!(!pdf.contains(&"--pages"));
    }
}

#[cfg(test)]
mod three_d_export_option_tests {
    use super::*;

    #[test]
    fn unspecified_models_are_excluded_by_default() {
        let args =
            export_3d_args("/tmp/board.kicad_pcb", "/out/board.step", "step", false).unwrap();
        assert!(args.contains(&"--no-unspecified"));
    }

    #[test]
    fn including_unspecified_models_omits_the_exclusion_flag() {
        let args = export_3d_args("/tmp/board.kicad_pcb", "/out/board.wrl", "vrml", true).unwrap();
        assert!(!args.contains(&"--no-unspecified"));
    }
}

#[cfg(test)]
mod pcb_plot_export_tests {
    use super::*;

    #[test]
    fn layers_are_one_comma_separated_argument_for_kicad_10() {
        let args = single_file_pcb_export_args(
            "svg",
            "/out/board.svg",
            &["F.Cu", "F.Paste", "F.SilkS", "Edge.Cuts"],
            false,
            "/tmp/board.kicad_pcb",
        )
        .unwrap();

        assert_eq!(args.iter().filter(|arg| *arg == "--layers").count(), 1);
        let layers = args
            .iter()
            .position(|arg| arg == "--layers")
            .map(|index| args[index + 1].as_str());
        assert_eq!(layers, Some("F.Cu,F.Paste,F.SilkS,Edge.Cuts"));
    }

    #[test]
    fn file_output_uses_single_mode_and_refuses_empty_layers() {
        let args = single_file_pcb_export_args(
            "pdf",
            "/out/board.pdf",
            &["F.Cu"],
            false,
            "/tmp/board.kicad_pcb",
        )
        .unwrap();

        assert!(args.iter().any(|arg| arg == "--mode-single"));
        assert_eq!(
            args.last().map(String::as_str),
            Some("/tmp/board.kicad_pcb")
        );
        assert!(single_file_pcb_export_args(
            "pdf",
            "/out/board.pdf",
            &[],
            false,
            "/tmp/board.kicad_pcb",
        )
        .is_err());
    }

    #[test]
    fn black_and_white_reaches_both_single_file_plotters() {
        for format in ["pdf", "svg"] {
            let args = single_file_pcb_export_args(
                format,
                "/out/board.plot",
                &["F.Cu"],
                true,
                "/tmp/board.kicad_pcb",
            )
            .unwrap();
            assert!(args.iter().any(|argument| argument == "--black-and-white"));
        }
    }

    #[test]
    fn cli_failures_include_stdout_and_stderr_diagnostics() {
        assert_eq!(
            cli_failure_diagnostics(b"Duplicate argument --layers\n", b""),
            "stdout:\nDuplicate argument --layers"
        );
        assert_eq!(
            cli_failure_diagnostics(b"usage text", b"fatal detail"),
            "stdout:\nusage text\nstderr:\nfatal detail"
        );
        assert_eq!(cli_failure_diagnostics(b"", b""), "no diagnostic output");
    }
}

#[cfg(test)]
mod drc_parse_tests {
    use super::*;

    /// Real `kicad-cli pcb drc --format json` output (KiCAD 10.0.0, schema
    /// https://schemas.kicad.org/drc.v1.json), captured from the bundled
    /// `ecc83-pp` demo with its track segments removed so KiCad would actually
    /// report unconnected items. Trimmed to two entries per category; nothing
    /// is reshaped.
    fn real_report() -> serde_json::Value {
        serde_json::from_str(include_str!("../../tests/fixtures/drc_report_kicad10.json")).unwrap()
    }

    /// The whole point of #245: `unconnected_items` is where an unrouted net
    /// is reported, it carries severity `error`, and Konnect read only
    /// `violations` — so this board came back with zero errors.
    #[test]
    fn unconnected_items_are_part_of_the_result() {
        let report = parse_drc_report(&real_report()).unwrap();

        assert_eq!(report.violations.len(), 2);
        assert_eq!(report.unconnected_items.as_ref().unwrap().len(), 2);
        assert_eq!(report.schematic_parity.as_ref().unwrap().len(), 0);
        assert_eq!(report.all().count(), 4);

        // Reading `violations` alone would have said zero.
        assert_eq!(report.error_count(), 2);
        assert!(report
            .unconnected_items
            .as_ref()
            .unwrap()
            .iter()
            .all(|v| v.severity == "error"));
    }

    /// The scoping control for #541: `pcb drc` has its own report writer and
    /// never carried the ÷100 defect, so its coordinates must reach the caller
    /// exactly as KiCad wrote them. This fixture is a real KiCad 10.0.0
    /// report, a version the ERC correction *does* apply to, so a correction
    /// that leaked out of the ERC reader would move these numbers.
    #[test]
    fn drc_coordinates_are_never_rescaled() {
        let raw = real_report();
        let report = parse_drc_report(&raw).unwrap();

        let expected = |index: usize| {
            let pos = &raw["violations"][index]["items"][0]["pos"];
            (pos["x"].as_f64().unwrap(), pos["y"].as_f64().unwrap())
        };
        // Restated from the fixture, which is KiCad's own output: the board's
        // first violation sits at these millimetres.
        assert_eq!(expected(0), (121.285, 136.525));

        for (index, violation) in report.violations.iter().enumerate() {
            let pos = violation.pos.as_ref().expect("items[0].pos");
            assert_eq!((pos.x, pos.y), expected(index));
        }
        for violation in report.all() {
            for item in &violation.items {
                let pos = item.pos.as_ref().expect("every item here has one");
                assert!(
                    pos.x > 1.0 && pos.y > 1.0,
                    "a scaled coordinate would be two orders of magnitude smaller: {pos:?}"
                );
                assert!(
                    item.kicad_reported_pos.is_none(),
                    "withholding is an ERC-only state"
                );
            }
        }
    }

    /// KiCad reports a position per *involved item*, not one per violation.
    /// Reading a top-level `pos` — which the schema has never had — made every
    /// position `null`, and the rule key was dropped entirely, leaving the
    /// caller with prose they cannot act on.
    #[test]
    fn a_violation_carries_its_rule_key_and_a_real_position() {
        let report = parse_drc_report(&real_report()).unwrap();
        let first = &report.violations[0];

        assert!(
            !first.rule.is_empty(),
            "the rule key is what you fix or waive"
        );
        let pos = first
            .pos
            .as_ref()
            .expect("position comes from items[0].pos");
        assert!(pos.x != 0.0 || pos.y != 0.0);

        let unconnected = &report.unconnected_items.as_ref().unwrap()[0];
        assert_eq!(unconnected.rule, "unconnected_items");
        assert!(unconnected.pos.is_some());
    }

    /// `unconnected_items` says "Missing connection between items" and nothing
    /// else; the pads and the net live in the items, so dropping them left the
    /// caller with "something, somewhere, is unrouted".
    #[test]
    fn a_violation_keeps_every_item_it_names() {
        let report = parse_drc_report(&real_report()).unwrap();
        let unconnected = &report.unconnected_items.as_ref().unwrap()[0];

        assert_eq!(unconnected.description, "Missing connection between items");
        assert_eq!(unconnected.items.len(), 2);
        assert_eq!(
            unconnected.items[0].description,
            "PTH pad 1 [Net-(P3-P1)] of C1"
        );
        assert_eq!(
            unconnected.items[1].description,
            "PTH pad 1 [Net-(P3-P1)] of P3"
        );
        assert!(unconnected.items.iter().all(|item| item.uuid.is_some()));
        assert!(unconnected.items.iter().all(|item| item.pos.is_some()));

        // The violation's own position stays the first item's.
        let pos = unconnected.pos.as_ref().unwrap();
        let first = unconnected.items[0].pos.as_ref().unwrap();
        assert_eq!((pos.x, pos.y), (first.x, first.y));
    }

    /// The two `silk_edge_clearance` violations share a severity, a rule, a
    /// description and a first-item position. Without the items they serialise
    /// identically, and a caller cannot tell there are two problems.
    #[test]
    fn two_violations_alike_but_for_their_items_stay_distinguishable() {
        let report = parse_drc_report(&real_report()).unwrap();
        let (first, second) = (&report.violations[0], &report.violations[1]);

        assert_eq!(first.rule, second.rule);
        assert_eq!(first.description, second.description);
        assert_eq!(
            serde_json::to_value(&first.items[0]).unwrap(),
            serde_json::to_value(&second.items[0]).unwrap()
        );
        assert_ne!(
            serde_json::to_value(first).unwrap(),
            serde_json::to_value(second).unwrap(),
            "two different problems must not serialise byte-identically"
        );
    }

    /// A report missing `violations` is not a DRC report. Defaulting it to an
    /// empty list renders as a clean board, which is the failure this change
    /// exists to remove.
    #[test]
    fn a_report_without_violations_is_an_error_not_a_clean_board() {
        let error = parse_drc_report(&serde_json::json!({ "source": "x.kicad_pcb" }))
            .expect_err("a report with no violations array is not a result");
        assert!(format!("{error:#}").contains("violations"));
    }

    /// A kicad-cli that does not report a category must read as `None`, never
    /// as zero: "none found" and "never asked" are different answers, and only
    /// one of them justifies calling a board clean.
    #[test]
    fn an_unreported_category_is_absent_not_zero() {
        let report = parse_drc_report(&serde_json::json!({ "violations": [] })).unwrap();
        assert!(report.unconnected_items.is_none());
        assert!(report.schematic_parity.is_none());
        assert_eq!(
            report.missing_categories(),
            vec!["unconnected_items", "schematic_parity"]
        );
    }

    /// #516: the parity test is opt-in on the kicad-cli side. Without the flag
    /// KiCad writes the key as an empty array, which #245's parser correctly
    /// read as a checked zero — so the flag must be on every invocation, and
    /// this pins it at the argv level, where it disappeared.
    #[test]
    fn drc_always_asks_kicad_for_schematic_parity() {
        for refill in [false, true] {
            let args = drc_args("/out/board.drc.json", refill, "/in/board.kicad_pcb");
            let flag = args
                .iter()
                .position(|argument| *argument == "--schematic-parity")
                .expect("--schematic-parity is sent");
            // Flags before the positional input file, as kicad-cli expects.
            assert_eq!(args.last(), Some(&"/in/board.kicad_pcb"));
            assert!(flag < args.len() - 1);
            assert_eq!(args.contains(&"--refill-zones"), refill);
            assert_eq!(&args[..2], ["pcb", "drc"]);
        }
    }

    const NOT_RUN_STDERR: &str = "Failed to fetch schematic netlist for parity tests.\n\
                                   Schematic parity tests require a fully annotated schematic.\n";

    /// Measured on KiCad 10: no root schematic for the board's project → exit
    /// 0, this stderr, `"schematic_parity": []`. It must come back as "not
    /// checked", with KiCad's statement and the root it would have read.
    #[test]
    fn kicads_parity_not_run_statement_makes_an_empty_array_unchecked() {
        let mut report = parse_drc_report(&real_report()).unwrap();
        assert_eq!(report.schematic_parity.as_ref().map(Vec::len), Some(0));
        let pcb = Path::new("/nowhere/lone.kicad_pcb");

        apply_parity_evidence(&mut report, NOT_RUN_STDERR, pcb);

        assert!(report.schematic_parity.is_none());
        assert!(report.missing_categories().contains(&"schematic_parity"));
        let reason = report.schematic_parity_diagnostic.as_deref().unwrap();
        assert!(reason.contains(PARITY_NOT_RUN), "{reason}");
        assert!(reason.contains("lone.kicad_sch"), "{reason}");
        assert!(reason.contains("does not exist"), "{reason}");
        // The other categories are untouched.
        assert_eq!(report.violations.len(), 2);
        assert_eq!(report.unconnected_items.as_ref().map(Vec::len), Some(2));
    }

    /// A non-empty array is KiCad's evidence and survives whatever the lookup
    /// says — even a stderr that claims the test did not run.
    #[test]
    fn a_non_empty_parity_array_is_kept_whatever_the_lookup_says() {
        let mut raw = real_report();
        raw["schematic_parity"] = raw["violations"].clone();
        let mut report = parse_drc_report(&raw).unwrap();
        assert_eq!(report.schematic_parity.as_ref().map(Vec::len), Some(2));

        apply_parity_evidence(
            &mut report,
            NOT_RUN_STDERR,
            Path::new("/nowhere/lone.kicad_pcb"),
        );

        assert_eq!(report.schematic_parity.as_ref().map(Vec::len), Some(2));
        assert!(report.schematic_parity_diagnostic.is_none());
        assert!(!report.missing_categories().contains(&"schematic_parity"));
    }

    /// Silence only permits a checked zero when the exact root is present.
    #[test]
    fn a_silent_empty_parity_array_with_its_root_present_is_a_checked_zero() {
        let mut report = parse_drc_report(&real_report()).unwrap();

        let tmp = tempfile::tempdir().unwrap();
        let pcb = tmp.path().join("board.kicad_pcb");
        std::fs::write(pcb.with_extension("kicad_sch"), "(kicad_sch)").unwrap();
        apply_parity_evidence(&mut report, "", &pcb);

        assert_eq!(report.schematic_parity.as_ref().map(Vec::len), Some(0));
        assert!(report.schematic_parity_diagnostic.is_none());
    }

    /// KiCad's reporter may write the not-run message to stdout instead of
    /// stderr. `run_drc` must recognise it there too, even with a root
    /// schematic beside the board (where the file check alone would accept
    /// the empty array as a checked zero).
    #[cfg(unix)]
    #[tokio::test]
    async fn the_not_run_message_on_stdout_also_withholds_parity() {
        let tmp = tempfile::tempdir().unwrap();
        let pcb = tmp.path().join("board.kicad_pcb");
        std::fs::write(&pcb, "(kicad_pcb)").unwrap();
        std::fs::write(pcb.with_extension("kicad_sch"), "(kicad_sch)").unwrap();
        let prepared = tmp.path().join("prepared.json");
        std::fs::write(&prepared, real_report().to_string()).unwrap();
        let cli = test_support::write_script(
            tmp.path(),
            "fake-kicad-cli",
            &format!(
                "#!/bin/sh\nwhile [ \"$#\" -gt 0 ]; do\n  if [ \"$1\" = \"--output\" ]; then\n    \
                 shift\n    cp \"{}\" \"$1\"\n  fi\n  shift\ndone\nprintf '%s\\n' \"{PARITY_NOT_RUN}\"\nexit 0\n",
                prepared.display()
            ),
            "@echo off\r\nexit /b 1\r\n",
        );

        let report = run_drc(cli.to_str().unwrap(), &pcb, false).await.unwrap();

        assert!(report.schematic_parity.is_none(), "{report:?}");
        let reason = report.schematic_parity_diagnostic.as_deref().unwrap();
        assert!(reason.contains(PARITY_NOT_RUN), "{reason}");
    }

    /// Native 10.0.7 also emits [] without a diagnostic for a missing root.
    #[test]
    fn a_silent_empty_parity_array_without_root_stays_unknown() {
        let tmp = tempfile::tempdir().unwrap();
        let pcb = tmp.path().join("board.kicad_pcb");
        let mut report = parse_drc_report(&real_report()).unwrap();
        apply_parity_evidence(&mut report, "", &pcb);
        assert!(report.schematic_parity.is_none());
        let reason = report.schematic_parity_diagnostic.as_deref().unwrap();
        assert!(reason.contains("root schematic is unavailable"), "{reason}");
        assert!(reason.contains("does not exist"), "{reason}");
        assert_eq!(report.unconnected_items.as_ref().map(Vec::len), Some(2));
        assert_eq!(report.violations.len(), 2);
    }

    /// Bounded live CLI acceptance. Does not exercise SES import/undo or IPC.
    ///
    /// The fixture boards are not in this repository: they were made by the
    /// contributor (halthinks, 2026-10-20) and kept outside it. To run, set
    /// `KONNECT_NATIVE_FIXTURES` to a directory holding the subdirectories
    /// named below, each with a `fixture.kicad_pcb`, and `KONNECT_NATIVE_CLI`
    /// to kicad-cli 10.0.7. The `KONNECT_` prefix matches the other live-test
    /// variables (`KONNECT_LIVE_*`).
    #[tokio::test]
    #[ignore = "requires KiCad 10.0.7 and retained independent native fixtures"]
    async fn native_independent_drc_controls() {
        let root = PathBuf::from(
            std::env::var("KONNECT_NATIVE_FIXTURES")
                .expect("set KONNECT_NATIVE_FIXTURES to the native fixture directory"),
        );
        let cli = std::env::var("KONNECT_NATIVE_CLI")
            .expect("set KONNECT_NATIVE_CLI to a kicad-cli 10.0.7 executable");
        for case in ["mechanical-positive", "routed-probes"] {
            let report = run_drc(&cli, &root.join(case).join("fixture.kicad_pcb"), false)
                .await
                .unwrap();
            assert!(report.missing_categories().is_empty(), "{case}: {report:?}");
            assert!(report.all().next().is_none(), "{case}: {report:?}");
        }
        let report = run_drc(
            &cli,
            &root.join("unconnected-probes/fixture.kicad_pcb"),
            false,
        )
        .await
        .unwrap();
        assert_eq!(report.unconnected_items.as_ref().map(Vec::len), Some(1));
        assert!(report.violations.is_empty());
        let report = run_drc(&cli, &root.join("parity-mismatch/fixture.kicad_pcb"), false)
            .await
            .unwrap();
        assert!(!report.schematic_parity.as_ref().unwrap().is_empty());
        for case in ["missing-schematic", "missing-project-and-schematic"] {
            let report = run_drc(&cli, &root.join(case).join("fixture.kicad_pcb"), false)
                .await
                .unwrap();
            assert!(report.schematic_parity.is_none(), "{case}: {report:?}");
            assert!(report.schematic_parity_diagnostic.is_some());
        }
    }

    /// A kicad-cli that never reported the category stays "not reported" and
    /// gains no diagnostic claiming a schematic was missing.
    #[test]
    fn a_missing_parity_category_is_left_alone() {
        let mut report = parse_drc_report(&serde_json::json!({ "violations": [] })).unwrap();

        apply_parity_evidence(&mut report, NOT_RUN_STDERR, Path::new("/x/board.kicad_pcb"));

        assert!(report.schematic_parity.is_none());
        assert!(report.schematic_parity_diagnostic.is_none());
    }

    /// The root the parity test reads is the board's own project's, through
    /// the project↔root stem relation; a project of another name beside the
    /// board is not it (measured: KiCad does not consult it).
    #[test]
    fn the_parity_root_is_the_boards_own_project_root() {
        let tmp = tempfile::tempdir().unwrap();
        let board = tmp.path().join("ecc83-pp.kicad_pcb");
        std::fs::write(&board, "(kicad_pcb)").unwrap();
        std::fs::write(tmp.path().join("ecc83-pp.kicad_pro"), "{}").unwrap();
        std::fs::write(tmp.path().join("ecc83-pp.kicad_sch"), "(kicad_sch)").unwrap();
        std::fs::write(tmp.path().join("other.kicad_pro"), "{}").unwrap();
        std::fs::write(tmp.path().join("other.kicad_sch"), "(kicad_sch)").unwrap();

        let root = parity_root_schematic(&board);
        assert_eq!(root, tmp.path().join("ecc83-pp.kicad_sch"));
        assert!(root.is_file());

        let renamed = tmp.path().join("renamed.kicad_pcb");
        let root = parity_root_schematic(&renamed);
        assert_eq!(root, tmp.path().join("renamed.kicad_sch"));
        assert!(
            !root.is_file(),
            "another project's root is not this board's"
        );
    }

    /// The ecc83 demo with every track removed, so kicad-cli reports its
    /// unconnected items at "error". With the project set to "ignore", the
    /// runner reports the same count from its second run, as waived
    /// warnings, and the project folder gains no file from that run.
    ///
    ///     KICAD_DEMOS=... cargo test -p copperpour-core --lib drc_parse_tests::live -- --ignored
    #[tokio::test]
    #[ignore = "needs a real kicad-cli and the bundled KiCad demos"]
    async fn live_waived_unconnected_items_are_counted() {
        let cli = std::env::var("KICAD_CLI").unwrap_or_else(|_| "kicad-cli".to_string());
        let demos = std::env::var("KICAD_DEMOS")
            .unwrap_or_else(|_| "C:/KiCad/10.0/share/kicad/demos".to_string());
        let demo = Path::new(&demos).join("ecc83");
        let tmp = tempfile::tempdir().unwrap();
        let board = tmp.path().join("ecc83-pp.kicad_pcb");
        // Every top-level `(segment …)` form removed, by parenthesis depth.
        let text = std::fs::read_to_string(demo.join("ecc83-pp.kicad_pcb")).unwrap();
        let mut kept = String::with_capacity(text.len());
        let mut rest = text.as_str();
        while let Some(at) = rest.find("(segment") {
            kept.push_str(&rest[..at]);
            let mut depth = 0usize;
            let mut end = rest.len();
            for (index, byte) in rest.bytes().enumerate().skip(at) {
                match byte {
                    b'(' => depth += 1,
                    b')' => {
                        depth -= 1;
                        if depth == 0 {
                            end = index + 1;
                            break;
                        }
                    }
                    _ => {}
                }
            }
            rest = &rest[end..];
        }
        kept.push_str(rest);
        std::fs::write(&board, kept).unwrap();
        let pro = std::fs::read_to_string(demo.join("ecc83-pp.kicad_pro")).unwrap();
        let mut project: serde_json::Value = serde_json::from_str(&pro).unwrap();
        let set = |project: &mut serde_json::Value, severity: &str| {
            project["board"]["design_settings"]["rule_severities"]["unconnected_items"] =
                serde_json::json!(severity);
        };
        set(&mut project, "error");
        std::fs::write(board.with_extension("kicad_pro"), project.to_string()).unwrap();
        let at_error = run_drc(&cli, &board, false).await.unwrap();
        let expected = at_error.unconnected_items.as_ref().unwrap().len();
        assert!(expected > 0, "the stripped board has unrouted connections");

        set(&mut project, "ignore");
        std::fs::write(board.with_extension("kicad_pro"), project.to_string()).unwrap();
        let before: Vec<_> = std::fs::read_dir(tmp.path())
            .unwrap()
            .flatten()
            .map(|e| e.file_name())
            .collect();
        let waived = run_drc(&cli, &board, false).await.unwrap();
        let items = waived
            .unconnected_items
            .as_ref()
            .expect("a count from the second run");
        assert_eq!(items.len(), expected);
        assert!(items.iter().all(|item| item.severity == "warning"));
        assert!(waived.unconnected_items_waiver.is_some());
        let after: Vec<_> = std::fs::read_dir(tmp.path())
            .unwrap()
            .flatten()
            .map(|e| e.file_name())
            .collect();
        assert_eq!(
            before.len(),
            after.len(),
            "the second run wrote beside the board"
        );

        // The routed board with a rule that stops zones connecting to pads,
        // checked with zones refilled: the rules file must reach the second
        // run (6 against 0 without it, measured in review 1).
        let routed = tmp.path().join("routed");
        std::fs::create_dir(&routed).unwrap();
        let board = routed.join("ecc83-pp.kicad_pcb");
        std::fs::copy(demo.join("ecc83-pp.kicad_pcb"), &board).unwrap();
        std::fs::write(
            board.with_extension("kicad_dru"),
            r#"(version 1)
(rule no_pad_zones (constraint zone_connection none) (condition "A.Type == 'Pad'"))
"#,
        )
        .unwrap();
        set(&mut project, "error");
        std::fs::write(board.with_extension("kicad_pro"), project.to_string()).unwrap();
        let at_error = run_drc(&cli, &board, true).await.unwrap();
        let expected = at_error.unconnected_items.as_ref().unwrap().len();
        assert!(
            expected > 0,
            "the rule leaves pads unconnected after the refill"
        );
        set(&mut project, "ignore");
        std::fs::write(board.with_extension("kicad_pro"), project.to_string()).unwrap();
        let waived = run_drc(&cli, &board, true).await.unwrap();
        assert_eq!(
            waived.unconnected_items.as_ref().map(Vec::len),
            Some(expected)
        );

        // Three of the stripped board's items listed in the project's DRC
        // exclusions, with a comment, in KiCad's form ([key, comment]): they
        // are reported apart, and the open count drops by three. The key is
        // built from the first item's position and the first two UUIDs; it
        // matches these ecc83 items, but review 2 found 12 of 499 items on a
        // stripped cm5_minima it did not match (cause not established), so
        // the test does not rely on it beyond this board.
        let stripped = tmp.path().join("ecc83-pp.kicad_pcb");
        set(&mut project, "error");
        std::fs::write(stripped.with_extension("kicad_pro"), project.to_string()).unwrap();
        let at_error = run_drc(&cli, &stripped, false).await.unwrap();
        let open = at_error.unconnected_items.clone().unwrap();
        let keys: Vec<serde_json::Value> = open
            .iter()
            .take(3)
            .map(|item| {
                let pos = item.pos.unwrap();
                let ids: Vec<&str> = item
                    .items
                    .iter()
                    .filter_map(|i| i.uuid.as_deref())
                    .collect();
                serde_json::json!([
                    format!(
                        "unconnected_items|{}|{}|{}|{}",
                        (pos.x * 1e6).round() as i64,
                        (pos.y * 1e6).round() as i64,
                        ids.first().copied().unwrap_or(""),
                        ids.get(1).copied().unwrap_or("")
                    ),
                    "intended"
                ])
            })
            .collect();
        project["board"]["design_settings"]["drc_exclusions"] = serde_json::json!(keys);
        std::fs::write(stripped.with_extension("kicad_pro"), project.to_string()).unwrap();
        let excluded = run_drc(&cli, &stripped, false).await.unwrap();
        assert_eq!(
            excluded.unconnected_items.as_ref().map(Vec::len),
            Some(open.len() - 3)
        );
        assert_eq!(excluded.excluded.len(), 3, "{:?}", excluded.excluded);
        assert!(excluded
            .excluded
            .iter()
            .all(|item| item.exclusion_comment.as_deref() == Some("intended")));
        // kicad-cli's list of skipped checks is read: KiCad 10.0.8 ignores
        // `track_not_centered_on_via` by default.
        assert!(excluded
            .ignored_checks
            .iter()
            .flatten()
            .any(|check| check.key == "track_not_centered_on_via"));
        // Excluded findings get the same ownership pass as open ones.
        assert!(excluded
            .excluded
            .iter()
            .flat_map(|finding| &finding.items)
            .all(|item| item.ownership_status.is_some()));
    }

    /// Live, against KiCad's own ecc83 demo: with its schematic beside the
    /// board the parity test reports real `footprint_symbol_mismatch` items
    /// (six on KiCad 10.0), and the same board copied alone reports the
    /// category as unchecked, not zero.
    ///
    ///     KICAD_CLI=C:/KiCad/10.0/bin/kicad-cli.exe \
    ///     KICAD_DEMOS=C:/KiCad/10.0/share/kicad/demos \
    ///     cargo test -p copperpour-core --lib drc_parse_tests::live -- --ignored --nocapture
    #[tokio::test]
    #[ignore = "needs a real kicad-cli and the bundled KiCad demos"]
    async fn live_parity_is_checked_when_the_schematic_is_beside_the_board() {
        let cli = std::env::var("KICAD_CLI").unwrap_or_else(|_| "kicad-cli".to_string());
        let demos = std::env::var("KICAD_DEMOS")
            .unwrap_or_else(|_| "C:/KiCad/10.0/share/kicad/demos".to_string());
        let demo = Path::new(&demos).join("ecc83");
        let tmp = tempfile::tempdir().unwrap();

        let with_sch = tmp.path().join("with_sch");
        std::fs::create_dir(&with_sch).unwrap();
        for name in [
            "ecc83-pp.kicad_pcb",
            "ecc83-pp.kicad_sch",
            "ecc83-pp.kicad_pro",
            "ecc83-pp.kicad_sym",
            "fp-lib-table",
        ] {
            std::fs::copy(demo.join(name), with_sch.join(name)).unwrap();
        }
        let report = run_drc(&cli, &with_sch.join("ecc83-pp.kicad_pcb"), false)
            .await
            .expect("kicad-cli pcb drc on the demo with its schematic");
        let parity = report.schematic_parity.as_ref().expect("parity checked");
        assert!(!parity.is_empty(), "KiCad's own demo has parity findings");
        assert!(parity.iter().any(|v| v.rule == "footprint_symbol_mismatch"));
        assert!(report.schematic_parity_diagnostic.is_none());

        let lone = tmp.path().join("lone");
        std::fs::create_dir(&lone).unwrap();
        std::fs::copy(
            demo.join("ecc83-pp.kicad_pcb"),
            lone.join("ecc83-pp.kicad_pcb"),
        )
        .unwrap();
        let report = run_drc(&cli, &lone.join("ecc83-pp.kicad_pcb"), false)
            .await
            .expect("kicad-cli pcb drc on the lone board");
        assert!(report.schematic_parity.is_none());
        assert!(report.missing_categories().contains(&"schematic_parity"));
        // KiCad 10.0.7 gives no message for a lone board (exit 0, empty
        // array); earlier releases print PARITY_NOT_RUN. Either way the
        // parity result must be withheld with a diagnostic.
        assert!(report
            .schematic_parity_diagnostic
            .as_deref()
            .is_some_and(|reason| reason.contains(PARITY_NOT_RUN)
                || reason.contains("root schematic is unavailable")));

        // A project of another name beside the board is not consulted.
        let renamed = tmp.path().join("renamed");
        std::fs::create_dir(&renamed).unwrap();
        for name in [
            "ecc83-pp.kicad_pro",
            "ecc83-pp.kicad_sch",
            "ecc83-pp.kicad_sym",
            "fp-lib-table",
        ] {
            std::fs::copy(demo.join(name), renamed.join(name)).unwrap();
        }
        std::fs::copy(
            demo.join("ecc83-pp.kicad_pcb"),
            renamed.join("other.kicad_pcb"),
        )
        .unwrap();
        let report = run_drc(&cli, &renamed.join("other.kicad_pcb"), false)
            .await
            .expect("kicad-cli pcb drc on the renamed board");
        assert!(report.schematic_parity.is_none());
        assert!(report
            .schematic_parity_diagnostic
            .as_deref()
            .is_some_and(|reason| reason.contains("other.kicad_sch")));
    }
}

#[cfg(test)]
mod erc_parse_tests {
    use super::*;

    fn erc_cli(
        dir: &Path,
        stem: &str,
        observed_path: &Path,
        report: Option<&str>,
        exit_code: i32,
    ) -> PathBuf {
        let observed = observed_path.display();
        let unix_report = report
            .map(|contents| format!("printf '%s' '{contents}' > \"$4\"\n"))
            .unwrap_or_default();
        let windows_report = report
            .map(|contents| format!("> \"%~4\" echo {contents}\r\n"))
            .unwrap_or_default();
        test_support::write_script(
            dir,
            stem,
            &format!(
                "#!/bin/sh\nprintf '%s' \"$4\" > \"{observed}\"\n{unix_report}exit {exit_code}\n"
            ),
            &format!(
                "@echo off\r\n> \"{observed}\" echo %~4\r\n{windows_report}exit /b {exit_code}\r\n"
            ),
        )
    }

    /// A report kicad-cli could write for a schematic with nothing wrong.
    /// No character in it is special to `cmd.exe`'s `echo`.
    const CLEAN_REPORT: &str = r#"{"sheets":[{"path":"/","violations":[]}]}"#;

    fn assert_empty(directory: &Path) {
        assert_eq!(
            std::fs::read_dir(directory).unwrap().count(),
            0,
            "temporary ERC directory should contain no artifacts"
        );
    }

    /// Shape produced by `kicad-cli sch erc --format json` (KiCAD 10.0.3,
    /// schema https://schemas.kicad.org/erc.v1.json), trimmed to the fields
    /// the parser touches. Captured from a real run on a 2-resistor divider.
    fn real_report() -> serde_json::Value {
        serde_json::json!({
            "$schema": "https://schemas.kicad.org/erc.v1.json",
            "coordinate_units": "mm",
            "kicad_version": "10.0.3",
            "sheets": [
                {
                    "path": "/",
                    "uuid_path": "/14ad3364-2bf7-4e0f-ab6e-27bd0021e859",
                    "violations": [
                        {
                            "description": "Pin not connected",
                            "items": [
                                {
                                    "description": "Symbol R1 Pin 1 [Passive, Line]",
                                    "pos": { "x": 1.0033, "y": 0.762 },
                                    "uuid": "bf26e4e8-972e-4f6c-8144-fe6b3fdd68ad"
                                }
                            ],
                            "severity": "error",
                            "type": "pin_not_connected"
                        },
                        {
                            "description": "Pin not connected",
                            "items": [
                                {
                                    "description": "Symbol R2 Pin 2 [Passive, Line]",
                                    "pos": { "x": 1.0033, "y": 1.143 },
                                    "uuid": "da98d3c5-aa74-4df3-8151-0d6e1e166975"
                                }
                            ],
                            "severity": "warning",
                            "type": "pin_not_connected"
                        },
                        {
                            "description": "Pins of type Power output and Power output are connected",
                            "items": [
                                {
                                    "description": "Symbol #PWR031 Pin 1 [Power output, Line]",
                                    "pos": { "x": 1.4351, "y": 0.889 },
                                    "uuid": "0f7ec4d9-8a03-4a2f-8f9c-3d8f3f4e1c22"
                                },
                                {
                                    "description": "Symbol U2 Pin 5 [VOUT, Power output, Line]",
                                    "pos": { "x": 1.6002, "y": 1.016 },
                                    "uuid": "5b6a1f42-2c17-4f0b-9a6e-8c3f7d21e0a4"
                                }
                            ],
                            "severity": "error",
                            "type": "pin_to_pin"
                        }
                    ]
                }
            ]
        })
    }

    #[tokio::test]
    async fn erc_report_never_touches_the_project_directory() {
        let project = tempfile::tempdir().unwrap();
        let scratch = tempfile::tempdir().unwrap();
        let control = tempfile::tempdir().unwrap();
        let schematic = project.path().join("clock.kicad_sch");
        let legacy_report = schematic.with_extension("erc.json");
        std::fs::write(&schematic, "(kicad_sch)").unwrap();
        std::fs::write(&legacy_report, b"user-owned report").unwrap();

        let observed = control.path().join("observed.txt");
        let cli = erc_cli(
            control.path(),
            "erc-success",
            &observed,
            Some(CLEAN_REPORT),
            0,
        );

        #[cfg(unix)]
        let original_permissions = {
            use std::os::unix::fs::PermissionsExt;
            let original = std::fs::metadata(project.path()).unwrap().permissions();
            let mut read_only = original.clone();
            read_only.set_mode(0o555);
            std::fs::set_permissions(project.path(), read_only).unwrap();
            original
        };

        let result =
            run_erc_with_temp_root(cli.to_str().unwrap(), &schematic, Some(scratch.path())).await;

        #[cfg(unix)]
        std::fs::set_permissions(project.path(), original_permissions).unwrap();

        assert!(result.unwrap().violations.is_empty());
        assert_eq!(std::fs::read(&legacy_report).unwrap(), b"user-owned report");
        let report_path = PathBuf::from(std::fs::read_to_string(observed).unwrap().trim());
        assert!(report_path.starts_with(scratch.path()));
        assert_ne!(report_path.parent(), Some(project.path()));
        assert!(!report_path.exists(), "temporary report should be removed");
        assert_empty(scratch.path());
    }

    #[tokio::test]
    async fn concurrent_erc_runs_use_distinct_report_paths() {
        let project = tempfile::tempdir().unwrap();
        let scratch = tempfile::tempdir().unwrap();
        let control = tempfile::tempdir().unwrap();
        let schematic = project.path().join("clock.kicad_sch");
        std::fs::write(&schematic, "(kicad_sch)").unwrap();

        let observed_a = control.path().join("observed-a.txt");
        let observed_b = control.path().join("observed-b.txt");
        let cli_a = erc_cli(control.path(), "erc-a", &observed_a, Some(CLEAN_REPORT), 0);
        let cli_b = erc_cli(control.path(), "erc-b", &observed_b, Some(CLEAN_REPORT), 0);

        let (result_a, result_b) = tokio::join!(
            run_erc_with_temp_root(cli_a.to_str().unwrap(), &schematic, Some(scratch.path())),
            run_erc_with_temp_root(cli_b.to_str().unwrap(), &schematic, Some(scratch.path()))
        );
        result_a.unwrap();
        result_b.unwrap();

        let path_a = PathBuf::from(std::fs::read_to_string(observed_a).unwrap().trim());
        let path_b = PathBuf::from(std::fs::read_to_string(observed_b).unwrap().trim());
        assert_ne!(path_a, path_b);
        assert!(path_a.starts_with(scratch.path()));
        assert!(path_b.starts_with(scratch.path()));
        assert_empty(scratch.path());
    }

    #[tokio::test]
    async fn temporary_report_is_cleaned_after_cli_and_parse_failures() {
        let project = tempfile::tempdir().unwrap();
        let scratch = tempfile::tempdir().unwrap();
        let control = tempfile::tempdir().unwrap();
        let schematic = project.path().join("clock.kicad_sch");
        std::fs::write(&schematic, "(kicad_sch)").unwrap();

        let failed_cli = erc_cli(
            control.path(),
            "erc-fails",
            &control.path().join("failed-path.txt"),
            None,
            7,
        );
        run_erc_with_temp_root(
            failed_cli.to_str().unwrap(),
            &schematic,
            Some(scratch.path()),
        )
        .await
        .expect_err("CLI failure must be returned");
        assert_empty(scratch.path());

        let malformed_cli = erc_cli(
            control.path(),
            "erc-malformed",
            &control.path().join("malformed-path.txt"),
            Some("not-json"),
            0,
        );
        run_erc_with_temp_root(
            malformed_cli.to_str().unwrap(),
            &schematic,
            Some(scratch.path()),
        )
        .await
        .expect_err("malformed report must be returned");
        assert_empty(scratch.path());
    }

    #[test]
    fn parses_violations_nested_under_sheets() {
        let violations = parse_erc_json(&real_report()).unwrap().violations;
        assert_eq!(
            violations.len(),
            3,
            "must flatten sheets[].violations — a top-level 'violations' key does not exist in ERC reports"
        );
        assert_eq!(violations[0].severity, "error");
        assert!(violations[0].description.contains("Pin not connected"));
        assert!(
            violations[0].description.contains("R1"),
            "description should name the offending item"
        );
        assert_eq!(violations[0].sheet.as_deref(), Some("/"));
        let pos = violations[0].items[0].pos.as_ref().expect("item position");
        // 1.0033 in the report; the fixture was written by KiCad 10.0.3, which
        // is inside the scaled range, so the sheet position is 100.33 mm.
        assert!((pos.x - 100.33).abs() < 1e-9);
        assert_eq!(violations[1].severity, "warning");
    }

    /// A `pin_to_pin` violation names both conflicting pins, and the second is
    /// regularly the one that explains the first — here the regulator output
    /// that makes the `PWR_FLAG` redundant. Keeping only `items[0]` sent the
    /// caller back to `kicad-cli` by hand.
    #[test]
    fn every_item_of_a_violation_survives() {
        let conflict = &parse_erc_json(&real_report()).unwrap().violations[2];
        assert_eq!(conflict.items.len(), 2);
        assert!(conflict.items[0].description.contains("#PWR031"));
        let explains = &conflict.items[1];
        assert!(explains.description.contains("U2 Pin 5"));
        assert!((explains.pos.as_ref().expect("item position").y - 101.6).abs() < 1e-9);
        assert_eq!(
            explains.uuid.as_deref(),
            Some("5b6a1f42-2c17-4f0b-9a6e-8c3f7d21e0a4")
        );
    }

    /// `type` is the addressable key; `description` beside it is prose.
    #[test]
    fn violations_carry_kicads_rule_key() {
        let violations = parse_erc_json(&real_report()).unwrap().violations;
        assert_eq!(violations[0].rule, "pin_not_connected");
        assert_eq!(violations[2].rule, "pin_to_pin");
    }

    /// The violation description predates `items` and callers read it, so a
    /// second item must not change what it says.
    #[test]
    fn the_description_still_names_the_first_item_only() {
        let conflict = &parse_erc_json(&real_report()).unwrap().violations[2];
        assert!(conflict.description.contains("#PWR031"));
        assert!(!conflict.description.contains("U2"));
    }

    /// KiCad omits `pos` and `uuid` on some item kinds; that must not drop the
    /// item, whose description is still the only thing naming the offender.
    #[test]
    fn an_item_without_a_position_is_still_reported() {
        let violations = parse_erc_json(&serde_json::json!({
            "kicad_version": "10.0.6",
            "sheets": [{
                "path": "/",
                "violations": [{
                    "description": "Label not connected",
                    "items": [{ "description": "Label VIN" }],
                    "severity": "warning",
                    "type": "label_dangling"
                }]
            }]
        }))
        .unwrap()
        .violations;
        assert_eq!(violations[0].items.len(), 1);
        assert!(violations[0].items[0].pos.is_none());
        assert!(violations[0].items[0].uuid.is_none());
        assert!(violations[0].description.contains("Label VIN"));
    }

    /// KiCad 10.0.6's own ERC JSON for the committed `single_pin_nets`
    /// hierarchy, and — the oracle — its own *text* report of the same run,
    /// whose coordinates were never affected. Provenance and the item table
    /// are in `erc_coordinate_scale.README.md`.
    const AFFECTED_REPORT: &str =
        include_str!("../../tests/fixtures/erc_coordinate_scale_kicad10_0_6.json");
    const AFFECTED_TEXT_REPORT: &str =
        include_str!("../../tests/fixtures/erc_coordinate_scale_kicad10_0_6.rpt");
    /// A KiCad carrying the upstream fix writing the same hierarchy: its JSON
    /// report, and that same run's text report. Captured from a build of the
    /// 10.0 branch, which is where the fix lives until 10.0.7 ships — see the
    /// README for the build and for why its version had to be stamped.
    const FIXED_REPORT: &str =
        include_str!("../../tests/fixtures/erc_coordinate_scale_kicad10_0_7.json");
    const FIXED_TEXT_REPORT: &str =
        include_str!("../../tests/fixtures/erc_coordinate_scale_kicad10_0_7.rpt");
    /// The same branch build with upstream's version left as it is: it
    /// carries the fix but stamps its report `10.0.6`.
    const UNRELEASED_BRANCH_REPORT: &str =
        include_str!("../../tests/fixtures/erc_coordinate_scale_kicad10_branch.json");

    /// The release upstream fixed kicad#25582 in. Restated here as the promise
    /// the tests hold Konnect to, deliberately not read from the constant the
    /// implementation gates on.
    const FIRST_FIXED_KICAD: &str = "10.0.7";

    /// Every `@(x mm, y mm): description` line of a KiCad ERC text report, in
    /// file order — which is the order the JSON report lists the same items
    /// in. Deliberately parsed here rather than transcribed, so the
    /// expectations stay KiCad's numbers.
    fn text_report_items(report: &str) -> Vec<(f64, f64, String)> {
        report
            .lines()
            .filter_map(|line| {
                let rest = line.trim().strip_prefix("@(")?;
                let (x, rest) = rest.split_once(" mm, ")?;
                let (y, description) = rest.split_once(" mm): ")?;
                Some((
                    x.parse().ok()?,
                    y.parse().ok()?,
                    description.trim().to_string(),
                ))
            })
            .collect()
    }

    fn reported_items(violations: &[ErcViolation]) -> Vec<&ReportItem> {
        violations.iter().flat_map(|v| v.items.iter()).collect()
    }

    /// The whole point of the correction: what `run_erc` reports has to be
    /// findable on the sheet, which is what KiCad's own text report says it is.
    #[test]
    fn an_affected_reports_coordinates_are_put_back_where_kicad_says_they_are() {
        let report = parse_erc_json(&serde_json::from_str(AFFECTED_REPORT).unwrap()).unwrap();
        let oracle = text_report_items(AFFECTED_TEXT_REPORT);
        assert_eq!(oracle.len(), 12, "the text report names 12 items");

        assert_eq!(report.coordinates.status, ErcCoordinateStatus::Corrected);
        assert_eq!(report.coordinates.kicad_version.as_deref(), Some("10.0.6"));
        assert_eq!(report.coordinates.scale_applied, Some(100.0));
        assert!(report.coordinates.reason.contains(FIRST_FIXED_KICAD));

        let items = reported_items(&report.violations);
        assert_eq!(items.len(), oracle.len());
        for (item, (x, y, description)) in items.iter().zip(&oracle) {
            let pos = item
                .pos
                .as_ref()
                .expect("every item in this report has one");
            assert!(
                (pos.x - x).abs() < 1e-9 && (pos.y - y).abs() < 1e-9,
                "{} reported at ({}, {}), text report says ({x}, {y})",
                item.description,
                pos.x,
                pos.y
            );
            assert!(item.kicad_reported_pos.is_none(), "nothing was withheld");
            // KiCad scales the measurement inside its own violation text the
            // same way, and Konnect does not rewrite KiCad's prose — so the
            // three wire items keep the description KiCad wrote.
            if !description.contains("length") {
                assert_eq!(&item.description, description);
            }
        }
        assert_eq!(
            reported_items(&report.violations)
                .iter()
                .filter(|item| item.description.contains("length 0.1270 mm"))
                .count(),
            3,
            "the scaled-down lengths in KiCad's prose are left alone"
        );
    }

    /// The fixture is only evidence while it still shows the defect: if a
    /// later capture is dropped in unscaled, the test above would pass by
    /// doing nothing.
    #[test]
    fn the_affected_fixture_still_carries_the_defect() {
        let raw: serde_json::Value = serde_json::from_str(AFFECTED_REPORT).unwrap();
        let first = &raw["sheets"][0]["violations"][0]["items"][0]["pos"];
        assert_eq!(first["x"].as_f64(), Some(0.6985));
        assert_eq!(first["y"].as_f64(), Some(1.8034));
        let (x, y, _) = text_report_items(AFFECTED_TEXT_REPORT)[0].clone();
        assert_eq!((x, y), (69.85, 180.34));
    }

    /// A fixed KiCad's numbers are already right; touching them would be the
    /// same bug with the sign flipped.
    #[test]
    fn a_fixed_kicads_coordinates_are_passed_through_untouched() {
        let raw: serde_json::Value = serde_json::from_str(FIXED_REPORT).unwrap();
        let report = parse_erc_json(&raw).unwrap();

        assert_eq!(report.coordinates.status, ErcCoordinateStatus::Verbatim);
        assert_eq!(
            report.coordinates.kicad_version.as_deref(),
            Some(FIRST_FIXED_KICAD)
        );
        assert_eq!(report.coordinates.scale_applied, None);

        // Two oracles, neither of them this crate. The fixed JSON report has
        // to agree with the text report of its own run — same binary, but a
        // writer the fix did not touch — and with the 10.0.6 text report,
        // written months earlier by a different binary. Nothing but the true
        // geometry satisfies both.
        let own_oracle = text_report_items(FIXED_TEXT_REPORT);
        let affected_oracle = text_report_items(AFFECTED_TEXT_REPORT);
        assert_eq!(
            own_oracle, affected_oracle,
            "the fix did not touch the text writer, so both releases report the same geometry"
        );

        let items = reported_items(&report.violations);
        assert_eq!(items.len(), own_oracle.len());
        for (item, (x, y, _)) in items.iter().zip(&own_oracle) {
            let pos = item
                .pos
                .as_ref()
                .expect("every item in this report has one");
            assert!((pos.x - x).abs() < 1e-9 && (pos.y - y).abs() < 1e-9);
            assert!(item.kicad_reported_pos.is_none());
        }
    }

    /// Known limitation, outside the supported contract by maintainer decision
    /// on #541: only released builds are covered. An unreleased 10.0-branch
    /// build writes true coordinates but stamps them `10.0.6`, so they are
    /// scaled like an affected release. Pinned so the limit cannot change
    /// unnoticed in either direction.
    #[test]
    fn an_unreleased_branch_build_stamped_as_the_affected_release_is_scaled() {
        let raw: serde_json::Value = serde_json::from_str(UNRELEASED_BRANCH_REPORT).unwrap();
        assert_eq!(raw["kicad_version"], "10.0.6");
        let report = parse_erc_json(&raw).unwrap();
        assert_eq!(report.coordinates.status, ErcCoordinateStatus::Corrected);
        assert_eq!(report.coordinates.scale_applied, Some(100.0));

        let oracle = text_report_items(AFFECTED_TEXT_REPORT);
        let items = reported_items(&report.violations);
        assert_eq!(items.len(), oracle.len());
        for (item, (x, y, _)) in items.iter().zip(&oracle) {
            let pos = item
                .pos
                .as_ref()
                .expect("every item in this report has one");
            assert!(
                (pos.x - x * 100.0).abs() < 1e-6 && (pos.y - y * 100.0).abs() < 1e-6,
                "{} reported at ({}, {}), expected 100x the true ({x}, {y})",
                item.description,
                pos.x,
                pos.y
            );
        }
    }

    /// Three ways a version cannot be placed against the fix. None of them may
    /// produce a location — a coordinate that might be 100× out cannot be told
    /// from a true one by the caller — and all of them keep KiCad's own number.
    #[test]
    fn an_unclassifiable_version_withholds_the_location_and_keeps_kicads_number() {
        let mut raw: serde_json::Value = serde_json::from_str(AFFECTED_REPORT).unwrap();
        for version in [
            serde_json::Value::Null,
            // A development build of the branch the fix landed on mid-cycle:
            // it reached master and 10.0 on the same day, so 10.99 alone
            // cannot date the build.
            serde_json::json!("10.99.0"),
            serde_json::json!("10.0"),
            serde_json::json!("10.0.6-rc1"),
        ] {
            match &version {
                serde_json::Value::Null => {
                    raw.as_object_mut().unwrap().remove("kicad_version");
                }
                version => raw["kicad_version"] = version.clone(),
            }

            let report = parse_erc_json(&raw).unwrap();
            assert_eq!(
                report.coordinates.status,
                ErcCoordinateStatus::Withheld,
                "{version:?}"
            );
            assert_eq!(report.coordinates.scale_applied, None, "{version:?}");
            assert!(
                report.coordinates.reason.contains("kicad_reported_x"),
                "the reason has to say where the number went: {}",
                report.coordinates.reason
            );

            for item in reported_items(&report.violations) {
                assert!(item.pos.is_none(), "{version:?}");
            }
            let first = reported_items(&report.violations)[0]
                .kicad_reported_pos
                .expect("KiCad's own number is kept for diagnosis");
            assert_eq!((first.x, first.y), (0.6985, 1.8034), "{version:?}");
        }
    }

    /// The boundary itself, stated as the release notes state it rather than
    /// as the code spells it.
    #[test]
    fn the_correction_covers_every_release_before_the_upstream_fix() {
        // 9.99 is the development branch that became 10.0, so it is wholly
        // before the fix; 11.99 became 12.0 and is wholly after. Only 10.99,
        // the branch the fix landed on, is undatable — see the test above.
        for affected in ["8.0.0", "9.0.0", "9.99.0", "10.0.0", "10.0.5", "10.0.6"] {
            assert_eq!(
                classify_erc_coordinates(Some(affected)).status,
                ErcCoordinateStatus::Corrected,
                "{affected}"
            );
        }
        for fixed in [FIRST_FIXED_KICAD, "10.0.8", "10.1.0", "11.0.0", "11.99.0"] {
            assert_eq!(
                classify_erc_coordinates(Some(fixed)).status,
                ErcCoordinateStatus::Verbatim,
                "{fixed}"
            );
        }
    }

    /// What kicad-cli 10.0.5 writes for a schematic with nothing wrong: the
    /// root sheet is always listed and always carries a `violations` array.
    #[test]
    fn a_clean_report_is_an_empty_list() {
        let clean: serde_json::Value = serde_json::from_str(CLEAN_REPORT).unwrap();
        assert!(parse_erc_json(&clean).unwrap().violations.is_empty());
        let hierarchy = serde_json::json!({
            "$schema": "https://schemas.kicad.org/erc.v1.json",
            "kicad_version": "10.0.5",
            "sheets": [
                { "path": "/", "uuid_path": "/a", "violations": [] },
                { "path": "/ampli_ht_vertical/", "uuid_path": "/a/b", "violations": [] }
            ]
        });
        assert!(parse_erc_json(&hierarchy).unwrap().violations.is_empty());
    }

    /// Zero violations is what a clean schematic looks like, so a report of
    /// any other shape must be an error and must say what was wrong with it
    /// (#581). This used to be pinned the other way round.
    #[test]
    fn reports_of_another_shape_are_refused_not_read_as_clean() {
        for (report, names) in [
            (serde_json::json!({}), "'sheets'"),
            // DRC-shaped input (top-level violations) is not an ERC report.
            (
                serde_json::json!({ "violations": [{ "severity": "error" }] }),
                "top-level keys: violations",
            ),
            (serde_json::json!({ "sheets": "not an array" }), "'sheets'"),
            (serde_json::json!([]), "not an object"),
            (serde_json::json!({ "sheets": [] }), "no sheets"),
            (
                serde_json::json!({ "sheets": [{ "path": "/power/" }] }),
                "sheet '/power/'",
            ),
            (
                serde_json::json!({ "sheets": [
                    { "path": "/", "violations": [] },
                    { "violations": "not an array" }
                ] }),
                "sheet #1",
            ),
        ] {
            let error =
                parse_erc_json(&report).expect_err("an unrecognised report is not a clean result");
            let message = format!("{error:#}");
            assert!(message.contains(names), "{report}: {message}");
        }
    }

    /// The same refusal through the real invocation path, with a stand-in
    /// kicad-cli that exits 0 and writes a report of the wrong shape.
    #[tokio::test]
    async fn run_erc_refuses_an_unrecognised_report_and_cleans_up() {
        for (stem, report) in [
            ("erc-empty-object", "{}"),
            ("erc-drc-shaped", r#"{"violations":[]}"#),
        ] {
            let project = tempfile::tempdir().unwrap();
            let scratch = tempfile::tempdir().unwrap();
            let control = tempfile::tempdir().unwrap();
            let schematic = project.path().join("clock.kicad_sch");
            std::fs::write(&schematic, "(kicad_sch)").unwrap();
            let observed = control.path().join("observed.txt");
            let cli = erc_cli(control.path(), stem, &observed, Some(report), 0);

            let error =
                run_erc_with_temp_root(cli.to_str().unwrap(), &schematic, Some(scratch.path()))
                    .await
                    .expect_err("a report of the wrong shape is not zero violations");
            assert!(format!("{error:#}").contains("'sheets'"), "{error:#}");
            assert_empty(scratch.path());
        }
    }
}

#[cfg(test)]
mod artifact_verification_tests {
    use super::*;

    #[tokio::test]
    async fn missing_and_empty_artifacts_are_not_successes() {
        let dir = tempfile::tempdir().unwrap();
        let missing = dir.path().join("missing.pdf");
        let error = verify_nonempty_file(&missing, "test PDF")
            .await
            .expect_err("missing file must fail");
        assert!(error.to_string().contains("did not create"));

        let empty = dir.path().join("empty.pdf");
        std::fs::write(&empty, []).unwrap();
        let error = verify_nonempty_file(&empty, "test PDF")
            .await
            .expect_err("empty file must fail");
        assert!(error.to_string().contains("empty file"));

        let real = dir.path().join("real.pdf");
        std::fs::write(&real, b"%PDF-test").unwrap();
        assert_eq!(verify_nonempty_file(&real, "test PDF").await.unwrap(), 9);
    }

    #[tokio::test]
    async fn stale_destination_cannot_satisfy_a_new_export() {
        let dir = tempfile::tempdir().unwrap();
        let cli = test_support::noop_cli(dir.path());
        let schematic = dir.path().join("clock.kicad_sch");
        let destination = dir.path().join("clock.pdf");
        std::fs::write(&schematic, "placeholder").unwrap();
        std::fs::write(&destination, "stale-but-nonempty").unwrap();

        let error = export_schematic_pdf(
            cli.to_str().unwrap(),
            &schematic,
            &destination,
            &SchematicPdfOptions::default(),
        )
        .await
        .expect_err("the current invocation produced no artifact");

        assert!(error.to_string().contains("did not create"), "{error:#}");
        assert_eq!(
            std::fs::read_to_string(destination).unwrap(),
            "stale-but-nonempty",
            "a failed export must preserve the previous artifact"
        );
    }
}

#[cfg(test)]
mod gerber_export_tests {
    use super::*;

    #[test]
    fn requested_layers_reach_kicad_as_one_csv_argument() {
        let args = gerber_args(
            "/out/gerbers",
            "/tmp/board.kicad_pcb",
            "F.Cu,In1.Cu,B.Cu,F.Mask,B.Mask,Edge.Cuts",
        );
        let layers = args
            .iter()
            .position(|argument| *argument == "--layers")
            .map(|index| args[index + 1]);
        assert_eq!(layers, Some("F.Cu,In1.Cu,B.Cu,F.Mask,B.Mask,Edge.Cuts"));
        assert_eq!(args.last().copied(), Some("/tmp/board.kicad_pcb"));
    }

    #[test]
    fn empty_layer_selection_keeps_the_flag_absent() {
        let args = gerber_args("/out", "/tmp/board.kicad_pcb", "");
        assert!(!args.contains(&"--layers"));
    }
}

#[cfg(test)]
mod position_export_tests {
    use super::*;

    fn flag<'a>(args: &'a [&str], name: &str) -> Option<&'a str> {
        args.iter()
            .position(|argument| *argument == name)
            .map(|index| args[index + 1])
    }

    #[test]
    fn csv_units_and_side_reach_kicad_cli() {
        let args = position_args(
            "/out/positions.csv",
            "/tmp/board.kicad_pcb",
            "csv",
            "mm",
            "back",
            false,
        );
        assert_eq!(flag(&args, "--format"), Some("csv"));
        assert_eq!(flag(&args, "--units"), Some("mm"));
        assert_eq!(flag(&args, "--side"), Some("back"));
        assert_eq!(args.last().copied(), Some("/tmp/board.kicad_pcb"));
    }

    #[test]
    fn gerber_position_export_does_not_claim_a_units_flag() {
        let args = position_args(
            "/out/positions.gbr",
            "/tmp/board.kicad_pcb",
            "gerber",
            "mm",
            "front",
            false,
        );
        assert_eq!(flag(&args, "--format"), Some("gerber"));
        assert_eq!(flag(&args, "--side"), Some("front"));
        assert_eq!(flag(&args, "--units"), None);
    }

    #[test]
    fn dnp_exclusion_reaches_kicad_cli_only_when_requested() {
        let excluded = position_args(
            "/out/positions.csv",
            "/board.kicad_pcb",
            "csv",
            "mm",
            "both",
            true,
        );
        let included = position_args(
            "/out/positions.csv",
            "/board.kicad_pcb",
            "csv",
            "mm",
            "both",
            false,
        );
        assert!(excluded.contains(&"--exclude-dnp"));
        assert!(!included.contains(&"--exclude-dnp"));
    }
}

#[cfg(test)]
mod drill_export_tests {
    use super::*;

    /// Non-plated holes must come out as their own Excellon file. The merged
    /// default marks them with nothing but an `#@! TA.AperFunction` comment,
    /// which most fab-side Excellon readers discard — so a connector flange or
    /// mounting hole arrives plated.
    #[test]
    fn drill_export_separates_plated_from_non_plated_holes() {
        let args = drill_args("/out/gerbers", "/tmp/board.kicad_pcb");
        assert!(
            args.contains(&"--excellon-separate-th"),
            "NPTH holes need their own file: {args:?}"
        );
    }

    /// `--output` is a directory. Passing a filename makes kicad-cli create a
    /// directory with that name and write the real drill files inside it.
    #[test]
    fn drill_export_output_is_the_directory_it_was_given() {
        let args = drill_args("/out/gerbers", "/tmp/board.kicad_pcb");
        let output = args
            .iter()
            .position(|a| *a == "--output")
            .map(|i| args[i + 1])
            .expect("--output");
        assert_eq!(output, "/out/gerbers");
        assert_eq!(args.last().copied(), Some("/tmp/board.kicad_pcb"));
    }

    #[tokio::test]
    async fn drill_files_are_collected_sorted_and_filtered_by_extension() {
        let dir = tempfile::tempdir().unwrap();
        for name in ["board-PTH.drl", "board-NPTH.drl", "board-drl_map.pdf"] {
            std::fs::write(dir.path().join(name), "non-empty").unwrap();
        }
        let files = drill_files_in(dir.path()).await;
        let names: Vec<_> = files
            .iter()
            .map(|p| p.file_name().unwrap().to_string_lossy().to_string())
            .collect();
        assert_eq!(names, ["board-NPTH.drl", "board-PTH.drl"]);
    }

    /// Some kicad-cli versions read directory-vs-file from the trailing
    /// separator alone, so the directory argument carries one.
    #[test]
    fn drill_output_directory_argument_ends_in_a_separator() {
        let sep = std::path::MAIN_SEPARATOR;
        assert_eq!(
            drill_output_dir_arg("/out/gerbers"),
            format!("/out/gerbers{sep}")
        );
    }

    /// Already separator-terminated input must not grow a second one, and an
    /// empty path must not become a bare separator — that would be the root.
    #[test]
    fn drill_output_directory_argument_is_idempotent_and_skips_empty() {
        assert_eq!(drill_output_dir_arg("/out/gerbers/"), "/out/gerbers/");
        assert_eq!(drill_output_dir_arg(r"C:\out\gerbers\"), r"C:\out\gerbers\");
        assert_eq!(drill_output_dir_arg(""), "");
    }
}

#[cfg(test)]
mod bom_export_tests {
    use super::*;

    /// Custom schematic fields are the whole point of a fab BOM: without
    /// `--fields` kicad-cli emits only Reference,Value,Footprint,QUANTITY,DNP
    /// and an MPN column never reaches the manufacturer.
    #[test]
    fn requested_fields_and_labels_reach_kicad_cli() {
        let options = BomOptions {
            fields: Some("Reference,Value,Footprint,MPN,${QUANTITY}"),
            labels: Some("Refs,Value,Footprint,MPN,Qty"),
            group_by: Some("Value,Footprint"),
            exclude_dnp: false,
        };
        let args = bom_args("/out/bom.csv", "/tmp/board.kicad_sch", &options);
        let flag = |name: &str| {
            args.iter()
                .position(|a| *a == name)
                .map(|i| args[i + 1])
                .unwrap_or_else(|| panic!("{name} missing from {args:?}"))
        };
        assert_eq!(
            flag("--fields"),
            "Reference,Value,Footprint,MPN,${QUANTITY}"
        );
        assert_eq!(flag("--labels"), "Refs,Value,Footprint,MPN,Qty");
        assert_eq!(flag("--group-by"), "Value,Footprint");
        assert_eq!(flag("--output"), "/out/bom.csv");
        assert_eq!(args.last().copied(), Some("/tmp/board.kicad_sch"));
    }

    /// `exclude_dnp` has been in the export_bom schema (default true) since the
    /// tool shipped, but the handler never read it and the flag was never sent.
    #[test]
    fn exclude_dnp_is_passed_only_when_asked_for() {
        let on = BomOptions {
            exclude_dnp: true,
            ..Default::default()
        };
        assert!(bom_args("/out/bom.csv", "/s.kicad_sch", &on).contains(&"--exclude-dnp"));

        let off = BomOptions::default();
        assert!(!bom_args("/out/bom.csv", "/s.kicad_sch", &off).contains(&"--exclude-dnp"));
    }

    /// Defaults must reproduce the previous argv exactly, so a caller that
    /// wants KiCAD's own BOM keeps getting it.
    #[test]
    fn default_options_are_the_bare_kicad_cli_invocation() {
        let args = bom_args("/out/bom.csv", "/s.kicad_sch", &BomOptions::default());
        assert_eq!(
            args,
            [
                "sch",
                "export",
                "bom",
                "--output",
                "/out/bom.csv",
                "/s.kicad_sch"
            ]
        );
    }

    /// JLCPCB compares individual BOM references with individual CPL rows; a
    /// KiCad range such as C3-C18 is one opaque, unmatched designator there.
    #[test]
    fn an_empty_reference_range_delimiter_reaches_kicad_cli() {
        let options = BomOptions::default();
        let args =
            bom_args_with_ref_range_delimiter("/out/bom.csv", "/s.kicad_sch", &options, Some(""));
        let index = args
            .iter()
            .position(|arg| *arg == "--ref-range-delimiter")
            .expect("range delimiter flag");
        assert_eq!(args[index + 1], "");

        let without_guard = bom_args("/out/bom.csv", "/s.kicad_sch", &BomOptions::default());
        assert!(!without_guard.contains(&"--ref-range-delimiter"));
    }
}

#[cfg(test)]
mod drc_ownership_tests {
    //! Issue #413: a `copper_edge_clearance` item reads the same whether the
    //! offending `Edge.Cuts` geometry is the board outline or a cutout a
    //! footprint carries in its own artwork, and the two need opposite repairs.
    //!
    //! Footprint ownership is not a false positive. J1's circles below are real
    //! cutouts in real copper; naming their owner says *edit the footprint*
    //! rather than *move the part*, nothing more.
    //!
    //! The fixture pair's provenance — which bytes KiCad wrote and which were
    //! added by hand — is in `tests/fixtures/drc_ownership_j1.README.md`.

    use super::*;

    const BOARD: &str = include_str!("../../tests/fixtures/drc_ownership_j1.kicad_pcb");
    const REPORT: &str = include_str!("../../tests/fixtures/drc_ownership_j1.drc.json");

    /// UUIDs KiCad itself wrote, quoted from the fixture.
    const J1_FOOTPRINT: &str = "b432574a-bdcd-4387-8d5e-65f34938c3a0";
    const J1_PEG_CIRCLE: &str = "7b970478-1e4a-48b6-b01a-35348027ca5e";
    const J1_PAD_1: &str = "5bc25fc3-1886-4e08-a602-7e08cc66255e";
    /// UUIDs of the hand-added board-level items (see the fixture README).
    const BOARD_OUTLINE: &str = "e0000000-0000-4000-8000-000000000004";
    const BOARD_SILK: &str = "50000000-0000-4000-8000-000000000001";
    const UNKNOWN: &str = "ffffffff-ffff-4fff-8fff-ffffffffffff";

    fn enriched() -> DrcReport {
        let raw: serde_json::Value = serde_json::from_str(REPORT).unwrap();
        let mut report = parse_drc_report(&raw).unwrap();
        enrich_drc_items(&mut report, BOARD);
        report
    }

    fn by_uuid<'a>(report: &'a DrcReport, uuid: &str) -> &'a ReportItem {
        report
            .all()
            .flat_map(|violation| violation.items.iter())
            .find(|item| item.uuid.as_deref() == Some(uuid))
            .unwrap_or_else(|| panic!("no report item carries uuid {uuid}"))
    }

    fn footprint_j1() -> ItemOwner {
        ItemOwner::Footprint {
            reference: Some("J1".to_string()),
            uuid: Some(J1_FOOTPRINT.to_string()),
        }
    }

    /// The reported case. `"Circle of J1 on Edge.Cuts"` is prose; the structured
    /// answer has to come from the board, and it has to say J1.
    #[test]
    fn a_footprint_owned_edge_cuts_circle_names_its_footprint() {
        let report = enriched();
        let circle = by_uuid(&report, J1_PEG_CIRCLE);

        assert_eq!(circle.description, "Circle of J1 on Edge.Cuts");
        assert_eq!(circle.ownership_status, Some(OwnershipStatus::Resolved));
        assert_eq!(circle.item_kind.as_deref(), Some("fp_circle"));
        assert_eq!(circle.layer.as_deref(), Some("Edge.Cuts"));
        assert_eq!(circle.owner, Some(Some(footprint_j1())));
    }

    /// The other half of the violation. Pad and cutout belonging to the same
    /// footprint is exactly what makes "move J1" the wrong advice: they move
    /// together, so their mutual clearance cannot change.
    #[test]
    fn a_pad_names_the_footprint_that_carries_it() {
        let report = enriched();
        let pad = by_uuid(&report, J1_PAD_1);

        assert_eq!(pad.description, "Pad 1 [GND] of J1 on F.Cu");
        assert_eq!(pad.ownership_status, Some(OwnershipStatus::Resolved));
        assert_eq!(pad.item_kind.as_deref(), Some("pad"));
        assert_eq!(pad.owner, Some(Some(footprint_j1())));

        let circle = by_uuid(&report, J1_PEG_CIRCLE);
        assert_eq!(
            pad.owner, circle.owner,
            "same footprint owns both items of this violation"
        );
    }

    /// The board's real outline sits beside J1's cutouts on the same layer,
    /// with the same node shape. Only ownership separates them.
    #[test]
    fn the_boards_own_outline_is_board_owned() {
        let report = enriched();
        let outline = by_uuid(&report, BOARD_OUTLINE);

        assert_eq!(outline.ownership_status, Some(OwnershipStatus::Resolved));
        assert_eq!(outline.item_kind.as_deref(), Some("gr_line"));
        assert_eq!(outline.layer.as_deref(), Some("Edge.Cuts"));
        assert_eq!(outline.owner, Some(Some(ItemOwner::Board)));

        let circle = by_uuid(&report, J1_PEG_CIRCLE);
        assert_eq!(outline.layer, circle.layer, "same layer, opposite remedy");
        assert_ne!(outline.owner, circle.owner);
    }

    /// An unrelated board graphic, on a different layer, is board-owned too —
    /// ownership follows the tree, not the layer.
    #[test]
    fn an_unrelated_board_graphic_is_board_owned() {
        let report = enriched();
        let silk = by_uuid(&report, BOARD_SILK);

        assert_eq!(silk.ownership_status, Some(OwnershipStatus::Resolved));
        assert_eq!(silk.layer.as_deref(), Some("F.SilkS"));
        assert_eq!(silk.owner, Some(Some(ItemOwner::Board)));
    }

    /// KiCad reported an item with no `uuid`. There is nothing to look up, so
    /// the answer is "unresolved", said out loud — never a board default.
    #[test]
    fn an_item_without_a_uuid_stays_explicitly_unresolved() {
        let report = enriched();
        let orphan = report
            .all()
            .flat_map(|violation| violation.items.iter())
            .find(|item| item.uuid.is_none())
            .expect("the fixture carries one item with no uuid");

        assert_eq!(orphan.ownership_status, Some(OwnershipStatus::UuidMissing));
        assert_eq!(orphan.owner, Some(None), "explicitly null, not board");
        assert_eq!(orphan.item_kind, None);
        assert_eq!(orphan.layer, None);
        assert_eq!(
            serde_json::to_value(orphan).unwrap()["owner"],
            serde_json::Value::Null
        );
    }

    /// A UUID the board does not carry — a stale report, or a board saved after
    /// the run. Also unresolved, and distinguishable from the case above.
    #[test]
    fn an_unknown_uuid_stays_explicitly_unresolved() {
        let report = enriched();
        let stale = by_uuid(&report, UNKNOWN);

        assert_eq!(stale.ownership_status, Some(OwnershipStatus::NotFound));
        assert_eq!(stale.owner, Some(None), "explicitly null, not board");
        assert_eq!(stale.item_kind, None);
    }

    #[test]
    fn a_duplicate_uuid_is_ambiguous_not_file_order_truth() {
        let duplicated = BOARD.replace(BOARD_OUTLINE, J1_PEG_CIRCLE);
        let raw: serde_json::Value = serde_json::from_str(REPORT).unwrap();
        let mut report = parse_drc_report(&raw).unwrap();
        enrich_drc_items(&mut report, &duplicated);

        let item = by_uuid(&report, J1_PEG_CIRCLE);
        assert_eq!(item.ownership_status, Some(OwnershipStatus::Ambiguous));
        assert_eq!(item.owner, Some(None));
        assert_eq!(item.item_kind, None);
        assert_eq!(item.layer, None);
    }

    /// No ownership answer is ever derived from `"Circle of J1"`. Rename every
    /// reference designator in the board and the same items stop resolving to a
    /// footprint reference, because only the UUID index is consulted.
    #[test]
    fn ownership_never_comes_from_the_description() {
        let renamed = BOARD.replace("\"Reference\" \"J1\"", "\"Reference\" \"J9\"");
        assert_ne!(renamed, BOARD, "the fixture must contain J1's reference");

        let raw: serde_json::Value = serde_json::from_str(REPORT).unwrap();
        let mut report = parse_drc_report(&raw).unwrap();
        enrich_drc_items(&mut report, &renamed);

        let circle = by_uuid(&report, J1_PEG_CIRCLE);
        assert_eq!(
            circle.description, "Circle of J1 on Edge.Cuts",
            "KiCad's prose is passed through untouched"
        );
        assert_eq!(
            circle.owner,
            Some(Some(ItemOwner::Footprint {
                reference: Some("J9".to_string()),
                uuid: Some(J1_FOOTPRINT.to_string()),
            })),
            "the reference comes from the board, never from the description"
        );
    }

    /// The raw KiCad text is API. Enrichment is additive or it is a breaking
    /// change wearing a feature's clothes.
    #[test]
    fn the_raw_kicad_fields_are_untouched() {
        let raw: serde_json::Value = serde_json::from_str(REPORT).unwrap();
        let plain = parse_drc_report(&raw).unwrap();
        let report = enriched();

        for (before, after) in plain.all().zip(report.all()) {
            assert_eq!(before.description, after.description);
            assert_eq!(before.rule, after.rule);
            assert_eq!(before.severity, after.severity);
            assert_eq!(before.items.len(), after.items.len());
            for (before, after) in before.items.iter().zip(after.items.iter()) {
                assert_eq!(before.description, after.description);
                assert_eq!(before.uuid, after.uuid);
                assert_eq!(
                    before.pos.map(|p| (p.x, p.y)),
                    after.pos.map(|p| (p.x, p.y))
                );
            }
        }
    }

    /// The exact JSON a caller sees. Named fields, `owner: null` where
    /// unresolved, and nothing removed from what shipped before.
    #[test]
    fn the_response_shape_is_additive() {
        let report = enriched();

        assert_eq!(
            serde_json::to_value(by_uuid(&report, J1_PEG_CIRCLE)).unwrap(),
            serde_json::json!({
                "description": "Circle of J1 on Edge.Cuts",
                "pos": { "x": 136.19, "y": 93.375 },
                "uuid": J1_PEG_CIRCLE,
                "ownership_status": "resolved",
                "item_kind": "fp_circle",
                "layer": "Edge.Cuts",
                "owner": { "kind": "footprint", "reference": "J1", "uuid": J1_FOOTPRINT },
            })
        );
        assert_eq!(
            serde_json::to_value(by_uuid(&report, BOARD_OUTLINE)).unwrap(),
            serde_json::json!({
                "description": "Segment on Edge.Cuts",
                "pos": { "x": 120.0, "y": 100.0 },
                "uuid": BOARD_OUTLINE,
                "ownership_status": "resolved",
                "item_kind": "gr_line",
                "layer": "Edge.Cuts",
                "owner": { "kind": "board" },
            })
        );
        assert_eq!(
            serde_json::to_value(by_uuid(&report, UNKNOWN)).unwrap(),
            serde_json::json!({
                "description": "Track [SDA] on F.Cu",
                "pos": { "x": 159.9, "y": 57.0 },
                "uuid": UNKNOWN,
                "ownership_status": "not_found",
                "owner": serde_json::Value::Null,
            })
        );
    }

    /// ERC shares `ReportItem` and has no board to index. Its items must
    /// serialise exactly as they did before this change.
    #[test]
    fn erc_items_carry_no_ownership_fields() {
        let item = parse_report_item(&serde_json::json!({
            "description": "Symbol R1 Pin 1",
            "pos": { "x": 1.0, "y": 2.0 },
            "uuid": "erc-item"
        }));

        assert_eq!(
            serde_json::to_value(&item).unwrap(),
            serde_json::json!({
                "description": "Symbol R1 Pin 1",
                "pos": { "x": 1.0, "y": 2.0 },
                "uuid": "erc-item",
            }),
            "an unenriched item must not grow keys"
        );

        let no_uuid = parse_report_item(&serde_json::json!({ "description": "Pin" }));
        assert_eq!(
            serde_json::to_value(&no_uuid).unwrap(),
            serde_json::json!({ "description": "Pin", "pos": serde_json::Value::Null })
        );
    }

    /// `unconnected_items` and `schematic_parity` are DRC findings too. Missing
    /// them would reintroduce the split this change exists to close.
    #[test]
    fn every_drc_category_is_enriched() {
        let raw: serde_json::Value =
            serde_json::from_str(include_str!("../../tests/fixtures/drc_report_kicad10.json"))
                .unwrap();
        let mut report = parse_drc_report(&raw).unwrap();
        assert!(!report.unconnected_items.as_ref().unwrap().is_empty());
        report
            .schematic_parity
            .as_mut()
            .expect("fixture must expose the category")
            .push(DrcViolation {
                severity: "error".to_string(),
                description: "constructed parity finding".to_string(),
                rule: "schematic_parity".to_string(),
                pos: None,
                items: vec![parse_report_item(&serde_json::json!({
                    "description": "constructed parity item",
                    "uuid": UNKNOWN
                }))],
                exclusion_comment: None,
                excluded_from: None,
            });
        assert!(!report.schematic_parity.as_ref().unwrap().is_empty());
        enrich_drc_items(&mut report, BOARD);

        let statuses: Vec<_> = report
            .all()
            .flat_map(|violation| violation.items.iter())
            .map(|item| item.ownership_status)
            .collect();
        assert!(!statuses.is_empty());
        assert!(
            statuses.iter().all(|status| status.is_some()),
            "every item of every category is answered: {statuses:?}"
        );
        // That report came from a different board, so nothing resolves — which
        // is the honest answer, not a board default.
        assert!(statuses
            .iter()
            .all(|status| *status == Some(OwnershipStatus::NotFound)));
    }

    /// A board Konnect cannot parse must not cost the caller their DRC results,
    /// but the failed enrichment must remain visible in the response.
    #[test]
    fn an_unparseable_board_marks_ownership_unavailable() {
        let raw: serde_json::Value = serde_json::from_str(REPORT).unwrap();
        let mut report = parse_drc_report(&raw).unwrap();
        enrich_drc_items(&mut report, "");

        let item = by_uuid(&report, J1_PEG_CIRCLE);
        assert_eq!(item.ownership_status, Some(OwnershipStatus::Unavailable));
        assert_eq!(item.owner, Some(None));
        assert!(report
            .ownership_diagnostic
            .as_deref()
            .is_some_and(|reason| reason.contains("board did not parse")));
        assert_eq!(
            serde_json::to_value(item).unwrap(),
            serde_json::json!({
                "description": "Circle of J1 on Edge.Cuts",
                "pos": { "x": 136.19, "y": 93.375 },
                "uuid": J1_PEG_CIRCLE,
                "ownership_status": "unavailable",
                "owner": serde_json::Value::Null,
            })
        );
    }

    /// The same assertions against a report `kicad-cli` produces right now,
    /// rather than one committed months ago. Needs a real KiCad, so it is
    /// ignored like the other live tests:
    ///
    ///     cargo test -p copperpour-core --lib drc_ownership -- --ignored --nocapture
    #[tokio::test]
    #[ignore = "needs a real kicad-cli on PATH"]
    async fn run_drc_enriches_items_from_the_board_it_ran_on() {
        let tmp = tempfile::tempdir().unwrap();
        let board = tmp.path().join("drc_ownership_j1.kicad_pcb");
        std::fs::write(&board, BOARD).unwrap();

        let cli = std::env::var("KICAD_CLI").unwrap_or_else(|_| "kicad-cli".to_string());
        let report = run_drc(&cli, &board, false)
            .await
            .expect("kicad-cli pcb drc on the fixture board");

        let items: Vec<&ReportItem> = report
            .all()
            .flat_map(|violation| violation.items.iter())
            .collect();
        assert!(!items.is_empty(), "the fixture board is not DRC-clean");
        assert!(
            items.iter().all(|item| item.ownership_status.is_some()),
            "run_drc must answer ownership for every item it returns"
        );

        let j1 = ItemOwner::Footprint {
            reference: Some("J1".to_string()),
            uuid: Some(J1_FOOTPRINT.to_string()),
        };
        assert!(
            items
                .iter()
                .any(|item| item.owner == Some(Some(j1.clone()))),
            "J1's own Edge.Cuts cutouts and pads are footprint-owned"
        );
        for item in &items {
            if item.uuid.as_deref() == Some(J1_FOOTPRINT) {
                continue;
            }
            if let Some(Some(ItemOwner::Board)) = &item.owner {
                assert!(
                    item.item_kind.as_deref() != Some("fp_circle"),
                    "a footprint's circle can never be board-owned: {item:?}"
                );
            }
        }
    }
}

#[cfg(test)]
mod cli_discovery_tests {
    use super::resolve_cli_executable;
    use std::path::PathBuf;

    /// Empty is the "no kicad-cli" sentinel and must survive resolution:
    /// discovering a real binary here would turn every fixture that says
    /// "unavailable" into one that runs DRC for real on a developer machine.
    #[test]
    fn empty_stays_empty() {
        assert_eq!(resolve_cli_executable(""), PathBuf::from(""));
        assert_eq!(resolve_cli_executable("   "), PathBuf::from(""));
    }

    /// An explicit path to an existing file is used as-is.
    #[test]
    fn an_explicit_existing_path_is_returned_unchanged() {
        let me = std::env::current_exe().expect("test binary path");
        let configured = me.to_string_lossy().to_string();
        assert_eq!(resolve_cli_executable(&configured), me);
    }

    /// An explicit path that does not exist is the user's mistake to see, not
    /// ours to paper over with whatever KiCad happens to be installed.
    #[test]
    fn an_explicit_missing_path_is_not_replaced_by_a_discovered_install() {
        let missing = if cfg!(windows) {
            "C:/definitely/not/here/kicad-cli.exe"
        } else {
            "/definitely/not/here/kicad-cli"
        };
        assert_eq!(resolve_cli_executable(missing), PathBuf::from(missing));
    }

    /// A bare name that resolves to nothing falls through to whatever KiCad is
    /// discoverable, and only with no KiCad anywhere comes back untouched. The
    /// result is never a phantom: it is the input or a file that exists.
    #[test]
    fn a_bare_unresolvable_name_is_the_input_or_a_real_discovered_file() {
        let bogus = "definitely-not-a-real-kicad-cli-binary-4f2a.exe";
        let resolved = resolve_cli_executable(bogus);
        assert!(
            resolved.as_os_str() == bogus || resolved.is_file(),
            "resolved to a path that neither is the input nor exists: {}",
            resolved.display()
        );
    }

    /// The case #460 is about: the bare default name on a machine where KiCad
    /// is installed but not on PATH. Skips silently where KiCad is absent, so
    /// CI on a runner without KiCad does not fail for the wrong reason.
    #[test]
    fn the_bare_default_name_resolves_to_an_installed_kicad_cli() {
        let bare = if cfg!(windows) {
            "kicad-cli.exe"
        } else {
            "kicad-cli"
        };
        let resolved = resolve_cli_executable(bare);
        if resolved.as_os_str() == bare {
            eprintln!("SKIP: no KiCad installation discoverable on this machine");
            return;
        }
        assert!(
            resolved.is_absolute(),
            "resolved to a relative path: {}",
            resolved.display()
        );
        assert!(
            resolved.is_file(),
            "resolved path is not a file: {}",
            resolved.display()
        );
    }
}
