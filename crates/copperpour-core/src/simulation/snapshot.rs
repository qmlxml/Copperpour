//! Copy a saved project into a private folder for `kicad-cli`.
//!
//! `kicad-cli` takes a project lock on every run, strands it if killed, and on
//! Windows holds sheets open without write sharing. Running it on a copy keeps
//! all of that out of the user's project. The copy holds only the sheets and
//! the `.kicad_pro`; KiCad needs no `sym-lib-table` to export a netlist. A
//! sheet named by an absolute path inside the project is copied too, and the
//! copy names it there; one outside the project is refused.

use anyhow::{Context, Result};
use std::path::{Path, PathBuf};

const SIM_LIBRARY_PROPERTY: &str = "(property \"Sim.Library\" \"";

/// A sub-sheet the snapshot cannot place inside its private copy.
#[derive(Debug, thiserror::Error)]
#[error("sheet {} is outside the project folder {}", sheet.display(), project_dir.display())]
pub(crate) struct SheetOutsideProject {
    sheet: PathBuf,
    project_dir: PathBuf,
}

#[derive(Debug)]
pub(crate) struct Snapshot {
    /// The copied root sheet, for `kicad-cli`.
    pub root_sheet: PathBuf,
    /// Editor locks seen on the live project. They are disclosed, not refused:
    /// the snapshot reads saved files, so a lock means they may be stale.
    pub locks_present: Vec<PathBuf>,
    /// The file name of every sheet the walk met, to compare with the sheets
    /// kicad-cli says it loaded (`sheet_copy::sheet_disagreements`).
    pub sheet_file_names: std::collections::BTreeSet<String>,
}

/// Copy `root` and its sub-sheets into `into`, keeping their relative layout.
/// Reads the project only; nothing is written beside it.
///
/// The sheets are found by [`crate::sheet_copy::sheet_hierarchy`], as the
/// hierarchy netlist summary finds them, so both see the project's top-level
/// sheets and text variables the way eeschema does. A simulation refuses what
/// the summary only reports, because a run on part of a design gives a wrong
/// answer rather than a smaller one: a sheet that is missing, unreadable,
/// named in a way the walk cannot resolve, part of a cycle, or outside the
/// project folder.
pub(crate) fn take_snapshot(root: &Path, into: &Path) -> Result<Snapshot> {
    use crate::sheet_copy::{sheet_hierarchy, written_absolute, SheetHierarchyInvalid};
    let project_dir = root
        .canonicalize()
        .with_context(|| format!("cannot resolve schematic {}", root.display()))?
        .parent()
        .context("schematic has no parent folder")?
        .to_path_buf();
    // The copy's model paths use the folder's ordinary spelling, `C:\…`
    // rather than the `\\?\C:\…` that `canonicalize` returns on Windows, so
    // kicad-cli and the deck check read the path a user would write.
    let written_dir = PathBuf::from(copperpour_sexp::paths::display_path(&project_dir));

    let hierarchy = sheet_hierarchy(root)?;
    let list = |items: &[String]| items.join("; ");
    let invalid = |message: String| anyhow::Error::new(SheetHierarchyInvalid(message));
    if !hierarchy.missing.is_empty() {
        let missing: Vec<String> = hierarchy
            .missing
            .iter()
            .map(|path| path.display().to_string())
            .collect();
        return Err(invalid(format!(
            "sheet files do not exist: {}",
            list(&missing)
        )));
    }
    if !hierarchy.unread.is_empty() {
        return Err(invalid(format!(
            "sheet files cannot be read: {}",
            list(&hierarchy.unread)
        )));
    }
    if !hierarchy.unresolved.is_empty() {
        return Err(invalid(format!(
            "sheet file names cannot be resolved: {}",
            list(&hierarchy.unresolved)
        )));
    }
    if !hierarchy.cycles.is_empty() {
        return Err(invalid(format!(
            "sheet hierarchy contains a cycle: {}",
            list(&hierarchy.cycles)
        )));
    }
    // Compared as written, as the walk lists them, so a sub-folder that is a
    // link to elsewhere is still part of the project; and resolved, so a sheet
    // named by the project's resolved path is too when the project was
    // opened through a link.
    let root_dir = written_absolute(root)?
        .parent()
        .context("schematic has no parent folder")?
        .to_path_buf();
    let inside = |sheet: &Path| {
        sheet.starts_with(&root_dir)
            || sheet
                .canonicalize()
                .is_ok_and(|resolved| resolved.starts_with(&project_dir))
    };
    if let Some(sheet) = hierarchy
        .copied
        .iter()
        .chain(&hierarchy.in_place)
        .find(|sheet| !inside(sheet))
    {
        return Err(SheetOutsideProject {
            sheet: sheet.clone(),
            project_dir: root_dir,
        }
        .into());
    }

    let mut locks_present = Vec::new();
    for sheet in hierarchy.copied.iter().chain(&hierarchy.in_place) {
        if let Some(lock) = copperpour_sexp::writer::kicad_editor_lock_path(sheet) {
            if lock.exists() {
                locks_present.push(lock);
            }
        }
    }
    let sheet_file_names = hierarchy.file_names.clone();
    let copied = copy_every_sheet(root, hierarchy, into, &written_dir)?;
    let root_sheet = copied.copied_root;

    let project_file = root_dir.join(root.file_name().context("schematic has no file name")?);
    let project_file = project_file.with_extension("kicad_pro");
    if let Some(name) = project_file.file_name() {
        let lock = root_dir.join(format!("~{}.lck", name.to_string_lossy()));
        if project_file.is_file() && lock.exists() {
            locks_present.push(lock);
        }
    }
    locks_present.sort();
    locks_present.dedup();

    Ok(Snapshot {
        root_sheet,
        locks_present,
        sheet_file_names,
    })
}

/// Copy every sheet of `hierarchy` into `into`, including the sheets named by
/// an absolute path, and point every absolute reference in the copies at the
/// copy, so kicad-cli reads only the copy. Relative `Sim.Library` values are
/// made absolute against `model_dir`, the project folder, because kicad-cli
/// resolves them against the folder of the file it is given. Shared by the
/// simulation's snapshot and `run_erc`.
///
/// Checked rather than assumed: if a copied sheet still names a copied sheet
/// by its path in the project, the copy is refused, since kicad-cli would
/// read that file instead.
pub(crate) fn copy_every_sheet(
    root: &Path,
    hierarchy: crate::sheet_copy::SheetHierarchy,
    into: &Path,
    model_dir: &Path,
) -> Result<crate::sheet_copy::CopyLayout> {
    use crate::sheet_copy::{copy_destinations, copy_hierarchy, SheetHierarchyInvalid};
    let mut hierarchy = hierarchy;
    let in_place = std::mem::take(&mut hierarchy.in_place);
    hierarchy.copied.extend(in_place);
    let layout = copy_destinations(root, &hierarchy.copied, into)?;
    let destinations = &layout.destinations;
    let variables = &hierarchy.variables;
    let rewrite = |file: &Path, source: &str| {
        let text = absolute_sim_libraries(source, model_dir);
        let folder = destinations
            .get(file)
            .and_then(|copy| copy.parent())
            .unwrap_or(into);
        redirect_sheet_files(&text, variables, destinations, folder)
    };
    copy_hierarchy(root, &hierarchy, into, Some(&rewrite))?;
    for (original, copy) in destinations {
        let text = std::fs::read_to_string(copy)?;
        if let Some(missed) = absolute_references(&text, variables)
            .into_iter()
            .find(|path| destinations.contains_key(path))
        {
            return Err(SheetHierarchyInvalid(format!(
                "the copy of sheet {} still names {} by its path in the project, so kicad-cli \
                 would read that file instead of its copy",
                original.display(),
                missed.display()
            ))
            .into());
        }
    }
    Ok(layout)
}

/// The value spans of every `(property "Sheetfile" "...")` (or the older
/// `"Sheet file"`) in `text`, whatever the white space between the tokens,
/// with their unescaped values.
fn sheet_file_values(text: &str) -> Vec<(std::ops::Range<usize>, String)> {
    let mut found = Vec::new();
    let mut from = 0;
    while let Some(offset) = text[from..].find("(property") {
        let start = from + offset;
        from = start + "(property".len();
        let rest = &text[from..];
        let after_name = ["\"Sheetfile\"", "\"Sheet file\""]
            .iter()
            .find_map(|name| rest.trim_start().strip_prefix(name));
        let Some(after_name) = after_name else {
            continue;
        };
        let value_rest = after_name.trim_start();
        let Some(value) = value_rest.strip_prefix('"') else {
            continue;
        };
        let Some(end) = closing_quote(value) else {
            continue;
        };
        let value_start = text.len() - value.len();
        found.push((value_start..value_start + end, unescape(&value[..end])));
    }
    found
}

/// The absolute paths `text`'s sheets name, resolved as the walk resolves
/// them; names the walk cannot resolve are left out (it refused them).
fn absolute_references(
    text: &str,
    variables: &std::collections::HashMap<String, String>,
) -> Vec<PathBuf> {
    sheet_file_values(text)
        .into_iter()
        .filter_map(|(_, value)| {
            let expanded = crate::sheet_copy::expand_text_variables(&value, variables).ok()?;
            match crate::sheet_copy::sheet_reference(&expanded, Path::new("/")) {
                Ok((path, true)) => Some(path),
                _ => None,
            }
        })
        .collect()
}

/// `text`, the copy of a sheet in `folder`, with every sheet file name that
/// is an absolute path to one of `destinations`' keys replaced by the path
/// of that key's copy relative to `folder`. The name is resolved as the walk
/// resolves it (text variables, separators, `..`), so its spelling in the file
/// does not matter. The path is relative so that the copied text does not
/// hold the copy's temporary folder, which differs on every run and would
/// change the simulation's `inputs_hash`.
fn redirect_sheet_files(
    text: &str,
    variables: &std::collections::HashMap<String, String>,
    destinations: &std::collections::BTreeMap<PathBuf, PathBuf>,
    folder: &Path,
) -> String {
    let mut out = String::with_capacity(text.len());
    let mut last = 0;
    for (span, value) in sheet_file_values(text) {
        let target = crate::sheet_copy::expand_text_variables(&value, variables)
            .ok()
            .and_then(|expanded| {
                match crate::sheet_copy::sheet_reference(&expanded, Path::new("/")) {
                    Ok((path, true)) => destinations.get(&path),
                    _ => None,
                }
            });
        if let Some(copy) = target {
            out.push_str(&text[last..span.start]);
            // KiCad writes sheet file names with forward slashes.
            out.push_str(&escape(&relative_path(folder, copy)));
            last = span.end;
        }
    }
    out.push_str(&text[last..]);
    out
}

/// `to` relative to the folder `from`, with forward slashes, as KiCad writes a
/// sheet file name. Both are inside the snapshot folder, so they share a
/// prefix.
fn relative_path(from: &Path, to: &Path) -> String {
    let from: Vec<_> = from.components().collect();
    let to: Vec<_> = to.components().collect();
    let shared = from.iter().zip(&to).take_while(|(a, b)| a == b).count();
    let mut parts: Vec<String> = vec!["..".to_string(); from.len() - shared];
    parts.extend(
        to[shared..]
            .iter()
            .map(|part| part.as_os_str().to_string_lossy().into_owned()),
    );
    parts.join("/")
}

/// Rewrite project-relative `Sim.Library` values to live absolute paths, so
/// KiCad's resolver finds model files the snapshot does not carry. 15 of
/// KiCad's 18 simulation demos exit 2 without this.
pub(crate) fn absolute_sim_libraries(source: &str, project_dir: &Path) -> String {
    let mut out = String::with_capacity(source.len());
    let mut rest = source;
    while let Some(start) = rest.find(SIM_LIBRARY_PROPERTY) {
        let value_start = start + SIM_LIBRARY_PROPERTY.len();
        out.push_str(&rest[..value_start]);
        rest = &rest[value_start..];
        let Some(end) = closing_quote(rest) else {
            break;
        };
        let raw = &rest[..end];
        match live_library_path(&unescape(raw), project_dir) {
            Some(path) => out.push_str(&escape(&path.to_string_lossy())),
            None => out.push_str(raw),
        }
        rest = &rest[end..];
    }
    out.push_str(rest);
    out
}

fn live_library_path(value: &str, project_dir: &Path) -> Option<PathBuf> {
    if value.is_empty() {
        return None;
    }
    for variable in ["${KIPRJMOD}", "$(KIPRJMOD)"] {
        if let Some(relative) = value.strip_prefix(variable) {
            return Some(super::flatten::join_relative(
                project_dir,
                relative.trim_start_matches(['/', '\\']),
            ));
        }
    }
    // Other variables are KiCad's own, and survive the move.
    if value.starts_with('$') || Path::new(value).is_absolute() {
        return None;
    }
    Some(super::flatten::join_relative(project_dir, value))
}

fn closing_quote(text: &str) -> Option<usize> {
    let mut escaped = false;
    for (index, c) in text.char_indices() {
        match c {
            _ if escaped => escaped = false,
            '\\' => escaped = true,
            '"' => return Some(index),
            _ => {}
        }
    }
    None
}

fn unescape(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars();
    while let Some(c) = chars.next() {
        match c {
            '\\' => out.extend(chars.next()),
            _ => out.push(c),
        }
    }
    out
}

fn escape(text: &str) -> String {
    text.replace('\\', "\\\\").replace('"', "\\\"")
}

#[cfg(test)]
mod tests {
    use super::*;

    const PROJECT: &str = "/live/project";

    /// `PROJECT/relative` as the rewrite writes it: joined with the platform's
    /// separator (`\` on Windows) and escaped for the S-expression.
    fn live(relative: &str) -> String {
        escape(&Path::new(PROJECT).join(relative).to_string_lossy())
    }

    fn rewrite(value: &str) -> String {
        let source = format!("(property \"Sim.Library\" \"{value}\" (at 0 0 0))");
        absolute_sim_libraries(&source, Path::new(PROJECT))
    }

    fn sheet(children: &[(&str, &str)]) -> String {
        let sheets: String = children
            .iter()
            .map(|(name, file)| {
                // KiCad writes sheet file names with forward slashes.
                let file = file.replace('\\', "/");
                format!(
                    "(sheet (at 0 0) (size 10 10) (uuid \"00000000-0000-0000-0000-000000000002\") \
                     (property \"Sheetname\" \"{name}\" (at 0 0 0)) \
                     (property \"Sheetfile\" \"{file}\" (at 0 0 0)))"
                )
            })
            .collect();
        format!(
            "(kicad_sch (version 20250114) (generator \"eeschema\") \
             (uuid \"00000000-0000-0000-0000-000000000001\") (paper \"A4\") {sheets})"
        )
    }

    #[test]
    fn a_bare_library_name_becomes_a_live_path() {
        assert!(rewrite("diode.mod").contains(&format!("{}\" (at", live("diode.mod"))));
    }

    #[test]
    fn a_project_variable_becomes_a_live_path() {
        assert!(
            rewrite("${KIPRJMOD}/models/a.lib").contains(&format!("{}\"", live("models/a.lib")))
        );
        assert!(rewrite("$(KIPRJMOD)/a.lib").contains(&format!("{}\"", live("a.lib"))));
    }

    #[test]
    fn other_variables_absolute_paths_and_blanks_are_left_alone() {
        for value in [
            "${KICAD10_SYMBOL_DIR}/Simulation_SPICE.sp",
            "/abs/a.lib",
            "",
        ] {
            assert!(
                rewrite(value).contains(&format!("\"{value}\" (at")),
                "{value}"
            );
        }
    }

    #[test]
    fn every_library_in_a_sheet_is_rewritten_and_the_rest_is_untouched() {
        let source = "(a) (property \"Sim.Library\" \"x.lib\") (b) \
                      (property \"Sim.Library\" \"y.lib\") (property \"Sim.Name\" \"z.lib\")";
        let out = absolute_sim_libraries(source, Path::new(PROJECT));
        assert!(out.contains(&live("x.lib")));
        assert!(out.contains(&live("y.lib")));
        assert!(out.contains("(property \"Sim.Name\" \"z.lib\")"));
        assert!(out.starts_with("(a) "));
    }

    #[test]
    fn quotes_in_values_survive_the_rewrite() {
        let out = absolute_sim_libraries(
            "(property \"Sim.Library\" \"a\\\"b.lib\")",
            Path::new("/p\"q"),
        );
        let expected = escape(&Path::new("/p\"q").join("a\"b.lib").to_string_lossy());
        assert!(out.contains(&expected), "{out}");
    }

    #[test]
    fn an_unterminated_value_is_returned_unchanged() {
        let source = "(property \"Sim.Library\" \"never closed";
        assert_eq!(absolute_sim_libraries(source, Path::new(PROJECT)), source);
    }

    #[test]
    fn a_hierarchy_keeps_its_layout_and_the_project_stays_untouched() {
        let project = tempfile::tempdir().unwrap();
        let out = tempfile::tempdir().unwrap();
        std::fs::create_dir(project.path().join("sub")).unwrap();
        let root = project.path().join("top.kicad_sch");
        std::fs::write(&root, sheet(&[("Child", "sub/child.kicad_sch")])).unwrap();
        std::fs::write(project.path().join("sub/child.kicad_sch"), sheet(&[])).unwrap();
        std::fs::write(project.path().join("top.kicad_pro"), "{}").unwrap();
        let before: Vec<_> = std::fs::read_dir(project.path())
            .unwrap()
            .flatten()
            .collect();

        let snapshot = take_snapshot(&root, out.path()).unwrap();

        assert_eq!(snapshot.root_sheet, out.path().join("top.kicad_sch"));
        assert!(out.path().join("sub/child.kicad_sch").is_file());
        assert!(out.path().join("top.kicad_pro").is_file());
        assert!(snapshot.locks_present.is_empty());
        let after: Vec<_> = std::fs::read_dir(project.path())
            .unwrap()
            .flatten()
            .collect();
        assert_eq!(before.len(), after.len());
    }

    #[test]
    fn a_loose_schematic_has_no_project_file_to_copy() {
        let project = tempfile::tempdir().unwrap();
        let out = tempfile::tempdir().unwrap();
        let root = project.path().join("loose.kicad_sch");
        std::fs::write(&root, sheet(&[])).unwrap();
        take_snapshot(&root, out.path()).unwrap();
        assert!(!out.path().join("loose.kicad_pro").exists());
    }

    #[test]
    fn locks_are_reported_and_do_not_stop_the_copy() {
        let project = tempfile::tempdir().unwrap();
        let out = tempfile::tempdir().unwrap();
        let root = project.path().join("top.kicad_sch");
        std::fs::write(&root, sheet(&[])).unwrap();
        std::fs::write(project.path().join("top.kicad_pro"), "{}").unwrap();
        std::fs::write(project.path().join("~top.kicad_sch.lck"), "{}").unwrap();
        std::fs::write(project.path().join("~top.kicad_pro.lck"), "{}").unwrap();

        let snapshot = take_snapshot(&root, out.path()).unwrap();
        assert_eq!(snapshot.locks_present.len(), 2);
        assert!(!out.path().join("~top.kicad_pro.lck").exists());
    }

    #[test]
    fn a_sheet_outside_the_project_is_refused() {
        let base = tempfile::tempdir().unwrap();
        let out = tempfile::tempdir().unwrap();
        std::fs::create_dir(base.path().join("project")).unwrap();
        let root = base.path().join("project/top.kicad_sch");
        std::fs::write(&root, sheet(&[("Shared", "../shared.kicad_sch")])).unwrap();
        std::fs::write(base.path().join("shared.kicad_sch"), sheet(&[])).unwrap();
        let error = take_snapshot(&root, out.path()).unwrap_err();
        assert!(
            format!("{error:#}").contains("outside the project"),
            "{error:#}"
        );
    }

    #[test]
    fn a_missing_sheet_is_an_error() {
        let project = tempfile::tempdir().unwrap();
        let out = tempfile::tempdir().unwrap();
        let root = project.path().join("top.kicad_sch");
        std::fs::write(&root, sheet(&[("Gone", "gone.kicad_sch")])).unwrap();
        assert!(take_snapshot(&root, out.path()).is_err());
    }

    #[test]
    fn a_sheet_cycle_is_an_error() {
        let project = tempfile::tempdir().unwrap();
        let out = tempfile::tempdir().unwrap();
        let root = project.path().join("a.kicad_sch");
        std::fs::write(&root, sheet(&[("B", "b.kicad_sch")])).unwrap();
        std::fs::write(
            project.path().join("b.kicad_sch"),
            sheet(&[("A", "a.kicad_sch")]),
        )
        .unwrap();
        let error = take_snapshot(&root, out.path()).unwrap_err();
        assert!(format!("{error:#}").contains("cycle"), "{error:#}");
    }

    /// A sheet used at two places is not a cycle, so it is not refused. That
    /// would be wrong if one use were inside the other, which
    /// `a_sheet_cycle_is_an_error` and `a_sheet_that_names_itself_is_an_error`
    /// cover.
    #[test]
    fn a_reused_sheet_is_copied_once_without_being_a_cycle() {
        let project = tempfile::tempdir().unwrap();
        let out = tempfile::tempdir().unwrap();
        let root = project.path().join("top.kicad_sch");
        std::fs::write(
            &root,
            sheet(&[("A", "same.kicad_sch"), ("B", "same.kicad_sch")]),
        )
        .unwrap();
        std::fs::write(project.path().join("same.kicad_sch"), sheet(&[])).unwrap();
        take_snapshot(&root, out.path()).unwrap();
        assert!(out.path().join("same.kicad_sch").is_file());
    }

    /// A project listing several top-level sheets: eeschema loads them all
    /// when the root is one of them, so the snapshot copies them all. Before,
    /// it copied only the root's sub-sheets beside a project file listing the
    /// others, and kicad-cli listed the root's parts twice (on pic_programmer
    /// with the `power_rail` test schematic as the second sheet, 125
    /// components instead of 64, measured on kicad-cli 10.0.7; see the live
    /// test below).
    #[test]
    fn every_top_level_sheet_the_project_lists_is_copied() {
        let project = tempfile::tempdir().unwrap();
        let out = tempfile::tempdir().unwrap();
        let root = project.path().join("top.kicad_sch");
        std::fs::write(&root, sheet(&[])).unwrap();
        std::fs::write(project.path().join("second.kicad_sch"), sheet(&[])).unwrap();
        std::fs::write(
            project.path().join("top.kicad_pro"),
            r#"{"schematic":{"top_level_sheets":[{"filename":"top.kicad_sch"},{"filename":"second.kicad_sch"}]}}"#,
        )
        .unwrap();
        take_snapshot(&root, out.path()).unwrap();
        assert!(out.path().join("second.kicad_sch").is_file());
    }

    /// eeschema expands project text variables in a sheet's file name.
    #[test]
    fn a_sheet_file_name_with_a_text_variable_is_followed() {
        let project = tempfile::tempdir().unwrap();
        let out = tempfile::tempdir().unwrap();
        std::fs::create_dir(project.path().join("sub")).unwrap();
        let root = project.path().join("top.kicad_sch");
        std::fs::write(&root, sheet(&[("Child", "${D}/child.kicad_sch")])).unwrap();
        std::fs::write(project.path().join("sub/child.kicad_sch"), sheet(&[])).unwrap();
        std::fs::write(
            project.path().join("top.kicad_pro"),
            r#"{"text_variables":{"D":"sub"}}"#,
        )
        .unwrap();
        take_snapshot(&root, out.path()).unwrap();
        assert!(out.path().join("sub/child.kicad_sch").is_file());
    }

    /// A simulation of part of a design gives a wrong answer, so what the
    /// netlist summary only reports, the snapshot refuses.
    #[test]
    fn an_unresolvable_or_unreadable_sheet_is_an_error() {
        let project = tempfile::tempdir().unwrap();
        let out = tempfile::tempdir().unwrap();
        let root = project.path().join("top.kicad_sch");
        std::fs::write(&root, sheet(&[("Child", "${D")])).unwrap();
        let error = take_snapshot(&root, out.path()).unwrap_err();
        assert!(
            format!("{error:#}").contains("cannot be resolved"),
            "{error:#}"
        );
        std::fs::write(&root, sheet(&[("Child", "child.kicad_sch")])).unwrap();
        std::fs::write(project.path().join("child.kicad_sch"), b"(kicad_sch \xff").unwrap();
        let error = take_snapshot(&root, out.path()).unwrap_err();
        assert!(format!("{error:#}").contains("cannot be read"), "{error:#}");
    }

    /// A sheet named by an absolute path outside the project is refused as
    /// one reached by `../` is.
    #[test]
    fn an_absolute_sheet_outside_the_project_is_refused() {
        let base = tempfile::tempdir().unwrap();
        let out = tempfile::tempdir().unwrap();
        std::fs::create_dir(base.path().join("project")).unwrap();
        let shared = base.path().join("shared.kicad_sch");
        std::fs::write(&shared, sheet(&[])).unwrap();
        let root = base.path().join("project/top.kicad_sch");
        std::fs::write(&root, sheet(&[("Shared", &shared.to_string_lossy())])).unwrap();
        let error = take_snapshot(&root, out.path()).unwrap_err();
        assert!(
            error.downcast_ref::<SheetOutsideProject>().is_some(),
            "{error:#}"
        );
    }

    /// A sheet named by an absolute path inside the project is copied with
    /// the sheets below it, and the copy names the copy, so kicad-cli, the
    /// hash and the exclusion flags all read the snapshot.
    #[test]
    fn an_absolute_sheet_inside_the_project_is_copied_and_named_in_the_copy() {
        let project = tempfile::tempdir().unwrap();
        let out = tempfile::tempdir().unwrap();
        std::fs::create_dir(project.path().join("sub")).unwrap();
        let child = project.path().join("sub/a.kicad_sch");
        std::fs::write(&child, sheet(&[("B", "b.kicad_sch")])).unwrap();
        std::fs::write(project.path().join("sub/b.kicad_sch"), sheet(&[])).unwrap();
        let root = project.path().join("top.kicad_sch");
        std::fs::write(&root, sheet(&[("A", &child.to_string_lossy())])).unwrap();
        let snapshot = take_snapshot(&root, out.path()).unwrap();
        assert!(out.path().join("sub/a.kicad_sch").is_file());
        assert!(out.path().join("sub/b.kicad_sch").is_file());
        let copied_root = std::fs::read_to_string(&snapshot.root_sheet).unwrap();
        let slashed = |path: &Path| escape(&path.to_string_lossy().replace('\\', "/"));
        // Relative to the copied root, so the copy holds no temporary path.
        assert!(copied_root.contains("\"sub/a.kicad_sch\""), "{copied_root}");
        assert!(!copied_root.contains(&slashed(&child)), "{copied_root}");
        assert!(!copied_root.contains(&slashed(out.path())), "{copied_root}");
    }

    /// The redirect resolves each sheet file name as the walk does, so a
    /// name laid out over several lines, with a doubled separator, or also
    /// reached by a relative path elsewhere, still names the copy. The
    /// relative name is left as written, which is right because the copy keeps
    /// the folder layout; it would be wrong for a `..` leading outside the
    /// folders the copy keeps, which `copy_destinations` prevents by keeping
    /// every copied sheet below one common folder.
    #[test]
    fn every_spelling_of_an_absolute_sheet_name_is_redirected() {
        let project = tempfile::tempdir().unwrap();
        let out = tempfile::tempdir().unwrap();
        std::fs::create_dir(project.path().join("sub")).unwrap();
        let child = project.path().join("sub").join("a.kicad_sch");
        std::fs::write(&child, sheet(&[])).unwrap();
        let doubled = format!(
            "{}//a.kicad_sch",
            project
                .path()
                .join("sub")
                .to_string_lossy()
                .replace('\\', "/")
        );
        let spread = format!(
            "(kicad_sch (version 20250114) (generator \"eeschema\") \
             (sheet (property\n\t\"Sheetfile\"\n\t\"{doubled}\" (at 0 0 0))) \
             (sheet (property \"Sheetfile\" \"sub/a.kicad_sch\" (at 0 0 0))))"
        );
        let root = project.path().join("top.kicad_sch");
        std::fs::write(&root, spread).unwrap();
        let snapshot = take_snapshot(&root, out.path()).unwrap();
        let copied_root = std::fs::read_to_string(&snapshot.root_sheet).unwrap();
        assert!(!copied_root.contains(&doubled), "{copied_root}");
        assert!(copied_root.contains("\"sub/a.kicad_sch\""), "{copied_root}");
    }

    /// The check after the copy refuses a copied sheet that still names a
    /// project sheet by its absolute path.
    #[test]
    fn a_reference_left_pointing_at_the_project_is_found() {
        let destinations = std::collections::BTreeMap::from([(
            PathBuf::from("/p/sub/a.kicad_sch"),
            PathBuf::from("/copy/sub/a.kicad_sch"),
        )]);
        let variables = std::collections::HashMap::new();
        let text = "(property \"Sheetfile\" \"/p/sub/a.kicad_sch\")";
        assert_eq!(
            absolute_references(text, &variables),
            vec![PathBuf::from("/p/sub/a.kicad_sch")]
        );
        let redirected = redirect_sheet_files(text, &variables, &destinations, Path::new("/copy"));
        assert!(redirected.contains("\"sub/a.kicad_sch\""), "{redirected}");
        assert!(absolute_references(&redirected, &variables)
            .iter()
            .all(|path| !destinations.contains_key(path)));
    }

    /// Two snapshots of one project in two temporary folders hold the same
    /// bytes, so the simulation's `inputs_hash` does not change between runs.
    /// It would change if a copied sheet held the snapshot's own folder, as
    /// an absolute redirect did before review 3.
    #[test]
    fn two_snapshots_of_one_project_hold_the_same_bytes() {
        let project = tempfile::tempdir().unwrap();
        std::fs::create_dir(project.path().join("sub")).unwrap();
        let child = project.path().join("sub").join("a.kicad_sch");
        std::fs::write(&child, sheet(&[("B", "b.kicad_sch")])).unwrap();
        std::fs::write(project.path().join("sub/b.kicad_sch"), sheet(&[])).unwrap();
        let root = project.path().join("top.kicad_sch");
        std::fs::write(&root, sheet(&[("A", &child.to_string_lossy())])).unwrap();
        let read_all = |dir: &Path| {
            let mut files: Vec<(String, Vec<u8>)> = Vec::new();
            for relative in ["top.kicad_sch", "sub/a.kicad_sch", "sub/b.kicad_sch"] {
                files.push((
                    relative.to_string(),
                    std::fs::read(dir.join(relative)).unwrap(),
                ));
            }
            files
        };
        let first = tempfile::tempdir().unwrap();
        let second = tempfile::tempdir().unwrap();
        take_snapshot(&root, first.path()).unwrap();
        take_snapshot(&root, second.path()).unwrap();
        assert_eq!(read_all(first.path()), read_all(second.path()));
    }

    #[test]
    fn a_sheet_that_names_itself_is_an_error() {
        let project = tempfile::tempdir().unwrap();
        let out = tempfile::tempdir().unwrap();
        let root = project.path().join("top.kicad_sch");
        std::fs::write(&root, sheet(&[("Self", "top.kicad_sch")])).unwrap();
        let error = take_snapshot(&root, out.path()).unwrap_err();
        assert!(format!("{error:#}").contains("cycle"), "{error:#}");
    }

    /// A cycle below a second top-level sheet is found too: each top-level
    /// sheet starts a chain of its own.
    #[test]
    fn a_cycle_below_a_second_top_level_sheet_is_an_error() {
        let project = tempfile::tempdir().unwrap();
        let out = tempfile::tempdir().unwrap();
        let root = project.path().join("top.kicad_sch");
        std::fs::write(&root, sheet(&[])).unwrap();
        std::fs::write(
            project.path().join("second.kicad_sch"),
            sheet(&[("C", "c.kicad_sch")]),
        )
        .unwrap();
        std::fs::write(
            project.path().join("c.kicad_sch"),
            sheet(&[("S", "second.kicad_sch")]),
        )
        .unwrap();
        std::fs::write(
            project.path().join("top.kicad_pro"),
            r#"{"schematic":{"top_level_sheets":[{"filename":"top.kicad_sch"},{"filename":"second.kicad_sch"}]}}"#,
        )
        .unwrap();
        let error = take_snapshot(&root, out.path()).unwrap_err();
        assert!(format!("{error:#}").contains("cycle"), "{error:#}");
    }

    /// A sub-sheet's editor lock is disclosed, as the root's is.
    #[test]
    fn a_sub_sheet_lock_is_disclosed() {
        let project = tempfile::tempdir().unwrap();
        let out = tempfile::tempdir().unwrap();
        let root = project.path().join("top.kicad_sch");
        std::fs::write(&root, sheet(&[("C", "child.kicad_sch")])).unwrap();
        std::fs::write(project.path().join("child.kicad_sch"), sheet(&[])).unwrap();
        std::fs::write(project.path().join("~child.kicad_sch.lck"), "{}").unwrap();
        let snapshot = take_snapshot(&root, out.path()).unwrap();
        assert_eq!(
            snapshot.locks_present,
            vec![project.path().join("~child.kicad_sch.lck")]
        );
    }

    /// Paths are compared as written, so a sub-folder that is a link to a
    /// folder elsewhere is part of the project, as KiCad reads it; and as
    /// resolved, so a project opened through a link still owns a sheet named
    /// by its resolved path. Not refusing would be wrong for a sheet outside
    /// the project by both its written and resolved paths, which
    /// `a_sheet_outside_the_project_is_refused` covers.
    #[cfg(unix)]
    #[test]
    fn linked_folders_are_judged_as_kicad_reads_them() {
        let base = tempfile::tempdir().unwrap();
        let real = base.path().join("real");
        let elsewhere = base.path().join("elsewhere");
        std::fs::create_dir_all(&real).unwrap();
        std::fs::create_dir_all(&elsewhere).unwrap();
        std::fs::write(elsewhere.join("ext.kicad_sch"), sheet(&[])).unwrap();
        std::os::unix::fs::symlink(&elsewhere, real.join("sub")).unwrap();
        let named = real.join("named.kicad_sch");
        std::fs::write(&named, sheet(&[])).unwrap();
        std::fs::write(
            real.join("top.kicad_sch"),
            sheet(&[("E", "sub/ext.kicad_sch"), ("N", &named.to_string_lossy())]),
        )
        .unwrap();
        let link = base.path().join("link");
        std::os::unix::fs::symlink(&real, &link).unwrap();
        let out = tempfile::tempdir().unwrap();
        let snapshot = take_snapshot(&link.join("top.kicad_sch"), out.path()).unwrap();
        // The sheet named by the resolved path is copied too, so the copy
        // keeps both spellings' folders below their common folder.
        let copied_dir = snapshot.root_sheet.parent().unwrap();
        assert!(copied_dir.join("sub/ext.kicad_sch").is_file());
        let copied_root = std::fs::read_to_string(&snapshot.root_sheet).unwrap();
        let named_text = escape(&named.to_string_lossy());
        assert!(!copied_root.contains(&named_text), "{copied_root}");
    }

    /// pic_programmer with its sub-sheet named by an absolute path: the
    /// snapshot's export has the parts kicad-cli gives on the project, read
    /// from the copy, and the project folder gains nothing.
    ///
    ///     KICAD_DEMOS=... cargo test -p copperpour-core --lib snapshot_live -- --ignored
    #[tokio::test]
    #[ignore = "needs kicad-cli and KICAD_DEMOS"]
    async fn snapshot_live_reads_an_absolute_sub_sheet_from_the_copy() {
        let demos = PathBuf::from(std::env::var_os("KICAD_DEMOS").unwrap());
        let cli = std::env::var("KICAD_CLI").unwrap_or_else(|_| "kicad-cli".into());
        let tmp = tempfile::tempdir().unwrap();
        let project = tmp.path().join("project");
        std::fs::create_dir(&project).unwrap();
        for entry in std::fs::read_dir(demos.join("pic_programmer"))
            .unwrap()
            .flatten()
        {
            if entry.path().is_file() {
                std::fs::copy(entry.path(), project.join(entry.file_name())).unwrap();
            }
        }
        let root = project.join("pic_programmer.kicad_sch");
        let absolute = project.join("pic_sockets.kicad_sch");
        let text = std::fs::read_to_string(&root).unwrap();
        std::fs::write(
            &root,
            text.replace(
                "\"Sheetfile\" \"pic_sockets.kicad_sch\"",
                &format!("\"Sheetfile\" \"{}\"", escape(&absolute.to_string_lossy())),
            ),
        )
        .unwrap();
        let count =
            |netlist: &str| netlist.matches("(comp ").count() + netlist.matches("(comp\n").count();
        let direct = tmp.path().join("direct");
        std::fs::create_dir(&direct).unwrap();
        let on_project = crate::tools::cli::export_simulation_netlists(
            &cli,
            &root,
            &direct,
            std::time::Duration::from_secs(120),
        )
        .await
        .unwrap();
        let _ = std::fs::remove_file(project.join("pic_programmer.kicad_prl"));
        let before: Vec<_> = std::fs::read_dir(&project)
            .unwrap()
            .flatten()
            .map(|e| e.file_name())
            .collect();
        let copy = tmp.path().join("copy");
        std::fs::create_dir(&copy).unwrap();
        let snapshot = take_snapshot(&root, &copy).unwrap();
        let after: Vec<_> = std::fs::read_dir(&project)
            .unwrap()
            .flatten()
            .map(|e| e.file_name())
            .collect();
        assert_eq!(before.len(), after.len(), "the project gained a file");
        // Proof that kicad-cli reads the copy: the project's sub-sheet is
        // removed, so a run that read it would lose that sheet's parts.
        std::fs::remove_file(&absolute).unwrap();
        let exported = tmp.path().join("exported");
        std::fs::create_dir(&exported).unwrap();
        let on_copy = crate::tools::cli::export_simulation_netlists(
            &cli,
            &snapshot.root_sheet,
            &exported,
            std::time::Duration::from_secs(120),
        )
        .await
        .unwrap();
        assert!(count(&on_project.kicad) > 0);
        assert_eq!(count(&on_copy.kicad), count(&on_project.kicad));
    }

    /// pic_programmer with a second top-level sheet listed in its project:
    /// the simulation's SPICE export of the snapshot has the parts kicad-cli
    /// gives on the project itself, each once.
    ///
    ///     KICAD_DEMOS=... cargo test -p copperpour-core --lib snapshot_live -- --ignored
    #[tokio::test]
    #[ignore = "needs kicad-cli and KICAD_DEMOS"]
    async fn snapshot_live_holds_every_top_level_sheet_once() {
        let demos = PathBuf::from(std::env::var_os("KICAD_DEMOS").unwrap());
        let cli = std::env::var("KICAD_CLI").unwrap_or_else(|_| "kicad-cli".into());
        let tmp = tempfile::tempdir().unwrap();
        let project = tmp.path().join("project");
        std::fs::create_dir(&project).unwrap();
        for entry in std::fs::read_dir(demos.join("pic_programmer"))
            .unwrap()
            .flatten()
        {
            if entry.path().is_file() {
                std::fs::copy(entry.path(), project.join(entry.file_name())).unwrap();
            }
        }
        std::fs::write(
            project.join("second.kicad_sch"),
            include_str!("../../tests/fixtures/power_rail.kicad_sch"),
        )
        .unwrap();
        let pro = project.join("pic_programmer.kicad_pro");
        let mut settings: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(&pro).unwrap()).unwrap();
        settings["schematic"]["top_level_sheets"]
            .as_array_mut()
            .unwrap()
            .push(serde_json::json!({
                "filename": "second.kicad_sch",
                "name": "second",
                "uuid": "57ff400c-e6fe-442a-9fa2-ddb09b4b2c3e"
            }));
        std::fs::write(&pro, settings.to_string()).unwrap();
        let root = project.join("pic_programmer.kicad_sch");

        let count =
            |netlist: &str| netlist.matches("(comp ").count() + netlist.matches("(comp\n").count();
        let direct = tmp.path().join("direct");
        std::fs::create_dir(&direct).unwrap();
        let on_project = crate::tools::cli::export_simulation_netlists(
            &cli,
            &root,
            &direct,
            std::time::Duration::from_secs(120),
        )
        .await
        .unwrap();
        let copy = tmp.path().join("copy");
        std::fs::create_dir(&copy).unwrap();
        let snapshot = take_snapshot(&root, &copy).unwrap();
        let exported = tmp.path().join("exported");
        std::fs::create_dir(&exported).unwrap();
        let on_copy = crate::tools::cli::export_simulation_netlists(
            &cli,
            &snapshot.root_sheet,
            &exported,
            std::time::Duration::from_secs(120),
        )
        .await
        .unwrap();
        assert!(count(&on_project.kicad) > 0);
        assert_eq!(count(&on_copy.kicad), count(&on_project.kicad));
        assert!(
            on_copy.kicad.contains("/second/"),
            "the second sheet is in the copy"
        );
        assert!(!on_copy.spice.contains("U1#1"), "no part is listed twice");
    }

    /// The sequence that failed on Windows: a project resolved by
    /// `canonicalize`, its relative `Sim.Library` rewritten by the snapshot,
    /// then read as an include by the deck check. Uses no kicad-cli, so it
    /// runs on every platform's CI.
    #[test]
    fn a_rewritten_model_path_passes_the_include_check() {
        use crate::simulation::flatten::{flatten, Compatibility, DeckInputs};
        let project = tempfile::tempdir().unwrap();
        let out = tempfile::tempdir().unwrap();
        std::fs::create_dir(project.path().join("models")).unwrap();
        std::fs::write(project.path().join("models/a.lib"), ".model dmod D\n").unwrap();
        let root = project.path().join("top.kicad_sch");
        let source = sheet(&[]);
        let with_library = format!(
            "{} (property \"Sim.Library\" \"models/a.lib\" (at 0 0 0)))",
            source.strip_suffix(')').unwrap()
        );
        std::fs::write(&root, with_library).unwrap();

        let snapshot = take_snapshot(&root, out.path()).unwrap();

        let copy = std::fs::read_to_string(&snapshot.root_sheet).unwrap();
        let value_start = copy.find(SIM_LIBRARY_PROPERTY).unwrap() + SIM_LIBRARY_PROPERTY.len();
        let rest = &copy[value_start..];
        let library = unescape(&rest[..closing_quote(rest).unwrap()]);
        assert!(Path::new(&library).is_absolute(), "{library}");
        let project_dir = project.path().canonicalize().unwrap();
        let deck = flatten(&DeckInputs {
            netlist: &format!(".title t\n.include \"{library}\"\nD1 a 0 dmod\n"),
            testbench: &[],
            project_dir: &project_dir,
            allowed_roots: std::slice::from_ref(&project_dir),
            compatibility: Compatibility::DEFAULT,
            excluded_elements: &[],
        })
        .unwrap();
        assert!(deck.render().contains(".model dmod D"), "{}", deck.render());
    }
}
