//! Citations of documents by files that are not documents: code, agent
//! instructions, workflows. `[citations]` names the files.
//!
//! A citation is a document's own name standing whole: its id, or its path
//! from the project root with the directory written out. A bare file name is
//! not one, since it names whichever file of that name the reader has in mind.
//! A path opening `./` or `../` says it is read from the citing file's
//! directory, and is. Nothing is inferred from how a text looks, so an id that
//! is an ordinary word is cited wherever the word stands.

use std::borrow::Cow;
use std::cmp::Reverse;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::ops::Range;
use std::path::{Path, PathBuf};

use aho_corasick::AhoCorasick;
use rayon::prelude::*;
use schemars::JsonSchema;
use serde::Serialize;

use crate::builder::scanner::{ProjectFiles, Proposed, ScopeScan, entry_of, scan_citing};
use crate::config::Config;
use crate::diff::GraphDiff;
use crate::error::{Error, Result};
use crate::git::Ignored;
use crate::model::{Graph, ReferenceLocation};
use crate::mutate::Planned;

/// One line naming a document: by its id or path in a file outside the graph,
/// or by its path in a document's own text where that makes no reference.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, JsonSchema)]
pub struct Citation {
    /// The citing file, from the project root.
    pub path: String,
    pub line: usize,
    /// The name as written there.
    pub cites: String,
    #[serde(skip)]
    name: Name,
}

/// What a citation names a document by, once read from where it stands.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Name {
    Id(String),
    Path(String),
}

impl Citation {
    pub fn by_path(&self) -> bool {
        matches!(self.name, Name::Path(_))
    }
}

/// The files read for citations, and what they cite.
#[derive(Debug, Clone, Default)]
pub struct Citations {
    pub files: Vec<CitingFile>,
    /// In path and line order.
    pub sites: Vec<Citation>,
    /// The documents `[citations]` names.
    pub documents: Vec<PathBuf>,
}

/// A file read for citations.
#[derive(Debug, Clone)]
pub struct CitingFile {
    /// From the project root, as `[citations]` names it.
    path: PathBuf,
    /// The file that path leads to.
    file: PathBuf,
}

/// The names one set of documents answers to.
#[derive(Default)]
struct Names {
    ids: BTreeSet<String>,
    paths: BTreeSet<String>,
}

impl Names {
    /// The names of documents given as a path and an id.
    fn of(documents: impl IntoIterator<Item = (String, String)>) -> Self {
        let (paths, ids) = documents.into_iter().unzip();
        Self { ids, paths }
    }

    fn of_graph(graph: &Graph) -> Self {
        Self::of(graph.nodes().values().map(|node| {
            (
                crate::path_guard::forward_string(&node.path),
                node.id.clone(),
            )
        }))
    }

    fn holds(&self, name: &Name) -> bool {
        match name {
            Name::Id(id) => self.ids.contains(id),
            Name::Path(path) => self.paths.contains(path),
        }
    }

    fn with(mut self, more: Self) -> Self {
        self.ids.extend(more.ids);
        self.paths.extend(more.paths);
        self
    }
}

/// [`Names`], compiled to be looked for.
struct Finder {
    /// Each spelling the automaton holds and the name it stands for, by the
    /// automaton's own index.
    spelled: Vec<Name>,
    spellings: AhoCorasick,
    paths: BTreeSet<String>,
    /// How many bytes the longest path takes, however it is written.
    longest: usize,
}

/// One place in a text a document's name stands.
struct Standing {
    at: Range<usize>,
    name: Name,
}

impl Finder {
    fn new(names: Names) -> Result<Self> {
        let paths = names.paths.iter().filter(|path| path.contains('/'));
        let (patterns, spelled): (Vec<String>, Vec<Name>) = names
            .ids
            .iter()
            .map(|id| (id.clone(), Name::Id(id.clone())))
            .chain(paths.flat_map(|path| {
                spellings(path).map(|spelling| (spelling.into_owned(), Name::Path(path.clone())))
            }))
            .unzip();
        Ok(Self {
            spelled,
            spellings: AhoCorasick::new(patterns).map_err(|e| {
                Error::Internal(format!("the documents' names did not compile: {e}"))
            })?,
            longest: (names.paths.iter().flat_map(|path| spellings(path)))
                .map(|spelling| spelling.len())
                .max()
                .unwrap_or_default(),
            paths: names.paths,
        })
    }

    /// The places the text of the file at `path` writes a name, in order.
    fn standing_in(&self, path: &str, text: &str) -> Vec<Standing> {
        let mut standing: Vec<Standing> = self
            .spellings
            .find_overlapping_iter(text)
            .filter(|found| stands_alone(text, found.range()))
            .map(|found| Standing {
                at: found.range(),
                name: self.spelled[found.pattern().as_usize()].clone(),
            })
            .chain(self.relative_paths(path, text))
            .collect();
        // Of names standing in one another the longest is what was written: a
        // document named `Plan` is not cited by the path `docs/Big Plan.md`.
        standing.sort_by_key(|found| (found.at.start, Reverse(found.at.end)));
        let mut end = 0;
        standing.retain(|found| {
            let outermost = found.at.end > end;
            end = end.max(found.at.end);
            outermost
        });
        standing
    }

    /// The citations one file's text makes, one per line and name.
    fn cited_in(&self, path: &str, text: &str) -> Vec<Citation> {
        let mut found: Vec<Citation> = Vec::new();
        let (mut line, mut counted) = (1, 0);
        for Standing { at, name } in self.standing_in(path, text) {
            line += text[counted..at.start].matches('\n').count();
            counted = at.start;
            let mut on_line = found.iter().rev().take_while(|c| c.line == line);
            if !on_line.any(|c| c.name == name) {
                found.push(Citation {
                    path: path.into(),
                    line,
                    cites: text[at].into(),
                    name,
                });
            }
        }
        found
    }

    /// The paths `text` writes from the directory of the file it is in, each
    /// opening `./` or `../`.
    fn relative_paths(&self, path: &str, text: &str) -> Vec<Standing> {
        let directory: Vec<&str> = match path.rsplit_once('/') {
            Some((directory, _)) => directory.split('/').collect(),
            None => Vec::new(),
        };
        let mut found = Vec::new();
        let mut read = 0;
        for (at, _) in text.match_indices("./") {
            let start = at - usize::from(text[..at].ends_with('.'));
            if start < read {
                continue;
            }
            let mut base = directory.clone();
            let mut rest = start;
            let mut inside = !joined_before(text, start);
            loop {
                if text[rest..].starts_with("./") {
                    rest += 2;
                } else if text[rest..].starts_with("../") {
                    rest += 3;
                    inside &= base.pop().is_some();
                } else {
                    break;
                }
            }
            read = rest;
            if !inside {
                continue;
            }
            let mut base = base.join("/");
            if !base.is_empty() {
                base.push('/');
            }
            if let Some((path, end)) = self.path_at(&base, text, rest) {
                found.push(Standing {
                    at: start..end,
                    name: Name::Path(path),
                });
            }
        }
        found
    }

    /// The longest path that is `base` and then what `text` holds from `start`,
    /// and where in `text` it ends. Asked of the paths by lookup: a bundle can
    /// hold a relative path on every line, and few lead to a document.
    fn path_at(&self, base: &str, text: &str, start: usize) -> Option<(String, usize)> {
        let limit = text.floor_char_boundary(start + self.longest);
        let mut window = text[start..limit].split('\n').next().unwrap_or_default();
        if let Some(slash) = window.find('/') {
            let directory = unlinked(base, &window[..=slash]);
            let below = self.paths.range(directory.clone()..).next();
            if !below.is_some_and(|path| path.starts_with(&directory)) {
                window = &window[..slash];
            }
        }
        let ends = window.char_indices().rev().map(|(at, c)| at + c.len_utf8());
        ends.filter(|end| !joined_after(text, start + end))
            .find_map(|end| {
                let written = &window[..end];
                [format!("{base}{written}"), unlinked(base, written)]
                    .into_iter()
                    .find(|path| self.paths.contains(path))
                    .map(|path| (path, start + end))
            })
    }
}

/// `base` and then `written`, read as a link writes it.
fn unlinked(base: &str, written: &str) -> String {
    format!("{base}{}", written.replace("%20", " "))
}

/// How a path is written: as it is, and in a link, which holds no space.
fn spellings(path: &str) -> impl Iterator<Item = Cow<'_, str>> {
    let linked = path.contains(' ').then(|| path.replace(' ', "%20").into());
    std::iter::once(path.into()).chain(linked)
}

/// Whether the name standing at `at` is a word of its own and not a part of a
/// longer one.
fn stands_alone(text: &str, at: Range<usize>) -> bool {
    !joined_before(text, at.start) && !joined_after(text, at.end)
}

fn joined_before(text: &str, start: usize) -> bool {
    let edge = text[start..].chars().next();
    let before = text[..start].chars().next_back();
    let joined = before
        .zip(edge)
        .is_some_and(|(c, edge)| c == '.' || joins(c, edge));
    joined || pinned_to_a_commit(&text[..start])
}

/// Whether `before` ends by naming a commit as `git show` takes one before a
/// path: `0123abc:`, `0123abc~2:`, `0123abc^:`. The path is then the file that
/// commit holds, which no change takes away. A branch or a tag reads as any
/// word before a colon does, so only an object name says it.
fn pinned_to_a_commit(before: &str) -> bool {
    let Some(mut revision) = before.strip_suffix(':') else {
        return false;
    };
    let digits = |c: char| c.is_ascii_digit();
    while let Some(child) = revision.trim_end_matches(digits).strip_suffix(['~', '^']) {
        revision = child;
    }
    let outside = revision.trim_end_matches(|c: char| c.is_ascii_hexdigit());
    (7..=64).contains(&(revision.len() - outside.len()))
        && !outside.ends_with(|c: char| c.is_alphanumeric() || c == '_')
}

/// A sentence's full stop ends the word before it.
fn joined_after(text: &str, end: usize) -> bool {
    let edge = text[..end].chars().next_back();
    let after = text[end..].trim_start_matches('.').chars().next();
    after.zip(edge).is_some_and(|(c, edge)| joins(c, edge))
}

/// Whether `outside`, beside the character `edge` a name begins or ends with,
/// carries the word on. A letter of another script does not: a Korean particle
/// follows a path without a space, as Japanese runs up to one.
fn joins(outside: char, edge: char) -> bool {
    let letter = outside.is_alphanumeric() || is_accent(outside);
    "_-/".contains(outside) || letter && (is_latin(outside) || !is_latin(edge))
}

/// Whether `c` belongs to a word written in Latin letters: all of ASCII, the
/// accented letters, and the accents that combine with one.
fn is_latin(c: char) -> bool {
    matches!(c, '\0'..='\u{24f}' | '\u{1e00}'..='\u{1eff}') || is_accent(c)
}

fn is_accent(c: char) -> bool {
    matches!(c, '\u{300}'..='\u{36f}')
}

/// The files `[citations]` names, read for the names of `graph`'s documents.
pub(crate) struct Reading {
    pub(crate) citations: Citations,
    /// Files and directories the scan admits that could not be read.
    pub(crate) unread: Vec<String>,
    /// Why git could not say which of the files it ignores.
    pub(crate) unasked: Option<std::io::Error>,
    /// Every file `[citations]` names, the documents among them included.
    pub(crate) scan: ScopeScan,
}

/// Read what cites the documents of `graph`, in the project `files` holds.
/// `checkout` is the root of the ref's checkout they are in, where they are.
pub(crate) fn read(
    files: ProjectFiles<'_>,
    checkout: Option<&Path>,
    config: &Config,
    graph: &Graph,
) -> Result<Reading> {
    // A ref's checkout holds only what the ref records.
    let ignored = match checkout {
        Some(_) => Ok(Ignored::default()),
        None => Ignored::under(files.root()),
    };
    let (ignored, unasked) = match ignored {
        // Of a project it ignores whole, git says nothing about any one file.
        Ok(ignored) if ignored.all() => (Ignored::default(), None),
        Ok(ignored) => (ignored, None),
        Err(error) => (Ignored::default(), Some(error)),
    };
    let (scan, unreadable) = scan_citing(files, checkout, &ignored, config)?;
    let proposal = Proposal::of(files);
    let citing = beside_the_documents(files.root(), &proposal, graph, &scan.paths);
    let documents: Vec<PathBuf> = (scan.paths.iter())
        .filter(|path| graph.node_by_path(path).is_some())
        .cloned()
        .collect();
    let (mut sites, mut unread) = cite(&proposal, &citing, Names::of_graph(graph))?;
    let written: Vec<CitingFile> = files_at(files.root(), &documents)
        .into_iter()
        .map(|(document, _)| document)
        .collect();
    let (mentions, _) = cite(&proposal, &written, Names::of_graph(graph))?;
    sites.extend(
        mentions
            .into_iter()
            .filter(|mention| mention.by_path() && !is_referred_to(graph, mention)),
    );
    sites.sort_by(|a, b| (&a.path, a.line).cmp(&(&b.path, b.line)));
    unread.extend(
        unreadable
            .iter()
            .map(|path| crate::path_guard::forward_string(path)),
    );
    Ok(Reading {
        citations: Citations {
            files: citing,
            sites,
            documents,
        },
        unread,
        unasked,
        scan,
    })
}

/// Whether the document `mention` stands in refers to the one it names from the
/// same place, so that an edge says it already.
fn is_referred_to(graph: &Graph, mention: &Citation) -> bool {
    let Name::Path(named) = &mention.name else {
        return false;
    };
    let node = |path: &str| graph.node_by_path(Path::new(path));
    let (Some(source), Some(named)) = (node(&mention.path), node(named)) else {
        return false;
    };
    graph
        .outgoing_edges(&source.id)
        .iter()
        .filter(|edge| edge.target.id() == Some(named.id.as_str()))
        .flat_map(|edge| &edge.references)
        .any(|reference| match reference.location {
            ReferenceLocation::Body {
                start_line,
                end_line,
            } => (start_line..=end_line).contains(&mention.line),
            ReferenceLocation::Frontmatter { .. } => mention.line < source.body_start_line,
        })
}

/// A proposal, by the file each part of it is about: a citing path can be a
/// link to that file.
struct Proposal<'a> {
    contents: HashMap<PathBuf, &'a str>,
    removed: HashSet<PathBuf>,
}

impl<'a> Proposal<'a> {
    fn of(files: ProjectFiles<'a>) -> Self {
        let mut contents = HashMap::new();
        let mut removed = HashSet::new();
        for (path, proposed) in files.overlay() {
            match proposed {
                Proposed::Content(text) => {
                    let paths = std::slice::from_ref(path);
                    let file = files_at(files.root(), paths).remove(0).0.file;
                    contents.insert(file, text.as_str());
                }
                Proposed::Opaque => {}
                // What goes is the entry named, be it a link or the file.
                Proposed::Absent => {
                    removed.insert(entry_of(files.root(), path));
                }
            }
        }
        Self { contents, removed }
    }
}

/// Those of `named` that are no document of `graph`, whose own references are
/// its edges, each file once and under its own path where that is named: a link
/// to a document, or to another file named here, is that file again. A link to
/// a file the proposal removes holds nothing.
fn beside_the_documents(
    root: &Path,
    proposal: &Proposal<'_>,
    graph: &Graph,
    named: &[PathBuf],
) -> Vec<CitingFile> {
    let documents: Vec<PathBuf> = graph
        .nodes()
        .values()
        .map(|node| node.path.clone())
        .chain(
            graph
                .parse_failures()
                .iter()
                .map(|f| PathBuf::from(&f.path)),
        )
        .collect();
    let mut taken: HashSet<PathBuf> = files_at(root, &documents)
        .into_iter()
        .map(|(document, _)| document.file)
        .chain(proposal.removed.iter().cloned())
        .collect();
    let (linked, own): (Vec<_>, Vec<_>) = files_at(root, named)
        .into_iter()
        .partition(|(_, linked)| *linked);
    let mut citing: Vec<CitingFile> = own
        .into_iter()
        .chain(linked)
        .filter_map(|(citing, _)| taken.insert(citing.file.clone()).then_some(citing))
        .collect();
    citing.sort_by(|a, b| a.path.cmp(&b.path));
    citing
}

/// The file each of `paths` leads to, and whether a link does. A directory is
/// resolved once, not once for every file in it.
fn files_at(root: &Path, paths: &[PathBuf]) -> Vec<(CitingFile, bool)> {
    let resolved = |path: PathBuf| std::fs::canonicalize(&path).unwrap_or(path);
    let real_root = resolved(root.to_path_buf());
    let parents: HashSet<&Path> = paths.iter().filter_map(|path| path.parent()).collect();
    let directories: HashMap<&Path, PathBuf> = parents
        .into_par_iter()
        .map(|directory| (directory, resolved(root.join(directory))))
        .collect();
    paths
        .par_iter()
        .map(|path| {
            let directory = path.parent().and_then(|parent| directories.get(parent));
            let entry = match (directory, path.file_name()) {
                (Some(directory), Some(name)) => directory.join(name),
                _ => root.join(path),
            };
            let link = std::fs::symlink_metadata(&entry).is_ok_and(|entry| entry.is_symlink());
            let file = if link { resolved(entry) } else { entry };
            // Component by component: a canonical Windows path takes no `/`.
            let linked = file != real_root.join(path.components().collect::<PathBuf>());
            let path = path.clone();
            (CitingFile { path, file }, linked)
        })
        .collect()
}

/// How far into a file git looks for the NUL byte that makes it binary.
const BINARY_WINDOW: usize = 8000;

/// What `citing` makes of `names`, and the files that could not be read. A
/// binary file cites nothing, and bytes of a text that are not UTF-8 end the
/// word they stand beside.
fn cite(
    proposal: &Proposal<'_>,
    citing: &[CitingFile],
    names: Names,
) -> Result<(Vec<Citation>, Vec<String>)> {
    let finder = Finder::new(names)?;
    let read: Vec<std::result::Result<Vec<Citation>, String>> = citing
        .par_iter()
        .map(|CitingFile { path, file }| {
            let path = crate::path_guard::forward_string(path);
            if let Some(text) = proposal.contents.get(file) {
                return Ok(finder.cited_in(&path, text));
            }
            let bytes = std::fs::read(file).map_err(|_| path.clone())?;
            if bytes[..bytes.len().min(BINARY_WINDOW)].contains(&0) {
                return Ok(Vec::new());
            }
            Ok(finder.cited_in(&path, &String::from_utf8_lossy(&bytes)))
        })
        .collect();
    let mut sites = Vec::new();
    let mut unread = Vec::new();
    for file in read {
        match file {
            Ok(found) => sites.extend(found),
            Err(path) => unread.push(path),
        }
    }
    Ok((sites, unread))
}

/// What still names each of `documents` (a path and an id), none of which
/// `graph` holds under that name, in the order given: asked of the files
/// `graph` was read beside, `None` where none was read for citations.
pub(crate) fn of_removed(
    files: ProjectFiles<'_>,
    graph: &Graph,
    documents: &[(&str, &str)],
) -> Result<Option<Vec<Vec<Citation>>>> {
    let Some(Citations { files: citing, .. }) = graph.citations() else {
        return Ok(None);
    };
    if citing.is_empty() || documents.is_empty() {
        return Ok(Some(vec![Vec::new(); documents.len()]));
    }
    let removed = Names::of(
        documents
            .iter()
            .map(|(path, id)| (path.to_string(), id.to_string())),
    );
    let standing = Names::of_graph(graph);
    let names = Names::of_graph(graph).with(removed);
    // The standing names are looked for too: a removed one inside a longer one
    // that stands is not what was written.
    let (mut sites, _) = cite(&Proposal::of(files), citing, names)?;
    sites.retain(|site| !standing.holds(&site.name));
    Ok(Some(
        documents
            .iter()
            .map(|(path, id)| {
                sites
                    .iter()
                    .filter(|site| match &site.name {
                        Name::Id(named) => named == id,
                        Name::Path(named) => named == path,
                    })
                    .cloned()
                    .collect()
            })
            .collect(),
    ))
}

/// A citation of a name the project answered to before a change and does not
/// after it.
pub struct BrokenCitation {
    pub citation: Citation,
    /// The document the name stood for.
    pub document: String,
    /// Where that document stands now, if it moved.
    pub moved_to: Option<String>,
}

/// The citations `diff` broke: of a document it removed, or of the path of one
/// it moved. A path the project still holds a file at is not broken, and
/// neither is any name of a document that stopped parsing, which is reported
/// as that.
pub(crate) fn broken(
    graph: &Graph,
    diff: &GraphDiff,
    files: ProjectFiles<'_>,
) -> Result<Vec<BrokenCitation>> {
    let unparsed = |path: &str| graph.parse_failures().iter().any(|f| f.path == path);
    let gone: Vec<(&str, &str, Option<&str>)> = diff
        .removed_nodes
        .iter()
        .filter(|node| !unparsed(&node.path))
        .map(|node| (node.path.as_str(), node.id.as_str(), None))
        .chain(diff.path_changes.iter().map(|moved| {
            (
                moved.from.as_str(),
                moved.id.as_str(),
                Some(moved.to.as_str()),
            )
        }))
        .collect();
    let documents: Vec<(&str, &str)> = gone.iter().map(|(path, id, _)| (*path, *id)).collect();
    let cited = of_removed(files, graph, &documents)?;
    let mut broken: Vec<BrokenCitation> = gone
        .iter()
        .zip(cited.into_iter().flatten())
        .flat_map(|((path, id, to), sites)| {
            let stands = files.holds(Path::new(path), false);
            sites
                .into_iter()
                .filter(move |site| !(stands && site.by_path()))
                .map(|citation| BrokenCitation {
                    citation,
                    document: (*id).into(),
                    moved_to: to.map(Into::into),
                })
        })
        .collect();
    broken.sort_by(|a, b| {
        let site = |c: &BrokenCitation| (c.citation.path.clone(), c.citation.line);
        site(a).cmp(&site(b))
    });
    Ok(broken)
}

/// A citing file, and its text once every path of a moved document in it is the
/// one the document has now.
pub struct Repointed {
    /// The file, as its citations name it.
    pub citing: String,
    pub plan: Planned,
}

/// The files outside `graph` that cite the document at `from` by its path, each
/// repointed to `to`: a move changes where the document stands and not which
/// one is meant. A path written from the citing file's directory stays written
/// so. An id is left alone, since the document keeps it or no longer has it.
///
/// Left out, and so left standing, is a file whose text cannot be given back
/// byte for byte or that lies outside the project, `nodex.toml`, by which the
/// move is judged, and every file where `to` holds a character `from` did not
/// and a string or a link may have to escape.
pub fn repoint(root: &Path, graph: &Graph, from: &str, to: &str) -> Result<Vec<Repointed>> {
    let moved = Name::Path(from.to_string());
    let Some(citations) = graph.citations() else {
        return Ok(Vec::new());
    };
    let citing: HashSet<&str> = (citations.sites.iter())
        .filter(|site| site.name == moved)
        .map(|site| site.path.as_str())
        .collect();
    let plain = |c: char| c.is_alphanumeric() || "/._-".contains(c);
    if citing.is_empty() || !to.chars().all(|c| plain(c) || from.contains(c)) {
        return Ok(Vec::new());
    }
    let finder = Finder::new(Names::of_graph(graph))?;
    let real_root = std::fs::canonicalize(root).map_err(|source| Error::Io {
        path: root.to_path_buf(),
        source,
    })?;
    let mut repointed = Vec::new();
    for CitingFile { path, file } in &citations.files {
        let path = crate::path_guard::forward_string(path);
        if !citing.contains(path.as_str()) {
            continue;
        }
        let Ok(inside) = file.strip_prefix(&real_root) else {
            continue;
        };
        let read = std::fs::read(file).map(String::from_utf8);
        let (false, Ok(Ok(text))) = (inside == Path::new(crate::CONFIG_FILE), read) else {
            continue;
        };
        let directory = Path::new(&path).parent().unwrap_or(Path::new(""));
        let mut content = text.clone();
        for Standing { at, name } in finder.standing_in(&path, &text).into_iter().rev() {
            if name == moved {
                let written = respelled(&text[at.clone()], directory, to);
                content.replace_range(at, &written);
            }
        }
        if content != text {
            repointed.push(Repointed {
                citing: path,
                plan: Planned::verbatim(inside.to_path_buf(), content, &text),
            });
        }
    }
    Ok(repointed)
}

/// `to`, written the way `written` writes a path in a file in `directory`.
fn respelled(written: &str, directory: &Path, to: &str) -> String {
    let path = if written.starts_with("./") || written.starts_with("../") {
        let relative = crate::reference_rewrite::relative_from(directory, Path::new(to));
        match relative.starts_with("../") {
            true => relative,
            false => format!("./{relative}"),
        }
    } else {
        to.to_string()
    };
    match written.contains("%20") {
        true => path.replace(' ', "%20"),
        false => path,
    }
}

/// Where `documents`, each a path and the text a move leaves there, still write
/// the path `from` the moved document had: in words no link and no
/// `[[parser.link_patterns]]` makes a reference, which a move can name and not
/// rewrite, since a record keeps the path of its day.
pub fn left_in_documents(
    graph: &Graph,
    from: &str,
    documents: impl IntoIterator<Item = (String, String)>,
) -> Result<Vec<Citation>> {
    let finder = Finder::new(Names::of_graph(graph))?;
    Ok((documents.into_iter())
        .flat_map(|(path, text)| finder.cited_in(&path, &text))
        .filter(|citation| matches!(&citation.name, Name::Path(path) if path == from))
        .collect())
}

/// The documents a file `[citations]` reads names from its own directory at
/// `from` and no longer names from `to`, where a move takes it, a line for each
/// spelling. `before` and `after` are its text on either side: a link is
/// respelled on the way, and a path in any other words stands as it was.
pub fn lost_to_a_move(
    graph: &Graph,
    (from, before): (&str, &str),
    (to, after): (&str, &str),
) -> Result<Vec<String>> {
    let read = graph.citations().is_some_and(|citations| {
        let files = citations.files.iter().map(|citing| &citing.path);
        (files.chain(&citations.documents)).any(|path| path == Path::new(from))
    });
    if !read {
        return Ok(Vec::new());
    }
    let finder = Finder::new(Names::of_graph(graph))?;
    let written: BTreeSet<(&str, String)> = (finder.relative_paths(from, before).into_iter())
        .filter_map(|standing| match standing.name {
            Name::Path(named) if named != from => Some((&before[standing.at], named)),
            _ => None,
        })
        .collect();
    let held = finder.relative_paths(to, after);
    let mut lost: BTreeMap<(&str, String), Vec<String>> = BTreeMap::new();
    for standing in finder.relative_paths(from, after) {
        let still = |kept: &Standing| kept.at == standing.at && kept.name == standing.name;
        let Name::Path(named) = &standing.name else {
            continue;
        };
        let spelled = (&after[standing.at.clone()], named.clone());
        if written.contains(&spelled) && !held.iter().any(still) {
            let line = 1 + after[..standing.at.start].matches('\n').count();
            lost.entry(spelled).or_default().push(line.to_string());
        }
    }
    Ok(lost
        .into_iter()
        .map(|((cites, named), lines)| {
            format!(
                "{to} writes {cites:?} at line {}, which named {named} from {from} and does not \
                 from there: edit it by hand",
                lines.join(", ")
            )
        })
        .collect())
}

/// Each citation a rename or a retarget left as it was, by file, with the
/// lines to edit.
pub fn left_standing<'a>(citations: impl IntoIterator<Item = &'a Citation>) -> Vec<String> {
    let mut files: BTreeMap<(&str, &str), Vec<String>> = BTreeMap::new();
    for citation in citations {
        files
            .entry((&citation.path, &citation.cites))
            .or_default()
            .push(citation.line.to_string());
    }
    files
        .into_iter()
        .map(|((path, cites), lines)| {
            format!(
                "{path} still cites {cites:?} at line {}: edit it by hand",
                lines.join(", ")
            )
        })
        .collect()
}

impl Citations {
    /// The index of each document's citations, by id.
    pub(crate) fn by_document(&self, graph: &Graph) -> BTreeMap<String, Vec<usize>> {
        let mut index: BTreeMap<String, Vec<usize>> = BTreeMap::new();
        for (position, site) in self.sites.iter().enumerate() {
            let id = match &site.name {
                Name::Id(id) => Some(id.as_str()),
                Name::Path(path) => graph
                    .node_by_path(Path::new(path))
                    .map(|node| node.id.as_str()),
            };
            if let Some(id) = id {
                index.entry(id.to_string()).or_default().push(position);
            }
        }
        index
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cited(path: &str, text: &str) -> Vec<(usize, String)> {
        let names = Names::of(
            [
                ("docs/adr/0001-use-kafka.md", "adr-0001"),
                ("docs/결정.md", "결정-1"),
                ("README.md", "readme"),
                ("docs/Big Plan (v2).md", "big plan"),
                ("docs/plan.md", "Plan"),
            ]
            .map(|(path, id)| (path.to_string(), id.to_string())),
        );
        Finder::new(names)
            .unwrap()
            .cited_in(path, text)
            .into_iter()
            .map(|c| (c.line, c.cites))
            .collect()
    }

    #[test]
    fn a_name_is_cited_only_as_a_whole_word() {
        for text in [
            "// adr-0001",
            "see `adr-0001`.",
            "(adr-0001),",
            "adr-0001을 따른다",
            "adr-0001#why",
            "adr-0001:12",
        ] {
            assert_eq!(cited("src/a.rs", text), [(1, "adr-0001".into())], "{text}");
        }
        for text in [
            "adr-00012",
            "x-adr-0001",
            "adr-0001-draft",
            "adr-0001.md",
            "v/adr-0001",
            "éadr-0001",
            "adr-0001é",
            "adr-0001\u{301}",
        ] {
            assert!(cited("src/a.rs", text).is_empty(), "{text}");
        }
        assert_eq!(cited("a.rs", "결정-1을 본다"), [(1, "결정-1".into())]);
        assert_eq!(
            cited("a.rs", "\n\nthe big plan\n"),
            [(3, "big plan".into())]
        );
    }

    #[test]
    fn a_path_is_found_whatever_characters_it_holds() {
        for text in [
            "docs/Big Plan (v2).md",
            "[plan](docs/Big%20Plan%20(v2).md)",
            "../docs/Big Plan (v2).md.",
            "[plan](../docs/Big%20Plan%20(v2).md)",
        ] {
            let found = cited("src/a.rs", text);
            assert_eq!(found.len(), 1, "{text}: {found:?}");
        }
        assert_eq!(
            cited("a.rs", "詳細はdocs/결정.mdを参照"),
            [(1, "docs/결정.md".into())]
        );
        assert!(cited("a.rs", "새docs/결정.mdx").is_empty());
    }

    #[test]
    fn a_path_pinned_to_a_commit_names_the_file_that_commit_holds() {
        for revision in [
            "0123abc",
            "0123abc~2",
            "0123abc^",
            "0123abc^2~1",
            "01234567",
        ] {
            for path in ["docs/plan.md", "./docs/plan.md"] {
                let text = format!("git show {revision}:{path}");
                assert!(cited("a.rs", &text).is_empty(), "{text}");
            }
        }
        for before in ["main", "v1.2", "see", "HEAD~1", "0123ab", "x0123abc", ""] {
            let text = format!("{before}:docs/plan.md");
            assert_eq!(cited("a.rs", &text).len(), 1, "{text}");
        }
        assert_eq!(cited("a.rs", "0123abc: docs/plan.md").len(), 1);
    }

    #[test]
    fn a_path_is_read_from_the_root_or_from_where_it_says() {
        let path = "docs/adr/0001-use-kafka.md";
        for (file, text) in [
            ("src/a.rs", "docs/adr/0001-use-kafka.md"),
            ("src/a.rs", "@docs/adr/0001-use-kafka.md를"),
            ("src/deep/a.rs", "../../docs/adr/0001-use-kafka.md#x"),
            ("docs/run.sh", "./adr/0001-use-kafka.md"),
            ("docs/adr/x.sh", "\"./../adr/0001-use-kafka.md\""),
        ] {
            let found = cited(file, text);
            assert_eq!(found.len(), 1, "{file}: {text}");
            assert!(path.ends_with(found[0].1.trim_start_matches(['.', '/'])));
        }
        for (file, text) in [
            (
                "src/a.rs",
                "https://host/blob/main/docs/adr/0001-use-kafka.md",
            ),
            ("src/a.rs", "../../docs/adr/0001-use-kafka.md"),
            ("docs/run.sh", "adr/0001-use-kafka.md"),
            ("src/a.rs", "README.md"),
        ] {
            assert!(cited(file, text).is_empty(), "{file}: {text}");
        }
        assert_eq!(cited("a.rs", "./README.md"), [(1, "./README.md".into())]);
    }
}
