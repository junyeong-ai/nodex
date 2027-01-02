use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use crate::model::{Edge, RawEdge, ResolvedTarget, UnresolvedCause};

/// What one reading of the project offers a reference to bind to: the
/// paths documents stand at and the ids they carry, which is everything
/// the ladder below consults and nothing else.
///
/// A reading, not the project — the same reference read against the
/// project as it stands and against the project a mutation would produce
/// is how a seam learns that the mutation moved it.
#[derive(Debug, Default, Clone)]
pub struct Bindings {
    path_index: BTreeMap<String, String>,
    /// The other names a link gives a document, each with the path it stands
    /// at. A reference may be spelled by one, and no document is written there.
    aliases: BTreeMap<String, String>,
    id_set: BTreeMap<String, ()>,
    /// Paths the reading read and could not graph: its parse failures.
    unparsed: std::collections::BTreeSet<String>,
}

impl Bindings {
    /// The documents a reading offers, each as the path it stands at
    /// paired with the id it carries. A path offered more than once binds to
    /// the id offered last.
    pub(crate) fn of<'a>(documents: impl IntoIterator<Item = (&'a Path, &'a str)>) -> Self {
        let mut path_index = BTreeMap::new();
        let mut id_set = BTreeMap::new();
        for (path, id) in documents {
            path_index.insert(crate::path_guard::forward_string(path), id.to_string());
            id_set.insert(id.to_string(), ());
        }
        Self {
            path_index,
            aliases: BTreeMap::new(),
            id_set,
            unparsed: std::collections::BTreeSet::new(),
        }
    }

    /// These bindings, knowing the other names links give the documents.
    pub(crate) fn with_aliases(mut self, aliases: &[super::AliasedPath]) -> Self {
        self.aliases = (aliases.iter())
            .map(|alias| (alias.path.clone(), alias.named.clone()))
            .collect();
        self
    }

    /// These bindings, knowing the documents the reading could not graph.
    pub(crate) fn with_unparsed<'a>(mut self, paths: impl IntoIterator<Item = &'a str>) -> Self {
        self.unparsed = paths.into_iter().map(str::to_string).collect();
        self
    }

    /// These bindings, with the document at `path` bound there by `id`.
    ///
    /// Two readings of a project agree on a document by its id, so where a
    /// mutation changes that id the reading before it states the one the
    /// document has after. The id it had stays an id of this reading: a
    /// reference spelling it named a document, and names none afterwards.
    pub fn with_id_at(mut self, path: &str, id: &str) -> Self {
        if let Some(bound) = self.path_index.get_mut(path) {
            *bound = id.to_string();
        }
        self
    }

    pub(crate) fn id_at(&self, path: &str) -> Option<&str> {
        self.document_at(path).map(|(_, id)| id)
    }

    /// The document `path` names, by where it stands and its id.
    fn document_at(&self, path: &str) -> Option<(&str, &str)> {
        let (stands_at, id) = self.path_index.get_key_value(self.stands_at(path))?;
        Some((stands_at, id))
    }

    /// Where the document `path` names stands, by whichever name.
    fn stands_at<'a>(&'a self, path: &'a str) -> &'a str {
        self.aliases.get(path).map_or(path, String::as_str)
    }

    pub(crate) fn path_of_id(&self, id: &str) -> Option<&str> {
        self.path_index
            .iter()
            .find_map(|(path, bound)| (bound == id).then_some(path.as_str()))
    }

    /// The bindings a build resolved its references by.
    ///
    /// See [`Worlds`] for the pair a mutation reads against.
    pub fn of_build(built: &super::BuildOutcome) -> Self {
        let graph = &built.graph;
        Self::of(
            graph
                .nodes()
                .iter()
                .map(|(id, node)| (node.path.as_path(), id.as_str())),
        )
        .with_aliases(&built.aliased_paths)
        .with_unparsed(graph.parse_failures().iter().map(|f| f.path.as_str()))
    }
}

/// Resolve raw edges (path-based targets) into edges with resolved node ids.
pub fn resolve_edges(
    source: &str,
    raw_edges: Vec<RawEdge>,
    source_path: &Path,
    bindings: &Bindings,
    extensions: &[String],
) -> Vec<Edge> {
    let source_dir = source_path.parent().unwrap_or_else(|| Path::new(""));
    raw_edges
        .into_iter()
        .map(|raw| {
            let resolve = |target: &str| {
                resolve_target(
                    raw.syntax,
                    target,
                    &raw.relation,
                    source_dir,
                    bindings,
                    extensions,
                )
            };
            let target = match resolve(&raw.target_path) {
                // A document the build read and could not graph is named by
                // the reference all the same. Recorded on the edge, so the
                // edge says what it reached, and a diff tells a reference
                // that reached one from a reference that reaches nothing.
                ResolvedTarget::Unresolved {
                    raw: unbound,
                    cause: UnresolvedCause::Missing,
                } if sought_names(
                    raw.syntax,
                    &raw.target_path,
                    &raw.relation,
                    Some(source_path),
                    extensions,
                )
                .paths()
                .iter()
                .any(|path| bindings.unparsed.contains(bindings.stands_at(path))) =>
                {
                    ResolvedTarget::unresolved(&unbound, UnresolvedCause::TargetUnparsed)
                }
                ResolvedTarget::Unresolved {
                    raw: unbound,
                    cause: UnresolvedCause::Missing,
                } if crate::path_guard::composed(&raw.target_path)
                    .is_some_and(|composed| resolve(&composed).id().is_some()) =>
                {
                    ResolvedTarget::unresolved(&unbound, UnresolvedCause::Decomposed)
                }
                target => target,
            };
            Edge {
                references: vec![crate::model::edge::Reference {
                    source: source.to_string(),
                    syntax: raw.syntax,
                    target: raw.target_path,
                    location: raw.location.clone(),
                }],
                source: source.to_string(),
                target,
                relation: raw.relation,
                location: raw.location.to_string(),
            }
        })
        .collect()
}

/// What `target`, read from `source_path`, names by *path* — the ladder's
/// first two rungs, literal then source-relative.
///
/// Split out because the build is not the only caller that needs it and
/// the others stop short of the id rung below it: retargeting an id must
/// leave a reference the build binds to a file alone, which is the
/// question "would the ladder have fallen through to the bare-id step",
/// and a move re-spells a reference by path, which the id rung has no
/// answer for. Answered twice it drifts — a second reading against the
/// scanned scope rather than the graph's own paths, or one that lets an
/// absolute or root-escaping frame reach a rung the resolver never gives
/// it.
pub(crate) enum PathBinding {
    /// A document, by one of the two frames.
    Bound(Binding),
    /// No frame of it is a document — and the id rung is next.
    Unbound,
    /// Opens with `/` in a syntax where that names no project path.
    Absolute,
    /// The frame it is in leaves the project root.
    Escapes,
}

/// Which document a path-framed reference names, and how it named it.
///
/// The id alone answers the build, which only ever asks what an edge
/// points at. A rewrite has to re-spell the reference, so it needs the
/// two facts that decide a spelling: which path the ladder matched — the
/// document may be about to stand somewhere else — and which frame read
/// it, because a reference read from the root is re-rendered from the root
/// and a source-relative one from wherever the referring file now sits.
pub(crate) struct Binding {
    pub(crate) id: String,
    pub(crate) path: String,
    pub(crate) frame: Frame,
}

/// The path frames of the ladder.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Frame {
    /// Read from the project root — the spelling a move never changes.
    Root,
    /// Read from the project root because the reference opens with `/`,
    /// which a re-rendered one keeps.
    Rooted,
    /// Read from the referring file's own directory.
    Relative,
}

pub(crate) fn path_binding(
    syntax: crate::model::edge::ReferenceSyntax,
    target: &str,
    source_dir: &Path,
    bindings: &Bindings,
    extensions: &[String],
    document_ref: bool,
) -> PathBinding {
    let Some(path) = StatedPath::read(syntax, target) else {
        return PathBinding::Absolute;
    };
    for (frame, base) in path.bases(source_dir) {
        // More `..` than directories to consume — the path escapes the
        // project root. Surfaced (never silently dropped) so a crafted
        // link can't match an unrelated in-scope node.
        let Some(base) = base else {
            return PathBinding::Escapes;
        };
        if let Some((path, id)) = reference_path_candidates(syntax, &base, extensions, document_ref)
            .into_iter()
            .find_map(|path| {
                let (stands_at, id) = bindings.document_at(&path)?;
                Some((stands_at.to_string(), id.to_string()))
            })
        {
            return PathBinding::Bound(Binding { id, path, frame });
        }
    }
    PathBinding::Unbound
}

/// The path a reference that binds no document names, read in the same frames:
/// the first `holds` answers for, asked of a path and whether it may be a
/// directory. One outside the project root is taken as it is written, since
/// nothing of the project can say what stands there.
pub(crate) fn file_binding(
    syntax: crate::model::edge::ReferenceSyntax,
    target: &str,
    relation: &str,
    source_dir: &Path,
    extensions: &[String],
    holds: &dyn Fn(&str, bool) -> bool,
) -> Option<(String, Frame)> {
    let stated = StatedPath::read(syntax, target)?;
    let document_ref = crate::model::edge::is_document_ref_relation(relation);
    let admit_dirs = !document_ref || syntax == crate::model::edge::ReferenceSyntax::Markdown;
    stated
        .bases(source_dir)
        .into_iter()
        .find_map(|(frame, base)| {
            let named = match base {
                Some(base) => reference_path_candidates(syntax, &base, extensions, document_ref)
                    .into_iter()
                    .find(|path| holds(path, admit_dirs) || (admit_dirs && path.is_empty()))?,
                None if frame == Frame::Relative => {
                    crate::path_guard::collapse(&source_dir.join(&stated.path))
                }
                None => return None,
            };
            Some((named, frame))
        })
}

pub(crate) fn resolve_target(
    syntax: crate::model::edge::ReferenceSyntax,
    target: &str,
    relation: &str,
    source_dir: &Path,
    bindings: &Bindings,
    extensions: &[String],
) -> ResolvedTarget {
    // Frontmatter relations name IDs, except `covers`, which names code paths.
    if syntax.is_id_relation(relation) {
        if bindings.id_set.contains_key(target) {
            return ResolvedTarget::resolved(target);
        }
        return ResolvedTarget::unresolved(target, UnresolvedCause::IdNotFound);
    }

    // `covers` names out-of-graph code paths by design — resolve it strictly
    // by path. Extension-append and id-fallback are reserved for in-graph
    // document references (body links: markdown links, `[[wikilinks]]`, and
    // `[[parser.link_patterns]]`); binding a covered code path to a
    // coincidentally-named node id would corrupt the drift signal. The
    // path-only relation is reachable only through the frontmatter
    // `covers:` field — `Config::validate` keeps it off link patterns —
    // so this dispatch is over a closed, code-owned vocabulary.
    let document_ref = crate::model::edge::is_document_ref_relation(relation);

    match path_binding(
        syntax,
        target,
        source_dir,
        bindings,
        extensions,
        document_ref,
    ) {
        PathBinding::Bound(bound) => return ResolvedTarget::resolved(&bound.id),
        PathBinding::Absolute => {
            return ResolvedTarget::unresolved(target, UnresolvedCause::Absolute);
        }
        PathBinding::Escapes => {
            return ResolvedTarget::unresolved(target, UnresolvedCause::EscapesSource);
        }
        PathBinding::Unbound => {}
    }

    // 3. Obsidian-style bare node-id reference (`[[adr-001]]`). Tried last so
    //    an in-scope file always wins over a same-named id.
    if syntax != crate::model::edge::ReferenceSyntax::Markdown
        && document_ref
        && bindings.id_set.contains_key(target)
    {
        return ResolvedTarget::resolved(target);
    }

    // `Missing` is the base classification for a path the index does not
    // contain. The build refines it to `target_unparsed` where the path is
    // a document it could not graph (`resolve_edges`), and the
    // unresolved-edge classifier to `excluded_from_scope` where something
    // stands on disk, the one probe that stats it.
    ResolvedTarget::unresolved(target, UnresolvedCause::Missing)
}

/// The path strings a reference target expands to, most specific first:
/// the target itself, plus — for a document reference (`document_ref`)
/// that doesn't already carry a configured extension — the target with
/// each extension appended. A plain `covers` path (`document_ref = false`)
/// is taken verbatim, and so is a Markdown link, which every reader of it
/// follows as it is spelled.
///
/// This is the single source of truth for "what could this body link
/// point to", shared by the build-time resolver ([`path_binding`]) and the
/// query-time unresolved-edge classifier
/// ([`crate::query::issues`]'s disk probe) so the two can never disagree.
pub(crate) fn reference_path_candidates(
    syntax: crate::model::edge::ReferenceSyntax,
    base: &str,
    extensions: &[String],
    document_ref: bool,
) -> Vec<String> {
    let mut candidates = vec![base.to_string()];
    // Append a configured extension only when the target doesn't already
    // carry one — `[[guides/intro]]` becomes `guides/intro.md`, but
    // `[[spec.md]]` must not expand to `spec.md.md`.
    if document_ref
        && syntax != crate::model::edge::ReferenceSyntax::Markdown
        && !extensions.iter().any(|ext| base.ends_with(ext.as_str()))
    {
        candidates.extend(extensions.iter().map(|ext| format!("{base}{ext}")));
    }
    candidates
}

/// A reference's path as its segments actually name it, and the frame its
/// spelling puts it in.
///
/// Every reader of a reference's path begins here, so each of them means
/// the same thing by one.
struct StatedPath {
    /// `None` where the spelling leaves the frame open, and the ladder tries
    /// the root before the referring file's directory.
    frame: Option<Frame>,
    path: String,
}

impl StatedPath {
    /// `None` for a path opening with `/` anywhere but in a Markdown link.
    ///
    /// A Markdown link is read from the directory its document is in, and one
    /// opening with `/` from the root the site is served from or the
    /// repository is browsed at, which here is the project root: the one root
    /// every path of a project is written from. No wikilink vocabulary, link
    /// pattern or `covers` gives a leading `/` that meaning, so there it is a
    /// path of the machine's and names nothing in the project.
    ///
    /// `Path::has_root` (not `is_absolute`) is the cross-platform predicate —
    /// on Windows the latter only returns true for drive-letter or verbatim
    /// forms, missing drive-relative `/etc/passwd` / `\etc\passwd`. It is
    /// asked of the path exactly as written, before anything is taken off it,
    /// because a leading empty segment is what says root and nothing else
    /// does.
    ///
    /// `./x` says the frame out loud: CommonMark, every filesystem, and every
    /// editor that follows the link read it from the directory the document
    /// is in, and never from the project root. So the marker is not noise to
    /// be normalised away — it is the reference telling the resolver which
    /// rung it belongs on, and the graph binding it anywhere else describes a
    /// link nobody else follows there.
    ///
    /// Everything else a segment list can carry that names nothing *is*
    /// noise, and is dropped so the ladder never sees it: a repeated
    /// separator and a `.` segment are the same path to POSIX, to Windows,
    /// and to every reader that resolves a link, with no lookup involved.
    /// Left standing they are read as something else entirely — `.//x.md`
    /// with one `./` taken off is a spelling the root check would call
    /// rooted, and `docs//x.md` misses an index key it is the same path as.
    ///
    /// `..` is not noise and stays: it is an operation on what precedes it,
    /// and *where* it is resolved decides which frame a reference binds in —
    /// a question [`Self::bases`] owns and this must not answer early.
    fn read(syntax: crate::model::edge::ReferenceSyntax, raw: &str) -> Option<Self> {
        let markdown = syntax == crate::model::edge::ReferenceSyntax::Markdown;
        let forward = crate::path_guard::forward_str(raw);
        let frame = if Path::new(&forward).has_root() {
            if !markdown {
                return None;
            }
            Some(Frame::Rooted)
        } else if markdown || forward.split('/').next() == Some(".") {
            Some(Frame::Relative)
        } else {
            None
        };
        let named: Vec<&str> = forward
            .split('/')
            .filter(|segment| !matches!(*segment, "." | ""))
            .collect();
        Some(Self {
            frame,
            path: named.join("/"),
        })
    }

    /// The path each frame of the ladder looks up, in probe order, read by a
    /// file in `source_dir`: `None` where that frame leaves the project root.
    ///
    /// Where the spelling leaves the frame open, the root one is the path
    /// exactly as written and exists only where that is already normalized —
    /// index keys are normalized scan paths, so nothing else can bind.
    fn bases(&self, source_dir: &Path) -> Vec<(Frame, Option<String>)> {
        use crate::path_guard::normalize_relative;
        let relative = || {
            (
                Frame::Relative,
                normalize_relative(&source_dir.join(&self.path)),
            )
        };
        match self.frame {
            Some(Frame::Relative) => vec![relative()],
            Some(frame) => vec![(frame, normalize_relative(Path::new(&self.path)))],
            None => normalize_relative(Path::new(&self.path))
                .filter(|path| *path == self.path)
                .map(|path| (Frame::Root, Some(path)))
                .into_iter()
                .chain([relative()])
                .collect(),
        }
    }
}

/// The *normalized root-relative* paths a reference `raw`, written from
/// `source_path`, could resolve to — every [`reference_path_candidates`]
/// entry under each frame [`StatedPath::bases`] gives it, deduped, probe
/// order preserved. [`path_binding`] probes the same ones, so "what could
/// this link mean" has exactly one definition, shared by the resolver, the
/// unresolved-edge cause classifier's disk probe, and the
/// `[[detection.unresolved_policy]]` glob matcher.
///
/// Without a `source_path` only the frames read from the root are known.
pub(crate) fn normalized_resolution_candidates(
    syntax: crate::model::edge::ReferenceSyntax,
    raw: &str,
    source_path: Option<&Path>,
    extensions: &[String],
    document_ref: bool,
) -> Vec<String> {
    let Some(path) = StatedPath::read(syntax, raw) else {
        return Vec::new();
    };
    let source_dir = source_path.and_then(Path::parent);
    let mut candidates: Vec<String> = Vec::new();
    for (frame, base) in path.bases(source_dir.unwrap_or_else(|| Path::new(""))) {
        if frame == Frame::Relative && source_dir.is_none() {
            continue;
        }
        for candidate in base
            .iter()
            .flat_map(|base| reference_path_candidates(syntax, base, extensions, document_ref))
        {
            if !candidates.contains(&candidate) {
                candidates.push(candidate);
            }
        }
    }
    candidates
}

/// The names a reference's resolution looked its target up under.
///
/// One value per resolution mode, produced by [`sought_names`] from the
/// same relation dispatch [`resolve_target`] runs, so what a consumer
/// asks about a reference is what the build asked about it. Both arms
/// answer [`names`](Self::names) — what the reference sought, whatever
/// plane it sought it in — and only the path arm answers
/// [`paths`](Self::paths), which is what a disk probe may stat.
pub(crate) enum Sought {
    /// The normalized root-relative candidates a document reference is
    /// probed against, in probe order. Empty where normalization refused
    /// the spelling outright: an absolute or source-escaping path is
    /// never looked up at all.
    Paths(Vec<String>),
    /// The node id an id relation looks up, verbatim. An id is its own
    /// canonical form, so there is one name and nothing to normalize.
    Id(String),
}

impl Sought {
    /// Every name the resolution sought — what a
    /// `[[detection.unresolved_policy]]` row's `glob` matches, so a row
    /// selects references by the name they looked for rather than by the
    /// spelling their author happened to write.
    pub(crate) fn names(&self) -> &[String] {
        match self {
            Self::Paths(candidates) => candidates,
            Self::Id(id) => std::slice::from_ref(id),
        }
    }

    /// The names that are paths, which is the whole of what a disk probe
    /// may stat. An id names no file, so probing one could only ever
    /// match a document by coincidence of naming.
    pub(crate) fn paths(&self) -> &[String] {
        match self {
            Self::Paths(candidates) => candidates,
            Self::Id(_) => &[],
        }
    }
}

/// What the resolution of `target` under `relation` looked up, read from
/// `source_path`.
///
/// The dispatch is [`resolve_target`]'s: an id relation looks up one node
/// id and nothing else, everything else walks the candidate ladder in
/// document-reference or path-only mode. Consumers ask here rather than
/// deriving the plane from an edge's cause, which records why a lookup
/// failed and not what it was for.
pub(crate) fn sought_names(
    syntax: crate::model::edge::ReferenceSyntax,
    target: &str,
    relation: &str,
    source_path: Option<&Path>,
    extensions: &[String],
) -> Sought {
    if syntax.is_id_relation(relation) {
        return Sought::Id(target.to_string());
    }
    Sought::Paths(normalized_resolution_candidates(
        syntax,
        target,
        source_path,
        extensions,
        crate::model::edge::is_document_ref_relation(relation),
    ))
}

/// The first normalized resolution candidate that exists under `root`
/// — as a regular file, or (when `admit_dirs` is set, the path-only
/// relation's contract) as a directory. The candidates are exactly the
/// in-root set [`normalized_resolution_candidates`] yields — escaping
/// and absolute interpretations are dropped at candidate generation —
/// so no *lexical* interpretation can name a path outside the project
/// root (the final-component read follows symlinks, matching the
/// scanner's own read semantics — symlink containment is not this
/// probe's charge). One disk probe for every consumer of the ladder:
/// the unresolved-cause classifier (`query::issues`) and the git-drift
/// target probes (`rules::git_drift`) all answer "does
/// this link name real on-disk content" through this single
/// definition; only path-only (`covers`) callers admit directories,
/// since git measures a directory's history as readily as a file's,
/// while a document reference must stay file-only.
pub(crate) fn first_candidate_on_disk(
    candidates: &[String],
    files: crate::builder::scanner::ProjectFiles<'_>,
    admit_dirs: bool,
) -> Option<PathBuf> {
    candidates
        .iter()
        .find(|c| files.holds(Path::new(c), admit_dirs))
        .map(PathBuf::from)
}

/// The project a rewrite reads references against: as it stands, and as
/// the mutation it is part of would leave it.
///
/// A pair, because every question the seam asks is really two — what a
/// reference named, and what it names once the mutation lands — and the
/// two are only ever meaningful together. The answers are compared by id, so
/// a document the mutation gives another id has that one in both
/// ([`Bindings::with_id_at`]).
#[derive(Debug, Clone, Copy)]
pub struct Worlds<'a> {
    pub before: &'a Bindings,
    pub after: &'a Bindings,
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::Node;
    use crate::model::{Kind, RawEdge, Status};
    use std::path::PathBuf;

    fn make_node(id: &str, path: &str) -> (String, Node) {
        (
            id.to_string(),
            Node {
                id: id.to_string(),
                path: PathBuf::from(path),
                title: "Test".to_string(),
                kind: Kind::new("generic"),
                status: Status::new("active"),
                created: None,
                updated: None,
                reviewed: None,
                owner: None,
                supersedes: vec![],
                superseded_by: None,
                implements: vec![],
                related: vec![],
                tags: vec![],
                covers: vec![],
                orphan_ok: false,
                attrs: BTreeMap::new(),
                frontmatter_relations: Default::default(),
                body_hash: String::new(),
                body_lines_hash: Vec::new(),
                body_start_line: 1,
                content_hash: String::new(),
                parse_issues: vec![],
                inferred_fields: vec![],
            },
        )
    }

    #[test]
    fn a_segment_naming_nothing_is_the_path_without_it() {
        // Every reader of a link collapses a repeated separator and a `.`
        // segment before it looks — POSIX, Windows, CommonMark, the
        // editor that opens it. Left standing, one `./` taken off
        // `.//x.md` leaves a spelling the root check calls absolute, and
        // `docs//x.md` misses the index key it is the same path as.
        let nodes = [make_node("x", "docs/x.md")];
        let bindings = Bindings::of(
            nodes
                .iter()
                .map(|(id, node)| (node.path.as_path(), id.as_str())),
        );
        let extensions = [".md".to_string()];
        for spelling in ["./x.md", ".//x.md", ".///x.md", "././x.md", "./sub/../x.md"] {
            let bound = path_binding(
                crate::model::edge::ReferenceSyntax::Pattern,
                spelling,
                Path::new("docs"),
                &bindings,
                &extensions,
                true,
            );
            assert!(
                matches!(&bound, PathBinding::Bound(binding)
                    if binding.id == "x" && binding.frame == Frame::Relative),
                "{spelling} names docs/x.md from docs/, in the frame it says out loud"
            );
        }
        for spelling in ["docs/x.md", "docs//x.md", "docs/./x.md"] {
            let bound = path_binding(
                crate::model::edge::ReferenceSyntax::Pattern,
                spelling,
                Path::new(""),
                &bindings,
                &extensions,
                true,
            );
            assert!(
                matches!(&bound, PathBinding::Bound(binding)
                    if binding.id == "x" && binding.frame == Frame::Root),
                "{spelling} names docs/x.md from the root"
            );
        }
    }

    #[test]
    fn only_a_markdown_link_opens_with_a_slash_for_the_project_root() {
        use crate::model::edge::ReferenceSyntax::{Frontmatter, Markdown, Pattern};
        let nodes = [make_node("x", "docs/x.md")];
        let bindings = Bindings::of(
            nodes
                .iter()
                .map(|(id, node)| (node.path.as_path(), id.as_str())),
        );
        let bound = |syntax, spelling| {
            path_binding(
                syntax,
                spelling,
                Path::new("docs"),
                &bindings,
                &[".md".to_string()],
                true,
            )
        };
        for spelling in ["/docs/x.md", "/docs//x.md", "/docs/sub/../x.md"] {
            assert!(
                matches!(bound(Markdown, spelling), PathBinding::Bound(binding)
                    if binding.id == "x" && binding.frame == Frame::Rooted),
                "{spelling} names docs/x.md whatever directory links to it"
            );
        }
        assert!(matches!(bound(Markdown, "/x.md"), PathBinding::Unbound));
        assert!(matches!(
            bound(Markdown, "/../docs/x.md"),
            PathBinding::Escapes
        ));
        for syntax in [Pattern, Frontmatter] {
            assert!(matches!(bound(syntax, "/docs/x.md"), PathBinding::Absolute));
        }
    }

    #[test]
    fn resolve_direct_path() {
        let nodes = [make_node("guide-auth", "docs/guides/auth.md")];
        let bindings = Bindings::of(
            nodes
                .iter()
                .map(|(id, node)| (node.path.as_path(), id.as_str())),
        );

        let edges = resolve_edges(
            "adr-001",
            vec![RawEdge {
                syntax: crate::model::edge::ReferenceSyntax::Pattern,
                target_path: "docs/guides/auth.md".to_string(),
                relation: "references".to_string(),
                location: crate::model::ReferenceLocation::Body {
                    start_line: 5,
                    end_line: 5,
                },
            }],
            Path::new("docs/decisions/0001-auth.md"),
            &bindings,
            &[".md".to_string()],
        );

        assert_eq!(edges.len(), 1);
        assert_eq!(edges[0].target.id(), Some("guide-auth"));
    }

    #[test]
    fn resolve_relative_path() {
        let nodes = [make_node("guide-auth", "docs/guides/auth.md")];
        let bindings = Bindings::of(
            nodes
                .iter()
                .map(|(id, node)| (node.path.as_path(), id.as_str())),
        );

        let edges = resolve_edges(
            "guide-index",
            vec![RawEdge {
                syntax: crate::model::edge::ReferenceSyntax::Pattern,
                target_path: "auth.md".to_string(),
                relation: "references".to_string(),
                location: crate::model::ReferenceLocation::Body {
                    start_line: 3,
                    end_line: 3,
                },
            }],
            Path::new("docs/guides/index.md"),
            &bindings,
            &[".md".to_string()],
        );

        assert_eq!(edges.len(), 1);
        assert_eq!(edges[0].target.id(), Some("guide-auth"));
    }

    #[test]
    fn resolve_frontmatter_relation_by_id() {
        let nodes = [
            make_node("adr-001", "docs/decisions/0001.md"),
            make_node("adr-002", "docs/decisions/0002.md"),
        ];
        let bindings = Bindings::of(
            nodes
                .iter()
                .map(|(id, node)| (node.path.as_path(), id.as_str())),
        );

        let edges = resolve_edges(
            "adr-002",
            vec![RawEdge {
                syntax: crate::model::edge::ReferenceSyntax::Pattern,
                target_path: "adr-001".to_string(),
                relation: "supersedes".to_string(),
                location: crate::model::ReferenceLocation::Frontmatter {
                    field: "supersedes".into(),
                },
            }],
            Path::new("docs/decisions/0002.md"),
            &bindings,
            &[".md".to_string()],
        );

        assert_eq!(edges.len(), 1);
        assert_eq!(edges[0].target.id(), Some("adr-001"));
    }

    #[test]
    fn unresolved_target() {
        let nodes: Vec<(String, Node)> = vec![];
        let bindings = Bindings::of(
            nodes
                .iter()
                .map(|(id, node)| (node.path.as_path(), id.as_str())),
        );

        let edges = resolve_edges(
            "test",
            vec![RawEdge {
                syntax: crate::model::edge::ReferenceSyntax::Pattern,
                target_path: "nonexistent.md".to_string(),
                relation: "references".to_string(),
                location: crate::model::ReferenceLocation::Body {
                    start_line: 1,
                    end_line: 1,
                },
            }],
            Path::new("test.md"),
            &bindings,
            &[".md".to_string()],
        );

        assert_eq!(edges.len(), 1);
        assert!(matches!(
            edges[0].target,
            crate::model::ResolvedTarget::Unresolved { .. }
        ));
    }

    #[test]
    fn resolve_relative_path_with_dotdot() {
        let nodes = [make_node("guide-setup", "docs/guides/setup.md")];
        let bindings = Bindings::of(
            nodes
                .iter()
                .map(|(id, node)| (node.path.as_path(), id.as_str())),
        );

        let edges = resolve_edges(
            "adr-001",
            vec![RawEdge {
                syntax: crate::model::edge::ReferenceSyntax::Pattern,
                target_path: "../guides/setup.md".to_string(),
                relation: "references".to_string(),
                location: crate::model::ReferenceLocation::Body {
                    start_line: 5,
                    end_line: 5,
                },
            }],
            Path::new("docs/decisions/0001-auth.md"),
            &bindings,
            &[".md".to_string()],
        );

        assert_eq!(edges.len(), 1);
        assert_eq!(edges[0].target.id(), Some("guide-setup"));
    }

    #[test]
    fn underflow_link_is_unresolved_with_reason() {
        let nodes = [make_node("guide-setup", "docs/guides/setup.md")];
        let bindings = Bindings::of(
            nodes
                .iter()
                .map(|(id, node)| (node.path.as_path(), id.as_str())),
        );

        let edges = resolve_edges(
            "adr-001",
            vec![RawEdge {
                syntax: crate::model::edge::ReferenceSyntax::Pattern,
                target_path: "../../../../escape.md".to_string(),
                relation: "references".to_string(),
                location: crate::model::ReferenceLocation::Body {
                    start_line: 1,
                    end_line: 1,
                },
            }],
            Path::new("docs/decisions/0001.md"),
            &bindings,
            &[".md".to_string()],
        );

        assert_eq!(edges.len(), 1);
        match &edges[0].target {
            crate::model::ResolvedTarget::Unresolved { cause, .. } => {
                assert_eq!(*cause, UnresolvedCause::EscapesSource);
            }
            other => panic!("expected Unresolved, got {other:?}"),
        }
    }

    #[test]
    fn absolute_link_is_unresolved() {
        let nodes: Vec<(String, Node)> = vec![];
        let bindings = Bindings::of(
            nodes
                .iter()
                .map(|(id, node)| (node.path.as_path(), id.as_str())),
        );

        let edges = resolve_edges(
            "x",
            vec![RawEdge {
                syntax: crate::model::edge::ReferenceSyntax::Pattern,
                target_path: "/etc/passwd.md".to_string(),
                relation: "references".to_string(),
                location: crate::model::ReferenceLocation::Body {
                    start_line: 1,
                    end_line: 1,
                },
            }],
            Path::new("docs/x.md"),
            &bindings,
            &[".md".to_string()],
        );
        assert_eq!(edges.len(), 1);
        match &edges[0].target {
            crate::model::ResolvedTarget::Unresolved { cause, .. } => {
                assert_eq!(*cause, UnresolvedCause::Absolute);
            }
            other => panic!("expected Unresolved, got {other:?}"),
        }
    }

    /// Helper: resolve a single body-link `target` against `nodes`.
    fn resolve_one(
        target: &str,
        relation: &str,
        source: &str,
        nodes: &[(String, Node)],
    ) -> ResolvedTarget {
        let bindings = Bindings::of(
            nodes
                .iter()
                .map(|(id, node)| (node.path.as_path(), id.as_str())),
        );
        let edges = resolve_edges(
            "src",
            vec![RawEdge {
                syntax: crate::model::edge::ReferenceSyntax::Pattern,
                target_path: target.to_string(),
                relation: relation.to_string(),
                location: crate::model::ReferenceLocation::Body {
                    start_line: 1,
                    end_line: 1,
                },
            }],
            Path::new(source),
            &bindings,
            &[".md".to_string()],
        );
        edges.into_iter().next().unwrap().target
    }

    #[test]
    fn wikilink_resolves_via_extension_append() {
        // `[[docs/guides/auth]]` — no extension — finds `docs/guides/auth.md`
        // by appending a configured extension. This is the Obsidian-style
        // ergonomic the parser advertises.
        let nodes = [make_node("guide-auth", "docs/guides/auth.md")];
        let t = resolve_one("docs/guides/auth", "references", "docs/index.md", &nodes);
        assert_eq!(t.id(), Some("guide-auth"));
    }

    #[test]
    fn wikilink_resolves_relative_stem_via_extension() {
        // `[[auth]]` from `docs/guides/index.md` → `docs/guides/auth.md`
        // (relative to the source dir, with the extension appended).
        let nodes = [make_node("guide-auth", "docs/guides/auth.md")];
        let t = resolve_one("auth", "references", "docs/guides/index.md", &nodes);
        assert_eq!(t.id(), Some("guide-auth"));
    }

    #[test]
    fn wikilink_resolves_bare_node_id() {
        // `[[adr-0002]]` — a bare node id, not a path — resolves through the
        // id fallback so authors can cite a document by its id.
        let nodes = [make_node("adr-0002", "docs/decisions/0002.md")];
        let t = resolve_one("adr-0002", "references", "docs/decisions/0001.md", &nodes);
        assert_eq!(t.id(), Some("adr-0002"));
    }

    #[test]
    fn custom_link_pattern_resolves_bare_node_id() {
        // A `[[parser.link_patterns]]` relation is a document reference too,
        // so `@cite(spec-login)` resolves to the node id `spec-login`.
        let nodes = [make_node("spec-login", "docs/specs/login.md")];
        let t = resolve_one("spec-login", "cites", "docs/decisions/0001.md", &nodes);
        assert_eq!(t.id(), Some("spec-login"));
    }

    #[test]
    fn path_match_wins_over_id_match() {
        // A bare `[[shared]]` matches both a file (`shared.md`, via the
        // extension pass) and a node whose id is `shared`. The file must
        // win — the id fallback is tried last. Uses an extension-less
        // target so the id-collision path is actually exercised.
        let nodes = [
            make_node("real-file", "shared.md"),
            make_node("shared", "docs/other.md"),
        ];
        let t = resolve_one("shared", "references", "index.md", &nodes);
        assert_eq!(
            t.id(),
            Some("real-file"),
            "an in-scope file (via extension append) outranks a same-named id"
        );
    }

    #[test]
    fn already_extensioned_target_does_not_double_append() {
        // `[x](docs/spec.md)` whose target is absent must NOT resolve to a
        // pathological `docs/spec.md.md` — extension-append is skipped when
        // the target already carries a configured extension.
        let nodes = [make_node("double", "docs/spec.md.md")];
        let t = resolve_one("docs/spec.md", "references", "index.md", &nodes);
        assert!(
            matches!(t, ResolvedTarget::Unresolved { .. }),
            "an already-extensioned target must not bind to a double-extension node; got {t:?}"
        );
    }

    #[test]
    fn covers_does_not_fall_back_to_id() {
        // `covers` names out-of-graph code paths. A covered path that happens
        // to equal a node id must stay Unresolved — never bind to the node.
        let nodes = [make_node("src-auth", "src/auth.rs")];
        let t = resolve_one("src-auth", "covers", "docs/decisions/0001.md", &nodes);
        assert!(
            matches!(t, ResolvedTarget::Unresolved { .. }),
            "covers must not id-fallback; got {t:?}"
        );
    }

    #[test]
    fn dot_segment_target_normalizes_source_relative_only() {
        // The root-relative interpretation is the resolver's *literal*
        // index lookup: a base carrying dot segments can never bind
        // there, so `a/../docs/x.md` written from `deep/d.md` means
        // exactly `deep/docs/x.md` (the source-relative collapse) and
        // never the root-relative collapse `docs/x.md` — normalizing
        // root-relatively would invent a resolution the build never
        // performs.
        let candidates = normalized_resolution_candidates(
            crate::model::edge::ReferenceSyntax::Pattern,
            "a/../docs/x.md",
            Some(Path::new("deep/d.md")),
            &[".md".to_string()],
            true,
        );
        assert!(
            candidates.contains(&"deep/docs/x.md".to_string()),
            "source-relative collapse expected: {candidates:?}"
        );
        assert!(
            !candidates.contains(&"docs/x.md".to_string()),
            "the root-relative interpretation is literal-only: {candidates:?}"
        );
    }

    #[test]
    fn dot_trailing_target_ladders_over_the_normalized_join() {
        // `a/..` written from `docs/d.md` means `docs` under the
        // source-relative interpretation; the extension ladder runs
        // over that *normalized* form — `docs`, then `docs.md` —
        // exactly as the resolver's second probe does. Appending the
        // extension to the raw join would invent `docs/a/...md`, a
        // path the resolver never tries.
        let candidates = normalized_resolution_candidates(
            crate::model::edge::ReferenceSyntax::Pattern,
            "a/..",
            Some(Path::new("docs/d.md")),
            &[".md".to_string()],
            true,
        );
        let docs = candidates.iter().position(|c| c == "docs");
        let docs_md = candidates.iter().position(|c| c == "docs.md");
        assert!(
            docs.is_some() && docs_md.is_some(),
            "normalized join and its extension append expected: {candidates:?}"
        );
        assert!(
            docs < docs_md,
            "resolver order: literal before extension append: {candidates:?}"
        );
        assert!(
            !candidates.contains(&"docs/a/...md".to_string()),
            "the ladder never runs over the un-normalized join: {candidates:?}"
        );
    }

    #[test]
    fn extensionless_relative_target_pins_inter_group_ladder_order() {
        // The candidate list is two strictly ordered groups — the
        // entire root-relative group before the source-relative group
        // — and each group ladders target-then-extensions, mirroring
        // the resolver's probe order exactly. The full ordered list is
        // pinned because order decides which node a link binds to when
        // several candidates exist in the index.
        let candidates = normalized_resolution_candidates(
            crate::model::edge::ReferenceSyntax::Pattern,
            "auth",
            Some(Path::new("docs/guides/index.md")),
            &[".md".to_string()],
            true,
        );
        assert_eq!(
            candidates,
            vec![
                "auth".to_string(),
                "auth.md".to_string(),
                "docs/guides/auth".to_string(),
                "docs/guides/auth.md".to_string(),
            ],
            "root-relative group entirely first, each group laddering \
             target then extensions"
        );
    }

    #[test]
    fn covers_does_not_append_extension() {
        // Extension-append is for document references only; a covered path
        // must match verbatim or stay unresolved.
        let nodes = [make_node("guide", "docs/guide.md")];
        let t = resolve_one("docs/guide", "covers", "x.md", &nodes);
        assert!(matches!(t, ResolvedTarget::Unresolved { .. }));
    }
}
