//! The sheet files of a schematic hierarchy, found as eeschema finds them, and
//! a private copy of them for kicad-cli.
//!
//! Shared by the hierarchy netlist summary (`tools/sch_export.rs`) and the
//! simulation's snapshot (`simulation/snapshot.rs`), so the two resolve the
//! same project to the same files. Running kicad-cli on a copy keeps its
//! `.kicad_prl` and lock files, and a killed run's partial output, out of the
//! user's project.

use copperpour_sexp::parser::parse_sexp;
use std::path::{Path, PathBuf};

/// The schematic files kicad-cli reads for a netlist of `root`, found the way
/// eeschema finds them (`SCH_IO_KICAD_SEXPR::loadHierarchy` and
/// `EESCHEMA_HELPERS::LoadSchematic`):
/// - a sheet's file name has the project's text variables and
///   `${PROJECTNAME}` expanded, and a relative one is resolved against the
///   folder of the sheet that names it, `..` by its text;
/// - when the project lists more than one top-level sheet in
///   `schematic.top_level_sheets` and `root` is one of them, all of them are
///   loaded, each resolved against the project folder;
/// - a file is loaded once per text of its full path, so a file reached
///   through two folders (a symbolic link) is read in both, with its own
///   sheets resolved against each.
pub(crate) struct SheetHierarchy {
    /// Files to copy, with their absolute paths as written. A file reached
    /// only through an absolute sheet path is not listed: the copy names it
    /// by the same absolute path, so kicad-cli reads it where it is.
    pub(crate) copied: Vec<PathBuf>,
    /// Files reached only through an absolute sheet path (or below one),
    /// which kicad-cli reads where they are. A file also reached through a
    /// relative path is in `copied` alone.
    pub(crate) in_place: Vec<PathBuf>,
    /// Sheets that name a sheet containing them, with the path of sheets
    /// that leads there; the repeated sheet is not followed again.
    pub(crate) cycles: Vec<String>,
    /// Referenced sheet files that do not exist. kicad-cli leaves them out
    /// without a message (measured on kicad-cli 10.0.7).
    pub(crate) missing: Vec<PathBuf>,
    /// Sheet files that exist but could not be read or parsed, with the
    /// reason; the sheets they name are unknown.
    pub(crate) unread: Vec<String>,
    /// Sheet file names the walk cannot resolve as KiCad would, with the
    /// sheet that names them; not followed and not copied.
    pub(crate) unresolved: Vec<String>,
    /// The file name of every sheet the walk met, found or not, to compare
    /// with the sheets kicad-cli lists in its netlist.
    pub(crate) file_names: std::collections::BTreeSet<String>,
    /// Why the project file exists but was not used, if so.
    pub(crate) project_unread: Option<String>,
}

/// More sheet files than any real design has. A symbolic link that names its
/// own folder makes the paths grow with each level; the system's limit on
/// links in one path (40 on Linux) ends that first, and this ends it where
/// no such limit applies.
pub(crate) const MAX_SHEET_FILES: usize = 10_000;

/// Larger than any real sheet file; a larger one is reported, not read.
pub(crate) const MAX_SHEET_BYTES: u64 = 256 * 1024 * 1024;

/// Total read by one walk, which bounds its time as well as its memory.
pub(crate) const MAX_WALK_BYTES: u64 = 1024 * 1024 * 1024;

/// Larger than any real project file.
pub(crate) const MAX_PROJECT_FILE_BYTES: u64 = 16 * 1024 * 1024;

pub(crate) fn sheet_hierarchy(root: &Path) -> anyhow::Result<SheetHierarchy> {
    let root = written_absolute(root)?;
    let project_file = root.with_extension("kicad_pro");
    let mut project_unread = None;
    // Checked before reading: a FIFO would block the read, and a link to a
    // device would fill memory.
    let project: serde_json::Value = match std::fs::metadata(&project_file) {
        Err(_) => serde_json::Value::Null,
        Ok(metadata) if !metadata.is_file() => anyhow::bail!(
            "the project file {} is not a regular file",
            project_file.display()
        ),
        Ok(metadata) if metadata.len() > MAX_PROJECT_FILE_BYTES => anyhow::bail!(
            "the project file {} is larger than {MAX_PROJECT_FILE_BYTES} bytes",
            project_file.display()
        ),
        Ok(_) => match std::fs::read_to_string(&project_file)
            .map_err(|error| error.to_string())
            .and_then(|text| serde_json::from_str(&text).map_err(|error| error.to_string()))
        {
            Ok(project) => project,
            Err(error) => {
                project_unread = Some(format!(
                    "The project file {} could not be read: {error}",
                    project_file.display()
                ));
                serde_json::Value::Null
            }
        },
    };
    let mut variables = std::collections::HashMap::new();
    if let Some(table) = project["text_variables"].as_object() {
        for (name, value) in table {
            if let Some(value) = value.as_str() {
                variables.insert(name.clone(), value.to_string());
            }
        }
    }
    // Without a project file kicad-cli expands `${PROJECTNAME}` to nothing
    // (measured on kicad-cli 10.0.7: `${PROJECTNAME}_amp.kicad_sch` was
    // loaded as `_amp.kicad_sch`).
    let project_name = match project_file.file_stem().and_then(|stem| stem.to_str()) {
        Some(stem) if project_file.is_file() => stem.to_string(),
        _ => String::new(),
    };
    variables.insert("PROJECTNAME".to_string(), project_name);
    let project_dir = root.parent().unwrap_or_else(|| Path::new("/"));

    let mut hierarchy = SheetHierarchy {
        copied: Vec::new(),
        in_place: Vec::new(),
        cycles: Vec::new(),
        missing: Vec::new(),
        unread: Vec::new(),
        unresolved: Vec::new(),
        file_names: std::collections::BTreeSet::new(),
        project_unread,
    };
    // (file, copied, the sheets above it): a file is copied unless an
    // absolute path led to it.
    let mut queue: Vec<(PathBuf, bool, Vec<PathBuf>)> = vec![(root.clone(), true, Vec::new())];
    let declared: Vec<&str> = project["schematic"]["top_level_sheets"]
        .as_array()
        .map(|sheets| {
            sheets
                .iter()
                .filter_map(|s| s["filename"].as_str())
                .collect()
        })
        .unwrap_or_default();
    let named = declared
        .iter()
        .any(|file| crate::tools::same_schematic_document(&project_dir.join(file), &root));
    if declared.len() > 1 && named {
        for file in declared.iter().rev() {
            match sheet_reference(file, project_dir) {
                Ok((path, absolute)) => queue.push((path, !absolute, Vec::new())),
                Err(reason) => hierarchy.unresolved.push(format!(
                    "{file} (top-level sheet in {}): {reason}",
                    project_file.display()
                )),
            }
        }
    }

    // Keyed on the copy flag too: a file first reached through an absolute
    // path, and so not copied, must still be copied when a relative path
    // reaches it as well.
    let mut seen = std::collections::HashSet::new();
    let mut bytes_read = 0u64;
    while let Some((file, copied, above)) = queue.pop() {
        if !seen.insert((file.clone(), copied)) {
            continue;
        }
        if let Some(name) = file.file_name() {
            hierarchy
                .file_names
                .insert(name.to_string_lossy().into_owned());
        }
        if seen.len() > MAX_SHEET_FILES {
            anyhow::bail!(
                "more than {MAX_SHEET_FILES} sheet files are reachable from {}; a symbolic \
                 link that names its own folder makes the paths grow with each level",
                root.display()
            );
        }
        let metadata = match std::fs::metadata(&file) {
            Ok(metadata) if metadata.is_file() => metadata,
            _ => {
                hierarchy.missing.push(file);
                continue;
            }
        };
        if metadata.len() > MAX_SHEET_BYTES {
            hierarchy.unread.push(format!(
                "{}: larger than {MAX_SHEET_BYTES} bytes",
                file.display()
            ));
            continue;
        }
        bytes_read += metadata.len();
        if bytes_read > MAX_WALK_BYTES {
            anyhow::bail!(
                "the sheet files reachable from {} hold more than {MAX_WALK_BYTES} bytes",
                root.display()
            );
        }
        // Read directly rather than through `read_schematic`, whose shared
        // lock lives in Copperpour's state folder: a failure there would
        // drop every sheet below this one.
        let text = match std::fs::read(&file) {
            Ok(bytes) => bytes,
            Err(error) => {
                hierarchy
                    .unread
                    .push(format!("{}: {error}", file.display()));
                continue;
            }
        };
        // A sheet that does not parse is still copied, so kicad-cli meets the
        // same file, but the sheets it names cannot be listed.
        if copied {
            hierarchy.copied.push(file.clone());
        } else {
            hierarchy.in_place.push(file.clone());
        }
        let tree = match std::str::from_utf8(&text)
            .map_err(|error| error.to_string())
            .and_then(|text| parse_sexp(text).map_err(|error| error.to_string()))
        {
            Ok(tree) => tree,
            Err(error) => {
                hierarchy.unread.push(format!(
                    "{}: not a readable schematic: {error}",
                    file.display()
                ));
                continue;
            }
        };
        let dir = file.parent().unwrap_or_else(|| Path::new("/"));
        for name in copperpour_sexp::schematic::sheet_files(&tree) {
            let resolved = expand_text_variables(name, &variables)
                .and_then(|expanded| sheet_reference(&expanded, dir));
            match resolved {
                Ok((path, _)) if path == file || above.contains(&path) => {
                    let chain: Vec<String> = above
                        .iter()
                        .chain([&file, &path])
                        .map(|sheet| sheet.display().to_string())
                        .collect();
                    hierarchy.cycles.push(chain.join(" > "));
                }
                Ok((path, absolute)) => {
                    let mut below = above.clone();
                    below.push(file.clone());
                    queue.push((path, copied && !absolute, below));
                }
                Err(reason) => hierarchy
                    .unresolved
                    .push(format!("{name} (in {}): {reason}", file.display())),
            }
        }
    }
    hierarchy.missing.sort();
    hierarchy.missing.dedup();
    hierarchy.in_place.sort();
    hierarchy.in_place.dedup();
    let copied = &hierarchy.copied;
    hierarchy.in_place.retain(|file| !copied.contains(file));
    // The same chain is found twice when its sheets are walked both as
    // copied and as read in place.
    hierarchy.cycles.sort();
    hierarchy.cycles.dedup();
    Ok(hierarchy)
}

/// A sheet file name resolved against `dir`, and whether it was absolute.
/// A Windows name with a drive but no root (`D:file`), or a root but no
/// drive (`\file`), is refused: in the copy it would resolve against the
/// temporary folder's drive or current folder, not the project's.
pub(crate) fn sheet_reference(name: &str, dir: &Path) -> Result<(PathBuf, bool), String> {
    let path = Path::new(name);
    let prefixed = matches!(
        path.components().next(),
        Some(std::path::Component::Prefix(_))
    );
    if !path.is_absolute() && (path.has_root() || prefixed) {
        return Err(
            "names a drive without its root folder, or a root folder without its \
                    drive, which the copy cannot reproduce"
                .to_string(),
        );
    }
    let resolved = written_absolute(&dir.join(path)).map_err(|error| error.to_string())?;
    Ok((resolved, path.is_absolute()))
}

/// `${NAME}` replaced by its value from `variables`, the plain form of
/// KiCad's `ExpandTextVars`. An unknown name is left as written, as KiCad
/// leaves it. Anything this does not reproduce is refused rather than
/// guessed: an escape (`\${`), an expression (`@{`), a nested or unclosed
/// `${`, or a value that itself holds a variable.
pub(crate) fn expand_text_variables(
    text: &str,
    variables: &std::collections::HashMap<String, String>,
) -> Result<String, String> {
    let unsupported = || {
        Err(
            "uses text-variable syntax beyond a plain ${NAME}, which this check does not \
             resolve"
                .to_string(),
        )
    };
    if text.contains("\\${") || text.contains("\\@{") || text.contains("@{") {
        return unsupported();
    }
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(start) = rest.find("${") {
        let Some(length) = rest[start + 2..].find('}') else {
            return unsupported();
        };
        let name = &rest[start + 2..start + 2 + length];
        if name.is_empty() || name.contains(['$', '{']) {
            return unsupported();
        }
        out.push_str(&rest[..start]);
        match variables.get(name) {
            Some(value) if value.contains("${") || value.contains("@{") => return unsupported(),
            Some(value) => out.push_str(value),
            None => out.push_str(&rest[start..start + 3 + length]),
        }
        rest = &rest[start + 3 + length..];
    }
    out.push_str(rest);
    Ok(out)
}

/// Copy the files of `hierarchy` (whose root is `root`) into `into`, and
/// return the copied root, so that kicad-cli can read the design without
/// writing into the user's project.
///
/// Each file keeps its path relative to the deepest folder that holds them
/// all, so a sheet reference such as `../common/power.kicad_sch` resolves
/// inside the copy as it does in the project. The project file is copied
/// beside the root, for its text variables and top-level sheets.
///
/// What differs from a run on the project itself: a field or value using
/// `${FILEPATH}` or `${VCSHASH}` resolves against the copy, which is in a
/// temporary folder outside any git repository.
pub(crate) fn copy_hierarchy(
    root: &Path,
    hierarchy: &SheetHierarchy,
    into: &Path,
    rewrite: Option<&dyn Fn(&str) -> String>,
) -> anyhow::Result<PathBuf> {
    use anyhow::Context as _;
    let root = written_absolute(root)?;
    let mut common = root
        .parent()
        .context("schematic has no parent folder")?
        .to_path_buf();
    for file in &hierarchy.copied {
        while !file.starts_with(&common) {
            if !common.pop() {
                anyhow::bail!(
                    "the sheets {} and {} share no folder, so they cannot be copied together",
                    root.display(),
                    file.display()
                );
            }
        }
    }
    let place =
        |file: &Path| -> anyhow::Result<PathBuf> { Ok(into.join(file.strip_prefix(&common)?)) };
    for file in &hierarchy.copied {
        let destination = place(file)?;
        if let Some(parent) = destination.parent() {
            std::fs::create_dir_all(parent)?;
        }
        match rewrite {
            None => {
                std::fs::copy(file, &destination)
                    .with_context(|| format!("cannot copy sheet {}", file.display()))?;
            }
            Some(rewrite) => {
                let source = std::fs::read_to_string(file)
                    .with_context(|| format!("cannot read sheet {}", file.display()))?;
                std::fs::write(&destination, rewrite(&source))
                    .with_context(|| format!("cannot copy sheet {}", file.display()))?;
            }
        }
    }
    let copied_root = place(&root)?;
    let project = root.with_extension("kicad_pro");
    if project.is_file() {
        std::fs::copy(&project, copied_root.with_extension("kicad_pro"))
            .with_context(|| format!("cannot copy {}", project.display()))?;
    }
    Ok(copied_root)
}

/// `path` made absolute, with `.` dropped and each `..` removing the folder
/// name before it, without following symbolic links.
pub(crate) fn written_absolute(path: &Path) -> std::io::Result<PathBuf> {
    let mut resolved = PathBuf::new();
    for component in std::path::absolute(path)?.components() {
        match component {
            std::path::Component::CurDir => {}
            std::path::Component::ParentDir => {
                resolved.pop();
            }
            other => resolved.push(other),
        }
    }
    Ok(resolved)
}
