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

use crate::builder::scanner::{ProjectFiles, ScopeScan, scan_citing};
use crate::config::Config;
use crate::diff::GraphDiff;
use crate::error::{Error, Result};
use crate::model::Graph;

/// One line of a file outside the graph naming a document.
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
    pub files: Vec<PathBuf>,
    pub sites: Vec<Citation>,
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

    /// These names, without the ones `standing` answers to.
    fn without(mut self, standing: &Self) -> Self {
        self.ids.retain(|id| !standing.ids.contains(id));
        self.paths.retain(|path| !standing.paths.contains(path));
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
            paths: names.paths,
        })
    }

    /// The citations one file's text makes, one per line and name.
    fn cited_in(&self, path: &str, text: &str) -> Vec<Citation> {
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

        let mut found: Vec<Citation> = Vec::new();
        let (mut line, mut counted) = (1, 0);
        for Standing { at, name } in standing {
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
            let below = self.paths.range(base.clone()..);
            let longest = below
                .take_while(|path| path.starts_with(&base))
                .flat_map(|path| {
                    spellings(&path[base.len()..]).map(move |spelling| (path, spelling))
                })
                .filter(|(_, spelling)| text[rest..].starts_with(spelling.as_ref()))
                .map(|(path, spelling)| (path, rest + spelling.len()))
                .filter(|(_, end)| !joined_after(text, *end))
                .max_by_key(|(_, end)| *end);
            if let Some((path, end)) = longest {
                found.push(Standing {
                    at: start..end,
                    name: Name::Path(path.clone()),
                });
            }
        }
        found
    }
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
    before
        .zip(edge)
        .is_some_and(|(c, edge)| c == '.' || joins(c, edge))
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
    "_-/".contains(outside) || outside.is_alphanumeric() && (outside.is_ascii() || !edge.is_ascii())
}

/// The files `[citations]` names, read for the names of `graph`'s documents.
pub(crate) struct Reading {
    pub(crate) citations: Citations,
    /// Files the scan admits that could not be read, or not from here.
    pub(crate) unread: Vec<String>,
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
    let scan = scan_citing(files, checkout, config)?;
    let citing = beside_the_documents(files.root(), graph, &scan.paths);
    let (sites, mut unread) = cite(files, &citing, Names::of_graph(graph))?;
    unread.extend(
        scan.escaping
            .iter()
            .map(|path| crate::path_guard::forward_string(path)),
    );
    Ok(Reading {
        citations: Citations {
            files: citing,
            sites,
        },
        unread,
        scan,
    })
}

/// Those of `named` that are no document of `graph`, whose own references are
/// its edges, each file once and under its own path where that is named: a link
/// to a document, or to another file named here, is that file again.
fn beside_the_documents(root: &Path, graph: &Graph, named: &[PathBuf]) -> Vec<PathBuf> {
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
        .map(|(_, file, _)| file)
        .collect();
    let (linked, own): (Vec<_>, Vec<_>) = files_at(root, named)
        .into_iter()
        .partition(|(_, _, linked)| *linked);
    let mut citing: Vec<PathBuf> = own
        .into_iter()
        .chain(linked)
        .filter_map(|(path, file, _)| taken.insert(file).then(|| path.clone()))
        .collect();
    citing.sort();
    citing
}

/// The file each of `paths` reads, and whether a link leads to it. A directory
/// is resolved once, not once for every file in it.
fn files_at<'a>(root: &Path, paths: &'a [PathBuf]) -> Vec<(&'a PathBuf, PathBuf, bool)> {
    let resolved = |path: &Path| std::fs::canonicalize(path).unwrap_or_else(|_| path.into());
    let real_root = resolved(root);
    let parents: HashSet<&Path> = paths.iter().filter_map(|path| path.parent()).collect();
    let directories: HashMap<&Path, PathBuf> = parents
        .into_par_iter()
        .map(|directory| (directory, resolved(&root.join(directory))))
        .collect();
    paths
        .par_iter()
        .map(|path| {
            let at = root.join(path);
            let directory = path.parent().and_then(|parent| directories.get(parent));
            let file = match (std::fs::symlink_metadata(&at), directory, path.file_name()) {
                (Ok(entry), Some(directory), Some(name)) if !entry.is_symlink() => {
                    directory.join(name)
                }
                _ => resolved(&at),
            };
            // Component by component: a canonical Windows path takes no `/`.
            let own = real_root.join(path.components().collect::<PathBuf>());
            let linked = file != own;
            (path, file, linked)
        })
        .collect()
}

/// How far into a file git looks for the NUL byte that makes it binary.
const BINARY_WINDOW: usize = 8000;

/// What `citing` makes of `names`, and the files that could not be read. A
/// binary file cites nothing, and bytes of a text that are not UTF-8 end the
/// word they stand beside.
fn cite(
    files: ProjectFiles<'_>,
    citing: &[PathBuf],
    names: Names,
) -> Result<(Vec<Citation>, Vec<String>)> {
    let finder = Finder::new(names)?;
    let proposed = files.proposals(true);
    let read: Vec<std::result::Result<Vec<Citation>, String>> = citing
        .par_iter()
        .map(|file| {
            let path = crate::path_guard::forward_string(file);
            if let Some(text) = proposed.content(file) {
                return Ok(finder.cited_in(&path, text));
            }
            let bytes = std::fs::read(files.root().join(file)).map_err(|_| path.clone())?;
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
/// `graph` was read beside.
pub(crate) fn of_removed(
    files: ProjectFiles<'_>,
    graph: &Graph,
    documents: &[(&str, &str)],
) -> Result<Vec<Vec<Citation>>> {
    let citing = &graph.citations().files;
    if citing.is_empty() || documents.is_empty() {
        return Ok(vec![Vec::new(); documents.len()]);
    }
    let names = Names::of(
        documents
            .iter()
            .map(|(path, id)| (path.to_string(), id.to_string())),
    )
    .without(&Names::of_graph(graph));
    let (sites, _) = cite(files, citing, names)?;
    Ok(documents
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
        .collect())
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
        .zip(cited)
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

/// Each file citing a document a command renamed or retargeted, with the lines
/// to edit: nodex rewrites documents, and code only its author can.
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
                "{path} is not a document, so {cites:?} was left standing there at line {}: \
                 edit it by hand",
                lines.join(", ")
            )
        })
        .collect()
}

impl Citations {
    /// The index of each document's citations, by id.
    pub(crate) fn by_document(&self, graph: &Graph) -> BTreeMap<String, Vec<usize>> {
        let at: std::collections::HashMap<String, &str> = graph
            .nodes()
            .values()
            .map(|node| {
                (
                    crate::path_guard::forward_string(&node.path),
                    node.id.as_str(),
                )
            })
            .collect();
        let mut index: BTreeMap<String, Vec<usize>> = BTreeMap::new();
        for (position, site) in self.sites.iter().enumerate() {
            let id = match &site.name {
                Name::Id(id) => Some(id.as_str()),
                Name::Path(path) => at.get(path).copied(),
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
    fn a_path_is_read_from_the_root_or_from_where_it_says() {
        let path = "docs/adr/0001-use-kafka.md";
        for (file, text) in [
            ("src/a.rs", "docs/adr/0001-use-kafka.md"),
            ("src/a.rs", "@docs/adr/0001-use-kafka.md를"),
            ("src/deep/a.rs", "../../docs/adr/0001-use-kafka.md#x"),
            ("docs/run.sh", "./adr/0001-use-kafka.md"),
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
