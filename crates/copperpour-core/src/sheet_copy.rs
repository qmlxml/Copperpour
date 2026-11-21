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
    /// Files reached through relative sheet paths, with their absolute paths
    /// as written: [`copy_hierarchy`] copies these.
    pub(crate) copied: Vec<PathBuf>,
    /// Files reached only through an absolute sheet path (or below one). A
    /// file also reached through a relative path is in `copied` alone. Each
    /// tool decides: the netlist summary leaves these where they are, since
    /// the copy names them by the same absolute path; the simulation copies
    /// them and points the copy's references at the copies.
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
    /// The bytes the walk read from each file in `copied` and `in_place`.
    /// The copy writes these rather than reading the files again, so it
    /// copies what was checked.
    pub(crate) contents: std::collections::HashMap<PathBuf, Vec<u8>>,
    /// The text variables a sheet file name is expanded with.
    pub(crate) variables: std::collections::HashMap<String, String>,
}

/// How many entries a list in a [`SheetHierarchy`] keeps before the rest is
/// counted in one last entry, so a crafted design cannot make an enormous
/// message.
pub(crate) const MAX_LISTED: usize = 100;

/// How many sheets of a cycle's chain are named, counted from the repeated
/// sheet back up.
const MAX_CHAIN_SHOWN: usize = 20;

/// The sheets above a queued sheet, shared between the entries below one
/// sheet rather than copied for each.
struct Above {
    path: PathBuf,
    up: Option<std::rc::Rc<Above>>,
}

fn chain(above: &Option<std::rc::Rc<Above>>) -> impl Iterator<Item = &Path> {
    std::iter::successors(above.as_deref(), |node| node.up.as_deref())
        .map(|node| node.path.as_path())
}

/// `items` kept to [`MAX_LISTED`] entries, the rest counted in one more.
fn bounded(items: &mut Vec<String>) {
    if items.len() > MAX_LISTED {
        let more = items.len() - MAX_LISTED;
        items.truncate(MAX_LISTED);
        items.push(format!("and {more} more"));
    }
}

/// Limit for reading and copying the sheets, before kicad-cli starts. A
/// read from a network share whose server stopped answering can block
/// without end; the thread stays blocked, but the call is answered.
pub(crate) const WALK_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(300);

/// How many walks may run at once, counting those whose call already gave
/// up on them. Each one holds a thread of tokio's blocking pool (512
/// threads), which other tools need too, so a walk blocked on a storage
/// device that does not answer must not be followed by more without limit.
pub(crate) const MAX_WALKS_RUNNING: usize = 8;

static WALKS_RUNNING: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

/// Why [`run_walk`] gave no result.
#[derive(Debug, thiserror::Error)]
pub(crate) enum WalkFailure {
    #[error(
        "reading and copying the schematic's sheets did not finish within {limit} s; a sheet \
         file may be on a storage device or network share that does not respond. The thread \
         reading it stays blocked until the read returns ({running} such reads are running now, \
         of at most {MAX_WALKS_RUNNING})"
    )]
    TimedOut { limit: u64, running: usize },
    #[error(
        "{running} earlier reads of sheet files are still running, probably blocked on a storage \
         device or network share that does not respond, so no further read is started until one \
         ends; restoring the share, or restarting the server, ends them"
    )]
    TooManyRunning { running: usize },
}

/// A sheet hierarchy the simulation will not run on. The netlist summary
/// reports the walk's problems as warnings, apart from its limits (files,
/// bytes, the project file), which stop both tools with this error.
#[derive(Debug, thiserror::Error)]
#[error("{0}")]
pub(crate) struct SheetHierarchyInvalid(pub String);

/// Run `work` (a walk and copy) on a blocking thread, giving up after
/// [`WALK_TIMEOUT`], and counting it in [`WALKS_RUNNING`] until it ends.
pub(crate) async fn run_walk<T: Send + 'static>(
    work: impl FnOnce() -> anyhow::Result<T> + Send + 'static,
) -> anyhow::Result<T> {
    run_walk_with(&WALKS_RUNNING, MAX_WALKS_RUNNING, WALK_TIMEOUT, work).await
}

async fn run_walk_with<T: Send + 'static>(
    counter: &'static std::sync::atomic::AtomicUsize,
    max_running: usize,
    limit: std::time::Duration,
    work: impl FnOnce() -> anyhow::Result<T> + Send + 'static,
) -> anyhow::Result<T> {
    use std::sync::atomic::Ordering::SeqCst;
    struct Release(&'static std::sync::atomic::AtomicUsize);
    impl Drop for Release {
        fn drop(&mut self) {
            self.0.fetch_sub(1, SeqCst);
        }
    }
    let running = counter.fetch_add(1, SeqCst);
    let release = Release(counter);
    if running >= max_running {
        return Err(WalkFailure::TooManyRunning { running }.into());
    }
    let task = tokio::task::spawn_blocking(move || {
        let _release = release;
        work()
    });
    match tokio::time::timeout(limit, task).await {
        Ok(joined) => joined?,
        Err(_) => Err(WalkFailure::TimedOut {
            limit: limit.as_secs(),
            running: counter.load(SeqCst),
        }
        .into()),
    }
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
        Ok(metadata) if !metadata.is_file() => {
            return Err(SheetHierarchyInvalid(format!(
                "the project file {} is not a regular file",
                project_file.display()
            ))
            .into())
        }
        Ok(metadata) if metadata.len() > MAX_PROJECT_FILE_BYTES => {
            return Err(SheetHierarchyInvalid(format!(
                "the project file {} is larger than {MAX_PROJECT_FILE_BYTES} bytes",
                project_file.display()
            ))
            .into())
        }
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
        contents: std::collections::HashMap::new(),
        variables: std::collections::HashMap::new(),
    };
    // (file, copied, the sheets above it): a file is copied unless an
    // absolute path led to it.
    let mut queue: Vec<(PathBuf, bool, Option<std::rc::Rc<Above>>)> =
        vec![(root.clone(), true, None)];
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
                Ok((path, absolute)) => queue.push((path, !absolute, None)),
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
            return Err(SheetHierarchyInvalid(format!(
                "more than {MAX_SHEET_FILES} sheet files are reachable from {}; a symbolic \
                 link that names its own folder makes the paths grow with each level",
                root.display()
            ))
            .into());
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
            return Err(SheetHierarchyInvalid(format!(
                "the sheet files reachable from {} hold more than {MAX_WALK_BYTES} bytes",
                root.display()
            ))
            .into());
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
        let text = hierarchy.contents.entry(file.clone()).or_insert(text);
        let tree = match std::str::from_utf8(text)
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
                Ok((path, _)) if path == file || chain(&above).any(|sheet| sheet == path) => {
                    let mut shown: Vec<String> = chain(&above)
                        .take(MAX_CHAIN_SHOWN)
                        .map(|sheet| sheet.display().to_string())
                        .collect();
                    shown.reverse();
                    shown.push(file.display().to_string());
                    shown.push(path.display().to_string());
                    hierarchy.cycles.push(shown.join(" > "));
                }
                Ok((path, absolute)) => {
                    let below = Some(std::rc::Rc::new(Above {
                        path: file.clone(),
                        up: above.clone(),
                    }));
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
    let copied: std::collections::HashSet<&PathBuf> = hierarchy.copied.iter().collect();
    hierarchy.in_place.retain(|file| !copied.contains(file));
    // The same chain is found twice when its sheets are walked both as
    // copied and as read in place.
    hierarchy.cycles.sort();
    hierarchy.cycles.dedup();
    hierarchy.unresolved.sort();
    hierarchy.unresolved.dedup();
    bounded(&mut hierarchy.cycles);
    bounded(&mut hierarchy.unresolved);
    bounded(&mut hierarchy.unread);
    hierarchy.variables = variables;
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

/// Sheet file names on only one side of: the sheets kicad-cli lists in the
/// netlist's `(design (sheet … (title_block (source "<file name>"))))`, and
/// the sheets the walk met. kicad-cli records only the file name, without
/// its folder, so a sheet resolved to the right name in the wrong folder is
/// not caught here. Names the walk could not resolve are left out: they are
/// already reported.
pub(crate) fn sheet_disagreements(
    netlist: &str,
    walked: &std::collections::BTreeSet<String>,
) -> Vec<String> {
    let Ok(root) = parse_sexp(netlist) else {
        return Vec::new();
    };
    let export = if root.head() == Some("export") {
        &root
    } else {
        match root.find("export") {
            Some(export) => export,
            None => return Vec::new(),
        }
    };
    let loaded: std::collections::BTreeSet<String> = export
        .find("design")
        .map(|design| design.find_all("sheet"))
        .unwrap_or_default()
        .into_iter()
        .filter_map(|sheet| sheet.find("title_block")?.find_str("source"))
        .filter_map(|source| {
            Path::new(source)
                .file_name()
                .map(|name| name.to_string_lossy().into_owned())
        })
        .collect();
    let mut items: Vec<String> = loaded
        .difference(walked)
        .map(|name| format!("{name}: loaded by kicad-cli, not found to copy"))
        .collect();
    items.extend(
        walked
            .difference(&loaded)
            .map(|name| format!("{name}: found to copy, not loaded by kicad-cli")),
    );
    items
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
    rewrite: Option<SheetRewrite<'_>>,
) -> anyhow::Result<PathBuf> {
    use anyhow::Context as _;
    let CopyLayout {
        destinations,
        copied_root,
        ..
    } = copy_destinations(root, &hierarchy.copied, into)?;
    for (file, destination) in &destinations {
        let bytes = hierarchy
            .contents
            .get(file)
            .with_context(|| format!("the walk did not read sheet {}", file.display()))?;
        if let Some(parent) = destination.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let written = match rewrite {
            None => std::fs::write(destination, bytes),
            Some(rewrite) => {
                let source = std::str::from_utf8(bytes)
                    .with_context(|| format!("sheet {} is not UTF-8", file.display()))?;
                std::fs::write(destination, rewrite(file, source))
            }
        };
        written.with_context(|| format!("cannot copy sheet {}", file.display()))?;
    }
    let root = written_absolute(root)?;
    let project = root.with_extension("kicad_pro");
    if project.is_file() {
        std::fs::copy(&project, copied_root.with_extension("kicad_pro"))
            .with_context(|| format!("cannot copy {}", project.display()))?;
    }
    Ok(copied_root)
}

/// A change applied to each copied sheet's text: given the sheet's path in the
/// project and its text, the text to write.
pub(crate) type SheetRewrite<'a> = &'a dyn Fn(&Path, &str) -> String;

/// Where [`copy_hierarchy`] puts each of `copied` (and the root) under
/// `into`: each file keeps its path relative to the deepest folder that
/// holds them all and the root's folder.
pub(crate) fn copy_destinations(
    root: &Path,
    copied: &[PathBuf],
    into: &Path,
) -> anyhow::Result<CopyLayout> {
    use anyhow::Context as _;
    let root = written_absolute(root)?;
    let mut common = root
        .parent()
        .context("schematic has no parent folder")?
        .to_path_buf();
    for file in copied {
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
    let mut destinations = std::collections::BTreeMap::new();
    for file in copied {
        destinations.insert(file.clone(), place(file)?);
    }
    Ok(CopyLayout {
        destinations,
        copied_root: place(&root)?,
        common,
    })
}

/// Where [`copy_destinations`] puts each file.
pub(crate) struct CopyLayout {
    /// Each copied file's path in the project, and its copy's path.
    pub(crate) destinations: std::collections::BTreeMap<PathBuf, PathBuf>,
    /// The copy of the root sheet.
    pub(crate) copied_root: PathBuf,
    /// The folder in the project that the copy folder stands for: a path in
    /// the copy is this folder's path with the copy folder in its place.
    pub(crate) common: PathBuf,
}

/// Copy the project's library tables (`sym-lib-table`, `fp-lib-table`) from
/// `project_dir` into `copy_dir`, with `${KIPRJMOD}` and `$(KIPRJMOD)` replaced
/// by `project_dir`, so kicad-cli on the copy finds the project's own
/// libraries where they are. Without them ERC on a copy reports every symbol
/// and footprint from a project library as missing: 190 violations instead of
/// 44 on pic_programmer (kicad-cli 10.0.8).
///
/// - The folder is written as it is, back slashes included. kicad-cli 10.0.8
///   reads a table's strings without unescaping (a folder named `back\slash`
///   worked written raw and failed written `back\\slash`), which is also how
///   it expands `${KIPRJMOD}` itself. KiCad's development branch unescapes
///   them since 2026-09-20 (`library_table_parser.cpp`), so a release with
///   that change needs the folder escaped; recorded in `docs/BACKLOG.md`. A
///   folder containing `"` cannot be written unescaped, so it is refused.
/// - A row of type `Table`, which loads another table file, is pointed at a
///   rewritten copy of that table kept in `copy_dir/.copperpour-tables/`, so
///   its own rows name the project too. Nothing is written outside
///   `copy_dir`. Each table is copied once (by its resolved path), at most
///   [`MAX_NESTED_TABLES`] in all; a nested table that does not exist or is
///   not a regular file of at most 16 MB is left named as it is, as KiCad
///   then skips it on the project too.
/// - The rows are found in the file's text as kicad-cli 10.0.8 reads it,
///   without unescaping, rather than through this crate's parser.
pub(crate) fn copy_library_tables(project_dir: &Path, copy_dir: &Path) -> anyhow::Result<()> {
    let live = project_dir.to_string_lossy().into_owned();
    if live.contains('"') {
        return Err(SheetHierarchyInvalid(format!(
            "the project folder {} contains a double quote, which cannot be written into a \
             library table for the copy",
            project_dir.display()
        ))
        .into());
    }
    let mut copier = TableCopier {
        live,
        nested_dir: copy_dir.join(".copperpour-tables"),
        copied: std::collections::HashMap::new(),
    };
    for name in ["sym-lib-table", "fp-lib-table"] {
        let table = project_dir.join(name);
        match std::fs::metadata(&table) {
            Err(_) => continue,
            Ok(metadata) if !metadata.is_file() || metadata.len() > MAX_PROJECT_FILE_BYTES => {
                return Err(SheetHierarchyInvalid(format!(
                    "the library table {} is not a regular file of at most \
                     {MAX_PROJECT_FILE_BYTES} bytes",
                    table.display()
                ))
                .into())
            }
            Ok(_) => {}
        }
        let text = copier.rewrite(&table)?;
        std::fs::write(copy_dir.join(name), text)
            .map_err(|error| anyhow::anyhow!("cannot copy {}: {error}", table.display()))?;
    }
    Ok(())
}

/// How many nested tables one copy follows in all. Each is copied once, so
/// a table that names itself, or tables naming each other, end at once.
pub(crate) const MAX_NESTED_TABLES: usize = 64;

struct TableCopier {
    live: String,
    nested_dir: PathBuf,
    /// Each nested table copied so far, by its resolved path in the project,
    /// with the path of its copy.
    copied: std::collections::HashMap<PathBuf, PathBuf>,
}

impl TableCopier {
    /// `table`'s text for the copy: each `Table` row pointed at a copy of the
    /// table it names, then `${KIPRJMOD}` replaced by the project folder.
    fn rewrite(&mut self, table: &Path) -> anyhow::Result<String> {
        let source = std::fs::read_to_string(table)
            .map_err(|error| anyhow::anyhow!("cannot read {}: {error}", table.display()))?;
        let mut out = String::with_capacity(source.len());
        let mut last = 0;
        for (span, uri) in nested_table_uris(&source) {
            let expanded = uri
                .replace("${KIPRJMOD}", &self.live)
                .replace("$(KIPRJMOD)", &self.live);
            if !Path::new(&expanded).is_absolute() {
                // Relative to the parent table's folder: on the project that
                // fails too (measured on kicad-cli 10.0.8), so it is kept.
                continue;
            }
            let Some(copy) = self.copy_nested(Path::new(&expanded))? else {
                continue;
            };
            out.push_str(&source[last..span.start]);
            out.push_str(&copy.to_string_lossy());
            last = span.end;
        }
        out.push_str(&source[last..]);
        Ok(out
            .replace("${KIPRJMOD}", &self.live)
            .replace("$(KIPRJMOD)", &self.live))
    }

    /// The path of `table`'s copy, copying it the first time; `None` when it
    /// is not a regular file of at most 16 MB.
    fn copy_nested(&mut self, table: &Path) -> anyhow::Result<Option<PathBuf>> {
        let resolved = written_absolute(table)?;
        if let Some(copy) = self.copied.get(&resolved) {
            return Ok(Some(copy.clone()));
        }
        match std::fs::metadata(&resolved) {
            Ok(metadata) if metadata.is_file() && metadata.len() <= MAX_PROJECT_FILE_BYTES => {}
            _ => return Ok(None),
        }
        if self.copied.len() >= MAX_NESTED_TABLES {
            return Err(SheetHierarchyInvalid(format!(
                "the library tables load more than {MAX_NESTED_TABLES} other tables"
            ))
            .into());
        }
        let name = resolved
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_default();
        let copy = self
            .nested_dir
            .join(format!("{}-{name}", self.copied.len()));
        // Recorded before the copy is written, so a table that names itself
        // gets this path rather than a second copy.
        self.copied.insert(resolved.clone(), copy.clone());
        let text = self.rewrite(&resolved)?;
        std::fs::create_dir_all(&self.nested_dir)?;
        std::fs::write(&copy, text)
            .map_err(|error| anyhow::anyhow!("cannot copy {}: {error}", resolved.display()))?;
        Ok(Some(copy))
    }
}

/// The URI value spans of every `(lib …)` row of `(type "Table")` in a
/// library table's text, read as kicad-cli 10.0.8 reads it: a string runs to
/// the next `"`, with no escapes.
fn nested_table_uris(text: &str) -> Vec<(std::ops::Range<usize>, String)> {
    let bytes = text.as_bytes();
    let mut found = Vec::new();
    let mut from = 0;
    while let Some(offset) = text[from..].find("(lib") {
        let start = from + offset;
        // The row ends at the parenthesis that closes it, outside strings.
        let mut depth = 0usize;
        let mut in_string = false;
        let mut end = text.len();
        for (index, byte) in bytes.iter().enumerate().skip(start) {
            match byte {
                b'"' => in_string = !in_string,
                b'(' if !in_string => depth += 1,
                b')' if !in_string => {
                    depth -= 1;
                    if depth == 0 {
                        end = index + 1;
                        break;
                    }
                }
                _ => {}
            }
        }
        let row = &text[start..end];
        from = end.max(start + 1);
        let is_table = row
            .split("(type")
            .nth(1)
            .is_some_and(|rest| rest.trim_start().starts_with("\"Table\""));
        if !is_table {
            continue;
        }
        let Some(uri_at) = row.find("(uri") else {
            continue;
        };
        let after = &row[uri_at + "(uri".len()..];
        let Some(quote) = after.find('"') else {
            continue;
        };
        if !after[..quote].trim().is_empty() {
            continue;
        }
        let value_start = start + uri_at + "(uri".len() + quote + 1;
        let Some(length) = text[value_start..end].find('"') else {
            continue;
        };
        found.push((
            value_start..value_start + length,
            text[value_start..value_start + length].to_string(),
        ));
    }
    found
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

#[cfg(test)]
mod tests {
    use super::*;

    fn sheets(files: &[String]) -> String {
        let mut text = String::from("(kicad_sch (version 20250114) (generator \"eeschema\")\n");
        for file in files {
            text.push_str(&format!("  (sheet (property \"Sheetfile\" \"{file}\"))\n"));
        }
        text.push_str(")\n");
        text
    }

    /// A walk past its limit is answered with the count of reads still
    /// running; while that count is at its limit, no further walk starts.
    /// Starting none is right then, since each blocked read holds a thread
    /// other tools need; it would be wrong while a slot is free, which the
    /// last call checks once the blocked reads end.
    #[tokio::test]
    async fn blocked_walks_are_counted_and_limited() {
        static COUNTER: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
        let (release, wait) = std::sync::mpsc::channel::<()>();
        let wait = std::sync::Arc::new(std::sync::Mutex::new(wait));
        let blocked = |wait: std::sync::Arc<std::sync::Mutex<std::sync::mpsc::Receiver<()>>>| {
            move || {
                let _ = wait.lock().unwrap().recv();
                Ok(())
            }
        };
        let limit = std::time::Duration::from_millis(200);
        let error = run_walk_with(&COUNTER, 1, limit, blocked(wait.clone()))
            .await
            .unwrap_err();
        assert!(
            matches!(
                error.downcast_ref::<WalkFailure>(),
                Some(WalkFailure::TimedOut { running: 1, .. })
            ),
            "{error:#}"
        );
        let error = run_walk_with(&COUNTER, 1, limit, || Ok(()))
            .await
            .unwrap_err();
        assert!(
            matches!(
                error.downcast_ref::<WalkFailure>(),
                Some(WalkFailure::TooManyRunning { running: 1 })
            ),
            "{error:#}"
        );
        release.send(()).unwrap();
        for _ in 0..100 {
            if COUNTER.load(std::sync::atomic::Ordering::SeqCst) == 0 {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
        run_walk_with(&COUNTER, 1, limit, || Ok(())).await.unwrap();
    }

    /// A chain 2,000 sheets deep in which every sheet also names a shared
    /// sheet and the root: the walk shares the list of sheets above each
    /// entry instead of copying it (a copy per entry grew to 1.17 GB at depth
    /// 5,000 in review 2), and the cycle list is cut to its limit with each
    /// chain cut to its last sheets.
    #[test]
    fn a_deep_design_with_many_cycles_stays_bounded() {
        let tmp = tempfile::tempdir().unwrap();
        let depth = 2_000;
        std::fs::write(tmp.path().join("leaf.kicad_sch"), sheets(&[])).unwrap();
        for level in 0..depth {
            let mut children = vec!["leaf.kicad_sch".to_string(), "s0.kicad_sch".to_string()];
            if level + 1 < depth {
                children.push(format!("s{}.kicad_sch", level + 1));
            }
            std::fs::write(
                tmp.path().join(format!("s{level}.kicad_sch")),
                sheets(&children),
            )
            .unwrap();
        }
        let started = std::time::Instant::now();
        let hierarchy = sheet_hierarchy(&tmp.path().join("s0.kicad_sch")).unwrap();
        assert!(started.elapsed() < std::time::Duration::from_secs(30));
        assert_eq!(hierarchy.copied.len(), depth + 1);
        assert_eq!(hierarchy.cycles.len(), MAX_LISTED + 1);
        assert_eq!(
            hierarchy.cycles.last().unwrap(),
            &format!("and {} more", depth - MAX_LISTED)
        );
        for cycle in &hierarchy.cycles[..MAX_LISTED] {
            assert!(cycle.split(" > ").count() <= MAX_CHAIN_SHOWN + 2, "{cycle}");
        }
    }
}
