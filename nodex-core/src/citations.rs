//! Citations of documents by files that are not documents: code, agent
//! instructions, workflows. `[citations]` names the files.
//!
//! A citation is a document's own name standing as a whole word: its id, or
//! its path from the project root with the directory written out. A bare file
//! name is not one, since it names whichever file of that name the reader has
//! in mind. A word opening `./` or `../` says it is read from the citing
//! file's directory, and is. Nothing is inferred from how a word looks, so an
//! id holding a character no word holds (a space, a colon) is cited by path
//! only, and an id that is an ordinary word is cited wherever the word stands.

use std::collections::{BTreeMap, HashSet};
use std::path::{Path, PathBuf};

use rayon::prelude::*;
use schemars::JsonSchema;
use serde::Serialize;

use crate::config::Config;
use crate::diff::GraphDiff;
use crate::error::Result;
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

/// The citations a set of files makes, and how many files were read for them.
#[derive(Debug, Clone, Default)]
pub struct Citations {
    pub files: usize,
    pub sites: Vec<Citation>,
}

/// The names one set of documents answers to.
#[derive(Default)]
pub(crate) struct Names {
    ids: HashSet<String>,
    paths: HashSet<String>,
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

    /// The length no shorter word reaches a name at. Most words of a source
    /// file are shorter than any document's name.
    fn shortest(&self) -> usize {
        self.ids
            .iter()
            .chain(&self.paths)
            .map(String::len)
            .min()
            .unwrap_or(usize::MAX)
    }

    /// The document name `word` is, written in a file of `directory`.
    fn named(&self, word: &str, directory: &Path) -> Option<Name> {
        if word.starts_with("./") || word.starts_with("../") {
            let path = crate::path_guard::normalize_relative(&directory.join(word))?;
            return self.paths.contains(&path).then_some(Name::Path(path));
        }
        if self.ids.contains(word) {
            return Some(Name::Id(word.into()));
        }
        (word.contains('/') && self.paths.contains(word)).then(|| Name::Path(word.into()))
    }

    /// The citations one file's text makes, one per line and name.
    fn cited_in(&self, path: &str, text: &str, shortest: usize) -> Vec<Citation> {
        let directory = Path::new(path).parent().unwrap_or(Path::new(""));
        let mut found: Vec<Citation> = Vec::new();
        for (index, line) in text.lines().enumerate() {
            let words = line.split(|c: char| !(c.is_alphanumeric() || "_-./".contains(c)));
            for word in words.filter(|word| word.len() >= shortest || word.starts_with('.')) {
                // A sentence's full stop ends the word before it, and so does
                // a letter of a script written without spaces, as a Korean
                // particle is: `docs/a.md를` cites `docs/a.md`.
                let whole = word.trim_end_matches('.');
                let ascii = word.trim_end_matches(|c: char| !c.is_ascii() || c == '.');
                let Some((cites, name)) = [whole, ascii]
                    .into_iter()
                    .find_map(|word| Some((word, self.named(word, directory)?)))
                else {
                    continue;
                };
                let line = index + 1;
                if !found
                    .iter()
                    .rev()
                    .take_while(|c| c.line == line)
                    .any(|c| c.name == name)
                {
                    found.push(Citation {
                        path: path.into(),
                        line,
                        cites: cites.into(),
                        name,
                    });
                }
            }
        }
        found
    }
}

/// The files `[citations]` names, read for the names of `graph`'s documents.
pub(crate) struct Reading {
    pub(crate) citations: Citations,
    /// Files the scan admits that could not be read.
    pub(crate) unread: Vec<String>,
    pub(crate) scan: crate::builder::scanner::CitingScan,
}

/// Read what cites the documents of `graph` under `root`.
pub(crate) fn read(root: &Path, config: &Config, graph: &Graph) -> Result<Reading> {
    read_names(root, config, graph, &Names::of_graph(graph))
}

fn read_names(root: &Path, config: &Config, graph: &Graph, names: &Names) -> Result<Reading> {
    let mut scan = crate::builder::scanner::scan_citing(root, config)?;
    // A document's own references are its edges.
    let documents: HashSet<String> = graph
        .nodes()
        .values()
        .map(|node| crate::path_guard::forward_string(&node.path))
        .chain(graph.parse_failures().iter().map(|f| f.path.clone()))
        .collect();
    scan.paths
        .retain(|path| !documents.contains(&crate::path_guard::forward_string(path)));
    let (sites, unread) = cite(root, &scan.paths, names);
    Ok(Reading {
        citations: Citations {
            files: scan.paths.len(),
            sites,
        },
        unread,
        scan,
    })
}

/// A file that is not UTF-8 text cites nothing.
fn cite(root: &Path, files: &[PathBuf], names: &Names) -> (Vec<Citation>, Vec<String>) {
    let shortest = names.shortest();
    let read: Vec<std::result::Result<Vec<Citation>, String>> = files
        .par_iter()
        .map(|file| {
            let path = crate::path_guard::forward_string(file);
            let bytes = std::fs::read(root.join(file)).map_err(|_| path.clone())?;
            Ok(match std::str::from_utf8(&bytes) {
                Ok(text) => names.cited_in(&path, text, shortest),
                Err(_) => Vec::new(),
            })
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
    (sites, unread)
}

/// What still names each of `documents` (a path and an id), none of which
/// `graph` holds under that name, in the order given.
pub(crate) fn of_removed(
    root: &Path,
    config: &Config,
    graph: &Graph,
    documents: &[(&str, &str)],
) -> Result<Vec<Vec<Citation>>> {
    if config.citations.include.is_empty() || documents.is_empty() {
        return Ok(vec![Vec::new(); documents.len()]);
    }
    let names = Names::of(
        documents
            .iter()
            .map(|(path, id)| (path.to_string(), id.to_string())),
    )
    .without(&Names::of_graph(graph));
    let sites = read_names(root, config, graph, &names)?.citations.sites;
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

/// A citation of a name the baseline's project answered to and this one does
/// not.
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
    config: &Config,
    graph: &Graph,
    diff: &GraphDiff,
    files: crate::builder::scanner::ProjectFiles<'_>,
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
    let cited = of_removed(files.root(), config, graph, &documents)?;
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
            ]
            .map(|(path, id)| (path.to_string(), id.to_string())),
        );
        names
            .cited_in(path, text, names.shortest())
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
