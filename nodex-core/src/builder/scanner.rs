use globset::{Glob, GlobMatcher, GlobSet, GlobSetBuilder};
use serde::Serialize;
use std::collections::{BTreeMap, BTreeSet};
use std::ffi::OsStr;
use std::path::{Path, PathBuf};

use crate::config::{Config, ScopeConfig, globs};
use crate::error::{Error, Result};
use crate::git::Ignored;

/// The `[scope]` block projected to what decides membership.
///
/// Built by destructuring [`ScopeConfig`] exhaustively, so a field added to
/// that block is a compile error here until somebody decides whether it
/// selects documents. Naming the fields is what keeps a disclosure attribute
/// out of the hashed projection: one carried there declares every existing
/// graph outdated the moment a project writes it down, over a value the walk
/// cannot read.
///
/// These are also the only fields reachable at runtime, so a non-membership
/// one is unavailable rather than merely unhashed. That is the stronger of
/// the two forms a projection takes; where a block is needed whole — identity
/// resolution reads its rules — [`crate::parser::ParseConfig`] projects the
/// serialization alone and settles for the weaker.
#[derive(Serialize)]
pub(crate) struct ScopeMembership<'a> {
    include: Vec<&'a str>,
    exclude: Vec<&'a str>,
    prune_dirs: &'a [String],
    follow_symlinks: bool,
}

impl<'a> ScopeMembership<'a> {
    fn new(scope: &'a ScopeConfig) -> Self {
        let ScopeConfig {
            include,
            exclude,
            prune_dirs,
            follow_symlinks,
        } = scope;
        let globs = |patterns: &'a [crate::config::ScopePattern]| -> Vec<&'a str> {
            patterns
                .iter()
                .map(|pattern| {
                    let crate::config::ScopePattern {
                        glob,
                        may_be_empty: _,
                    } = pattern;
                    glob.as_str()
                })
                .collect()
        };
        Self {
            include: globs(include),
            exclude: globs(exclude),
            prune_dirs,
            follow_symlinks: *follow_symlinks,
        }
    }
}

/// The exact slice of [`Config`] that decides scope membership: the
/// `[scope]` block and the output directory, whose self-exclusion glob is
/// derived below. It keys on paths alone, so no write changes membership
/// except of the paths it names. Public scan functions
/// project into this view immediately and every private helper takes
/// `&ScanConfig`, so a new membership-affecting option cannot be read
/// without surfacing in the hashed projection
/// (`builder::graph_config_hash`) — the same compiler-enforcement
/// story as `parser::ParseConfig`.
#[derive(Serialize)]
pub struct ScanConfig<'a> {
    scope: ScopeMembership<'a>,
    output_dir: &'a str,
}

impl<'a> ScanConfig<'a> {
    /// Project the membership-affecting surface out of the full config.
    pub fn new(config: &'a Config) -> Self {
        Self {
            scope: ScopeMembership::new(&config.scope),
            output_dir: &config.output.dir,
        }
    }

    /// The exclude patterns a scan actually enforces: the user's
    /// `scope.exclude` plus the files nodex writes to its output directory,
    /// which `migrate`, `rename` and `build` would otherwise treat as the
    /// user's. The self-exclusion
    /// is unconditional — `Config::validate` refuses an empty
    /// `output.dir`. `Config::validate_scope` compiles exactly this
    /// list at load, so load-accept implies scan-success.
    pub(crate) fn effective_exclude_patterns(&self) -> Vec<String> {
        with_output_files(
            self.scope.exclude.iter().map(|g| g.to_string()).collect(),
            self.output_dir,
        )
    }
}

fn with_output_files(mut exclude: Vec<String>, output_dir: &str) -> Vec<String> {
    let dir = crate::path_guard::normalize_relative(Path::new(output_dir));
    let dir = dir.as_deref().unwrap_or(output_dir);
    exclude.extend(crate::output::FILES.map(|file| format!("{dir}/{file}")));
    exclude
}

/// What a proposal says about one path: the text it would hold, that it would
/// hold something no document is read from, or that it would hold nothing at
/// all.
///
/// Absence is a distinct answer from empty bytes, and conflating them is a
/// real bug: an empty document still parses into a node, while a path a
/// proposal removes leaves the graph. A move needs both in one proposal — the
/// destination gains content and the source loses it — and without absence a
/// move cannot be expressed at all, so nothing can judge it.
#[derive(Debug, Clone)]
pub enum Proposed {
    Content(String),
    /// A file that is not text.
    Opaque,
    Absent,
}

/// Where the project's bytes are for one evaluation.
///
/// A working-tree evaluation reads the tree under `root`. A *proposal*
/// evaluation — the write plane's gates, which judge the project a mutation
/// produces before the disk holds it — reads that tree with the proposal
/// applied. Every probe that asks the filesystem a question *about the
/// project* asks it through here, or it answers about a project nobody
/// asked about: a path the proposal removes is still on disk, and one it
/// creates is not there yet. The unresolved-cause classifier is where that
/// matters most — it distinguishes "nothing is there" from "something is
/// there the graph excludes", and a stale answer moves an edge from one
/// `[[detection.unresolved_policy]]` row to another.
#[derive(Clone, Copy)]
pub struct ProjectFiles<'a> {
    root: &'a Path,
    overlay: &'a [(PathBuf, Proposed)],
    probe: Option<&'a super::file_probe::FileProbe>,
    work_tree: &'a Path,
}

impl<'a> ProjectFiles<'a> {
    /// The tree as it stands. Every read-plane evaluation, and the
    /// before-half of every proposal gate.
    pub fn working_tree(root: &'a Path) -> Self {
        Self {
            root,
            overlay: &[],
            probe: None,
            work_tree: root,
        }
    }

    /// The tree with `overlay` applied — the same slice
    /// [`build_with_overlay`](crate::builder::build_with_overlay) graphed, so
    /// the probes and the graph describe one project.
    pub fn proposed(root: &'a Path, overlay: &'a [(PathBuf, Proposed)]) -> Self {
        Self {
            root,
            overlay,
            probe: None,
            work_tree: root,
        }
    }

    /// These files as read from a checkout of the project at `work_tree` —
    /// the index `check --staged` judges. The bytes stay the checkout's;
    /// what the project runs, an external rule's program, runs where the
    /// operator's tree has it installed.
    pub fn checked_out_from(self, work_tree: &'a Path) -> Self {
        Self { work_tree, ..self }
    }

    pub(crate) fn with_probe<'b>(self, probe: &'b super::file_probe::FileProbe) -> ProjectFiles<'b>
    where
        'a: 'b,
    {
        ProjectFiles {
            root: self.root,
            overlay: self.overlay,
            probe: self.probe.or(Some(probe)),
            work_tree: self.work_tree,
        }
    }

    /// The project root — for the probes that walk it, and for the rules
    /// that measure git rather than files.
    pub fn root(&self) -> &'a Path {
        self.root
    }

    /// The project's directory in the operator's working tree: [`Self::root`]
    /// unless these files are a checkout ([`Self::checked_out_from`]).
    pub fn work_tree(&self) -> &'a Path {
        self.work_tree
    }

    /// The proposal these files are read with, empty for a tree as it stands.
    pub(crate) fn overlay(&self) -> &'a [(PathBuf, Proposed)] {
        self.overlay
    }

    /// The text each of `nodes` was graphed from in this evaluation, read the
    /// way the build read it — the proposal's where one names the document
    /// under any of its spellings, the tree's otherwise — and canonicalized as
    /// the parser reads it. Bytes that are no longer the ones a node was built
    /// from refuse rather than pass as a revision the graph never read.
    pub(crate) fn graphed_texts(
        &self,
        nodes: &[&crate::model::Node],
        follow_symlinks: bool,
    ) -> crate::error::Result<Vec<String>> {
        let by_entry = overlay_by_entry(self.root, self.overlay, follow_symlinks);
        nodes
            .iter()
            .map(|node| {
                let text = match proposed_document_content(
                    self.root,
                    self.overlay,
                    by_entry.as_ref(),
                    &node.path,
                ) {
                    Some(proposed) => proposed.to_string(),
                    None => {
                        let path = self.root.join(&node.path);
                        std::fs::read_to_string(&path)
                            .map_err(|source| crate::error::Error::Io { path, source })?
                    }
                };
                node.canonical_text(&text)
            })
            .collect()
    }

    /// Whether the project holds readable content at `rel`, a normalised
    /// root-relative path. `admit_dirs` widens the answer to directories for
    /// the path-only relation, whose targets name code rather than
    /// documents. The proposal answers first where it speaks at all.
    pub(crate) fn holds(&self, rel: &Path, admit_dirs: bool) -> bool {
        match self.overlay.iter().find(|(path, _)| path == rel) {
            Some((_, Proposed::Content(_) | Proposed::Opaque)) => true,
            Some((_, Proposed::Absent)) => false,
            // A proposal that puts a file somewhere puts every directory
            // on the way there too — the write makes them before it makes the
            // file. Only a path-only target asks about a directory, and it is
            // exactly the caller that would otherwise read the tree's answer
            // for a directory the proposal is about to create.
            None if admit_dirs
                && self.overlay.iter().any(|(path, proposed)| {
                    !matches!(proposed, Proposed::Absent)
                        && path.parent().is_some_and(|parent| parent.starts_with(rel))
                }) =>
            {
                true
            }
            None => {
                self.probe.map_or_else(
                    || super::file_probe::FileProbe::default().holds(self.root, rel, admit_dirs),
                    |probe| probe.holds(self.root, rel, admit_dirs),
                ) && !strands(self.root, self.overlay, rel)
            }
        }
    }
}

/// In-scope document paths, plus every way this walk declined to yield one.
/// Each decline is reported on the build result so it is auditable rather
/// than silent — a document the build never saw is a document no rule
/// judged, and the loss has to be visible from the outside.
#[derive(Debug, Default)]
pub struct ScopeScan {
    pub paths: Vec<PathBuf>,
    /// In-scope paths whose resolved location lies outside the scanned root,
    /// dropped because they are not part of it. Only a confined scan
    /// ([`scan_ref`]) produces these: the working tree follows a symlink out
    /// of the project by design, and the writer-skip discipline is what keeps
    /// a write from following it back.
    pub escaping: Vec<PathBuf>,
    /// Entries the walk reached that are neither a file to read nor a
    /// directory to descend: a symlink whose target is absent, or a socket /
    /// FIFO / device node. The walk classifies by `is_dir` / `is_file`, both
    /// of which answer false here, so without this the entry would fall out of
    /// the classification with no record anywhere. Gated by what the walk
    /// decides type-blind (`scope.prune_dirs`, the hidden guard) and nothing
    /// narrower — the document globs cannot judge an entry whose type is
    /// unknowable.
    pub dangling: Vec<PathBuf>,
    /// The subset of [`Self::dangling`] standing where the scope admits a
    /// document. Any other may have led to anything.
    pub dangling_in_scope: Vec<PathBuf>,
    /// Directory symlinks the walk did not descend, because
    /// `scope.follow_symlinks` is off. Documents below them are not graphed,
    /// which is a decline to yield and so is reported like every other.
    pub unfollowed: Vec<PathBuf>,
    /// The subset of [`Self::unfollowed`] a `scope.include` pattern could
    /// reach below — the part that bounds the document corpus rather than the
    /// walk. A validation run says this out loud; the whole accounting stays
    /// on the build result.
    pub unfollowed_in_scope: Vec<PathBuf>,
    /// Names the scan holds a document under but does not use, each paired
    /// with the one it does, as `(not used, in use)`. A directory reached by
    /// more than one path produces these, and a link to a document that gives
    /// it the same id and kind. Nothing is lost — the document is graphed under
    /// the name in use — so this is not a decline; it is reported because a path
    /// the operator can read that the graph does not carry needs an
    /// explanation, and because a write seam naming an unused one has to say
    /// which name to use instead.
    pub aliases: Vec<(PathBuf, PathBuf)>,
    /// The `scope.exclude` patterns, by position, that kept out an entry the
    /// walk reached and the rest of the policy would have taken: a document,
    /// or a directory an include could reach below. A pattern missing here
    /// excluded nothing on this scan.
    pub excludes_applied: BTreeSet<usize>,
}

impl ScopeScan {
    /// Everything that kept this scan from a document it may have been meant
    /// to hold, for `action`: [`boundary_warning`] and [`dangling_warning`].
    pub fn unread_warnings(&self, action: &str) -> Vec<crate::Warning> {
        boundary_warning(&self.unfollowed_in_scope, action)
            .into_iter()
            .chain(dangling_warning(&self.dangling_in_scope))
            .collect()
    }

    /// Whether this scan holds a document at `path`, a normalized project path.
    ///
    /// A path naming a document the scan holds under another name is refused,
    /// naming the one in use: the answer would be about that document, and a
    /// caller keyed on the name it asked under would attach it to nothing the
    /// graph carries.
    pub fn admits(&self, path: &Path) -> Result<bool> {
        if let Some((_, named)) = self.aliases.iter().find(|(unused, _)| unused == path) {
            return Err(Error::InvalidArgument(format!(
                "path {:?} names the document the graph carries as {:?}; use that path",
                crate::path_guard::forward_string(path),
                crate::path_guard::forward_string(named)
            )));
        }
        Ok(self.paths.iter().any(|admitted| admitted == path))
    }

    /// Whether the entry at `path` is one the scope takes: [`Self::admits`],
    /// and a link to a document besides. It is a file of its own, which a
    /// removal takes away and git lists, whatever name the graph carries.
    pub fn takes(&self, root: &Path, path: &Path) -> Result<bool> {
        let names_a_document = self.aliases.iter().any(|(unused, _)| unused == path);
        if names_a_document && crate::path_guard::is_symlink(&root.join(path)) {
            return Ok(true);
        }
        self.admits(path)
    }
}

/// The boundary a scan could not read, as the one warning every command built
/// on it emits — or `None` when the walk reached everything an include pattern
/// could have admitted.
///
/// One phrasing, in one place: a command that reasons across a graph has to
/// say what the graph is missing, and three of them saying it three ways is
/// three chances for one of them to drift.
pub fn boundary_warning(unfollowed_in_scope: &[PathBuf], action: &str) -> Option<crate::Warning> {
    if unfollowed_in_scope.is_empty() {
        return None;
    }
    let names: Vec<String> = unfollowed_in_scope
        .iter()
        .map(|p| crate::path_guard::forward_string(p))
        .collect();
    Some(crate::Warning::new(
        crate::WarningCode::ScopeCoverage,
        format!(
            "{} directory symlink(s) were not descended, so nothing below them was read ({}); \
             set scope.follow_symlinks to {action} documents that live behind a link, or add \
             each to scope.exclude as `<link>/**` to leave them out",
            names.len(),
            names.join(", "),
        ),
    ))
}

/// The entries a document may have been meant to stand at and nothing could be
/// read from. A submodule that was not fetched leaves every link into it so.
pub fn dangling_warning(dangling_in_scope: &[PathBuf]) -> Option<crate::Warning> {
    if dangling_in_scope.is_empty() {
        return None;
    }
    let names: Vec<String> = dangling_in_scope
        .iter()
        .map(|p| crate::path_guard::forward_string(p))
        .collect();
    Some(crate::Warning::new(
        crate::WarningCode::ScopeCoverage,
        format!(
            "{} document(s) in scope are links leading nowhere, so nothing was read there ({}); \
             restore what each points at, a submodule not fetched among them, or name it in \
             scope.exclude",
            names.len(),
            names.join(", ")
        ),
    ))
}

/// A scan that selected nothing, said out loud. `action` is what the caller
/// would have done with the corpus. A build supplies one verb for every
/// command that graphs through it, since one run emits both of the scan's
/// disclosures and naming any one of those commands' jobs would be a foreign
/// verb in the rest; a command that scans without building (`migrate`,
/// `check --content` asking about the project it gates against) supplies its
/// own.
///
/// An empty scan is either a brand-new project or a mis-scoped one — a typo'd
/// `scope.include` that misses the real documents — and the two look identical
/// in every result: no violations, no changes, no nodes. It belongs here
/// rather than to any one command's report because what it discloses is a
/// property of the scan, so every command that scans owes it, whether or not
/// it goes on to build a graph.
pub fn coverage_warning(scan: &ScopeScan, action: &str) -> Option<crate::Warning> {
    scan.paths.is_empty().then(|| {
        crate::Warning::new(
            crate::WarningCode::ScopeCoverage,
            format!(
                "scope matched no files — nothing was scanned, so there is nothing to {action}; \
                 verify the [scope] config (include / exclude / prune_dirs / follow_symlinks) if your \
                 project has documents"
            ),
        )
    })
}

/// Scan the filesystem for in-scope document paths.
pub fn scan_scope(root: &Path, config: &Config) -> Result<ScopeScan> {
    scan_scope_with_overlay(root, config, &[])
}

/// [`scan_scope`] for a materialised git ref: a path whose resolved location
/// lies outside `root` is not part of that ref.
///
/// The working tree legitimately follows a symlink out of the project — the
/// bytes there are the bytes the operator sees, and the writer-skip
/// discipline keeps a write from following it back. A checkout is different:
/// git recorded the link, not its target, so following one out of the
/// checkout reads the *present* and presents it as the ref's past. A lock
/// comparing that against the working tree finds them identical and never
/// fires, which is a silence no advisory can make honest — the document has
/// no faithful content at the ref, so it has none here either.
pub fn scan_ref(root: &Path, checkout: &Path, config: &Config) -> Result<ScopeScan> {
    scan_documents(root, config, &[], Confinement::within(checkout))
}

/// [`scan_scope`] with proposed content overlaid: each overlay
/// `(rel_path, content)` participates in scope exactly as if it were
/// that file's on-disk bytes. A not-yet-written path joins the
/// candidate set under the same static policy the walk applies, so an
/// overlay graph and the real post-write build can never disagree about a
/// path's membership.
pub fn scan_scope_with_overlay(
    root: &Path,
    config: &Config,
    overlay: &[(PathBuf, Proposed)],
) -> Result<ScopeScan> {
    scan_documents(root, config, overlay, Confinement::default())
}

/// The scope's compiled patterns: what a path's spelling alone decides —
/// `include`, `exclude`, `prune_dirs` and the hidden-segment opt-in. The walk
/// asks them of every entry it reaches; a path a commit recorded, where no
/// tree is walked, is judged by them alone.
pub struct ScopeSpelling {
    include: GlobSet,
    exclude: GlobSet,
    excluded_subtrees: SubtreeExcludes,
    leads: Vec<IncludeLead>,
    prune_dirs: Vec<String>,
}

impl ScopeSpelling {
    pub fn new(config: &Config) -> Result<Self> {
        let scan = ScanConfig::new(config);
        Self::of(
            &config.scope.include_globs(),
            &scan.effective_exclude_patterns(),
            scan.scope.prune_dirs,
            "scope",
        )
    }

    /// The files `[citations]` names, under the walk rules of `[scope]`.
    pub(crate) fn citing(config: &Config) -> Result<Self> {
        Self::of(
            &globs(&config.citations.include),
            &with_output_files(globs(&config.citations.exclude), &config.output.dir),
            &config.scope.prune_dirs,
            "citations",
        )
    }

    fn of(
        include: &[String],
        exclude: &[String],
        prune_dirs: &[String],
        section: &str,
    ) -> Result<Self> {
        Ok(Self {
            include: build_globset(include, &format!("{section}.include"))?,
            exclude: build_globset(exclude, &format!("{section}.exclude"))?,
            excluded_subtrees: build_subtree_excludes(exclude)?,
            // Hidden paths (`.draft.md`, `.archive/`, `.claude/`, …) are
            // skipped by default — the ripgrep / fd / git convention, since
            // dot-prefixed entries are overwhelmingly editor state or tooling
            // config. An include pattern overrides that default for exactly
            // the segments it names literally: `.claude/routines/*.md` opts
            // `.claude` in, while a greedy `**/*.md` does not. The include
            // pattern is the opt-in; there is no separate flag to keep in sync.
            leads: include_leads(include),
            prune_dirs: prune_dirs.to_vec(),
        })
    }

    /// Whether the spelling admits `rel_path`, a project path, as a document.
    /// The links a walk would descend are the filesystem's to answer, and are
    /// not asked.
    pub fn admits(&self, rel_path: &Path) -> bool {
        self.policy(false, Confinement::default(), None)
            .admits(rel_path)
    }

    /// The literal directory or file each include pattern opens with, one per
    /// pattern; an empty one opens with a wildcard and reaches the whole
    /// project. Every admitted path lies under one of them.
    pub fn include_roots(&self) -> Vec<String> {
        self.leads
            .iter()
            .map(|lead| lead.literal.join("/"))
            .collect()
    }

    fn policy<'a>(
        &'a self,
        follow_symlinks: bool,
        confine: Confinement<'a>,
        output: Option<&'a Path>,
    ) -> WalkPolicy<'a> {
        WalkPolicy {
            include: &self.include,
            exclude: &self.exclude,
            excluded_subtrees: &self.excluded_subtrees,
            leads: &self.leads,
            prune_dirs: &self.prune_dirs,
            follow_symlinks,
            confine,
            output,
        }
    }
}

/// The directory a scan may not leave through a link, for a link to a directory
/// and for one to a file. `None` resolves it wherever it leads — the working
/// tree's reader-follows discipline.
#[derive(Clone, Copy, Default)]
struct Confinement<'a> {
    directories: Option<&'a Path>,
    files: Option<&'a Path>,
}

impl<'a> Confinement<'a> {
    /// Keep to the *checkout*, which is the boundary of what the ref recorded.
    /// Not the project root: a project inside a larger repository may hold an
    /// in-scope link to a tracked sibling outside itself, and the ref records
    /// that sibling — treating it as an escape would drop real history.
    fn within(checkout: &'a Path) -> Self {
        Self {
            directories: Some(checkout),
            files: Some(checkout),
        }
    }
}

/// What one scan found.
struct Scanned {
    scan: ScopeScan,
    /// Whether a followed link put a directory under a second name, which
    /// leaves a file below it under each.
    aliased: bool,
    /// The documents found that are links to a file.
    linked: Vec<PathBuf>,
    unreadable: Vec<(PathBuf, std::io::Error)>,
}

fn scan_documents(
    root: &Path,
    config: &Config,
    overlay: &[(PathBuf, Proposed)],
    confinement: Confinement<'_>,
) -> Result<ScopeScan> {
    let Scanned {
        mut scan,
        aliased,
        mut linked,
        unreadable,
    } = scan(
        ProjectFiles::proposed(root, overlay),
        &ScopeSpelling::new(config)?,
        config.scope.exclude.len(),
        &config.output.dir,
        config.scope.follow_symlinks,
        &Ignored::default(),
        confinement,
    );
    if let Some((path, source)) = unreadable.into_iter().next() {
        return Err(Error::Io { path, source });
    }
    // One document per entry. Where the walk found one name for every
    // directory this is the identity map, so it is not computed: resolving each
    // document's entry is a `canonicalize` per document.
    if aliased {
        scan.paths = documents_by_file(root, scan.paths, &mut scan.aliases);
        scan.paths.sort();
    }
    // By name, which is the same everywhere `read_dir` is not.
    linked.sort();
    let mut links = Vec::new();
    for link in linked {
        // What a proposal writes at a link stands there as a file.
        if !scan.paths.contains(&link) || overlay.iter().any(|(path, _)| *path == link) {
            continue;
        }
        if strands(root, overlay, &link) {
            scan.dangling.push(link.clone());
            scan.dangling_in_scope.push(link.clone());
        } else if let Some(file) = Linked::of(root, &link) {
            let Some(document) = file.document(root, config, overlay, &scan.paths, &links) else {
                links.push(file);
                continue;
            };
            for (_, named) in &mut scan.aliases {
                if *named == link {
                    named.clone_from(&document);
                }
            }
            scan.aliases.push((link.clone(), document));
        } else {
            continue;
        }
        scan.paths.retain(|path| *path != link);
    }
    scan.aliases.sort();
    scan.dangling.sort();
    scan.dangling_in_scope.sort();
    Ok(scan)
}

/// Walk `root` for what `spelling` admits. `excludes` counts the exclude
/// patterns the project declared, which come before nodex's own, and `ignored`
/// is what the walk passes over as though it were not there.
fn scan(
    files: ProjectFiles<'_>,
    spelling: &ScopeSpelling,
    excludes: usize,
    output_dir: &str,
    follow_symlinks: bool,
    ignored: &Ignored,
    confinement: Confinement<'_>,
) -> Scanned {
    let ProjectFiles { root, overlay, .. } = files;
    // A confined scan compares against the boundary's *real* location, so a
    // checkout reached through a symlink does not read as an escape from
    // itself.
    let real = |boundary: Option<&Path>| {
        boundary.map(|path| std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf()))
    };
    let (directories, files) = (real(confinement.directories), real(confinement.files));
    let output = output_location(root, output_dir);
    let confine = Confinement {
        directories: directories.as_deref(),
        files: files.as_deref(),
    };
    let policy = spelling.policy(follow_symlinks, confine, output.as_deref());
    let mut found = WalkFindings::default();
    walk_dir(root, root, &policy, ignored, &mut found);
    found.keep_links_hiding_documents(root, &policy, ignored);
    let WalkFindings {
        mut paths,
        linked,
        mut dangling,
        mut dangling_in_scope,
        mut unfollowed,
        mut unfollowed_in_scope,
        undescended,
        mut escaping,
        dir_names,
        aliased,
        excluded,
        unreadable,
    } = found;

    // Overlay paths join or leave the candidate set under the same static
    // policy the walk just applied entry by entry. A path the proposal removes
    // leaves it whether or not the walk found it on disk — that is what makes a
    // move expressible: the destination joins and the source goes.
    //
    // A proposal names a document, not a spelling of one: where the walk
    // reached a directory under several names, the file the proposal names is
    // admitted under each, and removing only the string the caller typed would
    // leave the document behind under another name — a move whose source is
    // both gone and still present. So the match is on the entry a path
    // resolves to wherever the walk found more than one name for anything.
    for (rel_path, proposed) in overlay {
        match proposed {
            Proposed::Content(_) | Proposed::Opaque => {
                for candidate in proposal_names(root, rel_path, &dir_names) {
                    let entry = entry_of(root, &candidate);
                    if !paths.contains(&candidate)
                        && policy.admits(&candidate)
                        && !beneath(&undescended, &candidate)
                        && !(entry.parent())
                            .is_some_and(|dir| policy.is_output(dir, entry.file_name()))
                    {
                        paths.push(candidate);
                    }
                }
            }
            Proposed::Absent => {
                if policy.follow_symlinks {
                    let leaving = entry_of(root, rel_path);
                    paths.retain(|p| entry_of(root, p) != leaving);
                } else {
                    paths.retain(|p| p != rel_path);
                }
            }
        }
    }

    // Sort for deterministic processing order
    paths.sort();
    dangling.sort();
    dangling_in_scope.sort();
    unfollowed.sort();
    unfollowed_in_scope.sort();
    escaping.sort();
    let scan = ScopeScan {
        paths,
        dangling,
        dangling_in_scope,
        unfollowed,
        unfollowed_in_scope,
        escaping,
        aliases: Vec::new(),
        excludes_applied: excluded
            .into_iter()
            .filter(|&index| index < excludes)
            .collect(),
    };
    Scanned {
        scan,
        aliased,
        linked,
        unreadable,
    }
}

/// Where the output directory really is, so reaching it under any name is
/// reaching it. Absent until nodex has written there, which is also when
/// there is nothing inside to admit.
/// Kept only where it is strictly inside the project: an output directory
/// that resolves to the root — or above it, through a link — would decline
/// every directory in the project and leave nothing scanned. `Config`
/// refuses the lexical spellings of that; a link is only knowable here.
fn output_location(root: &Path, output_dir: &str) -> Option<PathBuf> {
    std::fs::canonicalize(root)
        .ok()
        .zip(std::fs::canonicalize(root.join(output_dir.trim_end_matches('/'))).ok())
        .filter(|(real_root, output)| output != real_root && output.starts_with(real_root))
        .map(|(_, output)| output)
}

/// Scan for the files `[citations]` names, a document among them included, and
/// the directories below which none could be read. `checkout` is the ref's,
/// where the files are one's.
///
/// What git `ignored` is on one machine and not in the project: a build's
/// output repeats the names its sources hold, and would answer for documents
/// differently in every checkout of one commit.
///
/// Links are followed whatever `scope.follow_symlinks` says, since that keeps
/// one path per document and a citing file is only read: one reached under
/// several names is listed under each. A linked directory outside the project
/// holds other projects' files, so it is one of the `escaping`. The
/// `excludes_applied` are `citations.exclude`'s.
pub(crate) fn scan_citing(
    files: ProjectFiles<'_>,
    checkout: Option<&Path>,
    ignored: &Ignored,
    config: &Config,
) -> Result<(ScopeScan, Vec<PathBuf>)> {
    let Scanned {
        scan, unreadable, ..
    } = scan(
        files,
        &ScopeSpelling::citing(config)?,
        config.citations.exclude.len(),
        &config.output.dir,
        true,
        ignored,
        Confinement {
            directories: Some(files.root),
            files: checkout,
        },
    );
    let unreadable = unreadable
        .into_iter()
        .map(|(path, _)| path.trim_prefix(files.root).to_path_buf())
        .collect();
    Ok((scan, unreadable))
}

/// The compiled static scope policy: non-content pruning, hidden-segment
/// opt-in, include / exclude globs. The walk applies it entry by entry and
/// [`WalkPolicy::admits`] applies it to a single candidate path, so an
/// overlay path not yet on disk is judged by exactly what the walk judges.
struct WalkPolicy<'a> {
    include: &'a GlobSet,
    exclude: &'a GlobSet,
    excluded_subtrees: &'a SubtreeExcludes,
    leads: &'a [IncludeLead],
    prune_dirs: &'a [String],
    follow_symlinks: bool,
    /// The real locations this scan must keep to.
    confine: Confinement<'a>,
    /// The real location of `output.dir`, when it exists.
    ///
    /// `effective_exclude_patterns` excludes nodex's own files there by glob,
    /// which names one spelling; the exclusion it states is unconditional, and
    /// a directory is a location rather than a spelling. Without this, a link
    /// pointing at the output directory admits `GRAPH.md` as a project
    /// document, and `migrate` writes frontmatter into it.
    output: Option<&'a Path>,
}

impl WalkPolicy<'_> {
    /// Whether the entry `name` of the directory really at `dir` is a file
    /// nodex writes.
    fn is_output(&self, dir: &Path, name: Option<&OsStr>) -> bool {
        self.output == Some(dir)
            && name.is_some_and(|name| crate::output::FILES.iter().any(|file| name == *file))
    }

    /// A descent is unnecessary when no include's literal prefix can reach
    /// it, or an exclude covers every descendant. Other file exclusions do
    /// not constrain descent.
    fn could_admit_below(&self, rel: &str, segments: &[&str]) -> bool {
        self.leads.iter().any(|lead| lead.could_reach(segments))
            && !self.excluded_subtrees.globs.is_match(rel)
    }

    /// The exclude patterns that alone keep the walk out of a directory an
    /// include could reach below.
    fn excluding_below(&self, rel: &str, segments: &[&str]) -> Vec<usize> {
        match self.leads.iter().any(|lead| lead.could_reach(segments)) {
            true => self
                .excluded_subtrees
                .globs
                .matches(rel)
                .into_iter()
                .map(|index| self.excluded_subtrees.patterns[index])
                .collect(),
            false => Vec::new(),
        }
    }
}

impl WalkPolicy<'_> {
    /// Whether a resolved entry lies outside `boundary`, one of
    /// [`Self::confine`]'s.
    fn escapes(boundary: Option<&Path>, resolved: Option<&Path>) -> bool {
        boundary
            .zip(resolved)
            .is_some_and(|(boundary, real)| !real.starts_with(boundary))
    }
}

impl WalkPolicy<'_> {
    /// Whether the walk goes near `segments` at all.
    ///
    /// These are the tests that answer the same way whatever the entry turns
    /// out to be: `scope.prune_dirs` names path segments and the hidden guard
    /// reads them, so both a directory the walk would descend and a file it
    /// would admit are settled by the same verdict. `include` / `exclude` are
    /// globs over a *document* path, so they only ever answer the file
    /// reading. Directory descent additionally requires
    /// [`Self::could_admit_below`]; documents are matched one by one.
    ///
    /// That split is what an entry resolving to neither can be judged by: its
    /// target is gone, so which reading applied is unknowable, and only the
    /// type-independent half of the policy still holds.
    fn walks(&self, segments: &[&str]) -> bool {
        !segments
            .iter()
            .any(|s| self.prune_dirs.iter().any(|d| d == s))
            && !hidden_path_skipped(segments, self.leads)
    }

    /// Whether this policy admits `rel_path` as an in-scope document.
    ///
    /// The hidden-path opt-in is decided here by [`hidden_admitted`], over
    /// the whole pattern rather than through a lead: a document has a path,
    /// so the question can be asked exactly. Only the walk — which has a
    /// directory and no document — needs the lead's positional reading, and
    /// that one is deliberately the permissive half.
    fn admits(&self, rel_path: &Path) -> bool {
        self.judge(rel_path).admitted()
    }

    /// The policy's verdict on one candidate: whether everything but the
    /// exclude patterns takes it, and which exclude patterns refuse it.
    fn judge(&self, rel_path: &Path) -> Judged {
        let rel_str = crate::path_guard::forward_string(rel_path);
        let segments: Vec<&str> = rel_str.split('/').collect();
        let selected = !segments
            .iter()
            .any(|s| self.prune_dirs.iter().any(|d| d == s))
            && self.include.is_match(&rel_str)
            && hidden_admitted(self.leads, &rel_str);
        Judged {
            selected,
            excluding: match selected {
                true => self.exclude.matches(&rel_str),
                false => Vec::new(),
            },
        }
    }
}

/// What the static policy says of one candidate path.
struct Judged {
    /// Whether everything but `scope.exclude` takes it.
    selected: bool,
    /// The exclude patterns, by position, that match it; empty unless
    /// selected, since a pattern only keeps out what would otherwise come in.
    excluding: Vec<usize>,
}

impl Judged {
    fn admitted(&self) -> bool {
        self.selected && self.excluding.is_empty()
    }
}

/// What one walk yielded: the documents, and every path it declined.
#[derive(Default)]
struct WalkFindings {
    paths: Vec<PathBuf>,
    /// Those of `paths` that are links to a file.
    linked: Vec<PathBuf>,
    dangling: Vec<PathBuf>,
    /// [`ScopeScan::dangling_in_scope`].
    dangling_in_scope: Vec<PathBuf>,
    escaping: Vec<PathBuf>,
    unfollowed: Vec<PathBuf>,
    /// The subset of `unfollowed` an `scope.include` pattern could reach below.
    ///
    /// `unfollowed` is the whole accounting — every reached link the walk declined,
    /// reported so the boundary is auditable. This is the part that bounds the
    /// *document corpus*, which is what a validation run has to say out loud:
    /// a link no include pattern can reach below holds nothing the scan would
    /// have admitted, and announcing it on every run would be a warning no
    /// configuration can clear. Nor does one whose documents the walk reached
    /// where they are.
    unfollowed_in_scope: Vec<PathBuf>,
    /// Every directory the walk declined to enter because of where it leads.
    ///
    /// A proposed path is in scope only where the walk would have reached it,
    /// and the globs cannot answer that: they judge a path's spelling, while
    /// these declines are about its location. Without them a write seam
    /// approves a document below a link it does not descend, writes it, and the
    /// next build cannot see it. Superset of `unfollowed`, which is the part
    /// the operator is told about.
    undescended: Vec<PathBuf>,
    /// Every name the walk reached each directory under, keyed by identity.
    ///
    /// Only a followed link puts a directory under a second name, and only
    /// then is this populated. A proposal names a file inside one of these
    /// directories, and the scan has to judge it under every name the walk
    /// would produce for it — otherwise the one name the caller happened to
    /// type is the only one considered, and the post-write build, which sees
    /// them all, keeps a different one.
    dir_names: BTreeMap<PathBuf, Vec<PathBuf>>,
    /// Whether the walk reached one directory under more than one name.
    ///
    /// Deduplication is needed only when a directory was reached under several
    /// names. Proposals still resolve by entry whenever links are followed:
    /// their submitted spelling may lie in a subtree the walk excluded.
    aliased: bool,
    /// [`ScopeScan::excludes_applied`], over every effective exclude pattern.
    excluded: BTreeSet<usize>,
    /// Directories whose entries could not all be listed.
    unreadable: Vec<(PathBuf, std::io::Error)>,
}

impl WalkFindings {
    /// Leave [`Self::unfollowed_in_scope`] the links behind which stands a
    /// document this walk did not reach. One leading to a directory of the
    /// project the walk read anyway hides nothing, and following it would only
    /// give its documents other names.
    fn keep_links_hiding_documents(
        &mut self,
        root: &Path,
        policy: &WalkPolicy<'_>,
        ignored: &Ignored,
    ) {
        let links = std::mem::take(&mut self.unfollowed_in_scope);
        if links.is_empty() {
            return;
        }
        let reached: BTreeSet<&PathBuf> = self.paths.iter().chain(&self.unfollowed).collect();
        let hides = |link: &PathBuf| {
            let here = std::fs::canonicalize(root)
                .ok()
                .zip(std::fs::canonicalize(root.join(link)).ok())
                .and_then(|(root, target)| Some(target.strip_prefix(root).ok()?.to_path_buf()));
            let Some(here) = here else {
                return true;
            };
            let mut below = WalkFindings::default();
            walk_dir(root, &root.join(link), policy, ignored, &mut below);
            below
                .paths
                .iter()
                .chain(&below.unfollowed_in_scope)
                .any(|named| !reached.contains(&here.join(named.trim_prefix(link))))
        };
        self.unfollowed_in_scope = links.into_iter().filter(hides).collect();
    }
}

/// The overlay bytes for `rel_path`, when the path is overlaid.
pub(crate) fn proposed_for<'a>(
    overlay: &'a [(PathBuf, Proposed)],
    rel_path: &Path,
) -> Option<&'a Proposed> {
    overlay
        .iter()
        .find(|(p, _)| p == rel_path)
        .map(|(_, proposed)| proposed)
}

/// The overlay keyed by filesystem entry rather than by the name a proposal
/// happened to type, for a scan that admits a document under more than one.
///
/// A reader keying on a path sees every admitted spelling — deliberately,
/// because each names the document as truthfully as the others — while a
/// proposal names exactly one. Asked by spelling, such a reader finds no
/// proposal for the other names and reads the disk for the very bytes the
/// proposal is replacing, so the overlay scan and the post-write scan reach
/// different answers about the same document.
///
/// Needed whenever directory links are followed: a proposal may name a
/// document through a spelling whose subtree the walk excluded.
pub(crate) fn overlay_by_entry<'a>(
    root: &Path,
    overlay: &'a [(PathBuf, Proposed)],
    follow_symlinks: bool,
) -> Option<BTreeMap<PathBuf, &'a Proposed>> {
    (follow_symlinks && !overlay.is_empty()).then(|| {
        overlay
            .iter()
            .map(|(rel_path, proposed)| (entry_of(root, rel_path), proposed))
            .collect()
    })
}

/// The bytes a proposal puts on the *document* at `rel_path`, under whichever
/// of its names the proposal used — the one way an overlay is read, so the
/// scope pass and the parse pass of a single build cannot resolve the same
/// proposal differently. See [`overlay_by_entry`] for why the question is
/// asked of the document rather than of the spelling. A document that is a link
/// holds what a proposal puts in the file it leads to.
pub(crate) fn proposed_document_content<'a>(
    root: &Path,
    overlay: &'a [(PathBuf, Proposed)],
    by_entry: Option<&BTreeMap<PathBuf, &'a Proposed>>,
    rel_path: &Path,
) -> Option<&'a str> {
    let named = match by_entry {
        Some(by_entry) => by_entry.get(&entry_of(root, rel_path)).copied(),
        None => proposed_for(overlay, rel_path),
    };
    let linked = || {
        if overlay.is_empty() || !crate::path_guard::is_symlink(&root.join(rel_path)) {
            return None;
        }
        let file = file_linked(root, rel_path)?;
        (overlay.iter())
            .find(|(path, _)| entry_of(root, path) == file)
            .map(|(_, proposed)| proposed)
    };
    match named.or_else(linked)? {
        Proposed::Content(content) => Some(content.as_str()),
        Proposed::Opaque | Proposed::Absent => None,
    }
}

/// The leading part of one `scope.include` pattern that a path's segments
/// can be read against position by position.
pub(crate) struct IncludeLead {
    /// Components spelled with none of `* ? [ { \`, so each matches exactly
    /// its own text and none can span a separator — the part every path the
    /// pattern matches must have exactly. (nodex compiles include globs with
    /// globset's default, where `*` and `?` cross `/`, a class may contain
    /// one, an alternate may span one, and `\/` is a literal one; excluding
    /// all five is what makes a component provably one segment wide.)
    literal: Vec<String>,
    /// Every component from the lead onward, compiled. Past the lead no
    /// component can be lined up with a position, so the walk asks a weaker
    /// question — could *any* of them discriminate on this segment's dot? —
    /// and asks globset, which is what tells `**/*.md`, where none can, from
    /// `**/.obsidian/**/*.md` and `**/*.hidden/**/*.md`, where one can. A
    /// component that does not compile on its own is `None`: the split did
    /// not recover the pattern's real structure there, so nothing about it
    /// can be claimed and the walk goes.
    tail: Vec<Option<GlobMatcher>>,
    /// The whole pattern, compiled. The hidden-path opt-in is *per pattern*
    /// — one include naming a dotted segment opts that path in however many
    /// greedy siblings sit beside it — so the question cannot be asked of
    /// the merged set, where a greedy sibling would answer for everyone.
    whole: GlobMatcher,
}

impl IncludeLead {
    /// Whether a path with these `segments` — or anything below it — could
    /// still match the pattern, judged on the literal run alone. Truncation
    /// is the safe direction here: a shorter run bounds less, so the answer
    /// errs toward "could reach".
    fn could_reach(&self, segments: &[&str]) -> bool {
        let shared = self.literal.len().min(segments.len());
        self.literal[..shared] == segments[..shared]
    }

    /// Whether the walk should go near `segments` despite a hidden segment
    /// in them — the *descent* half of the hidden-path opt-in, and
    /// deliberately the permissive half.
    ///
    /// A lead reads a pattern position by position, and a component that can
    /// consume any number of segments makes every later position unreadable —
    /// including, for a leading `**`, its own. Past the literal run, then, the
    /// question is not *which* component governs this segment but whether any
    /// of them could: if none discriminates on this segment's dot, no
    /// completion of the pattern opts it in and the tree is pruned — which is
    /// what keeps a greedy `**/*.md` out of every dotted directory. If one
    /// does, the walk goes.
    ///
    /// Asked of globset for the segment actually in hand, never of the
    /// pattern's text: `*.hidden` starts with a wildcard and still insists on
    /// the dot, which a text rule read the other way and pruned a corpus the
    /// include matched.
    ///
    /// Nothing is admitted on the permissive answer: [`hidden_admitted`]
    /// decides each document exactly, over the whole pattern, where no
    /// alignment is needed. So this may only ever be *wider* than admission,
    /// never narrower — a walk that stops short of a document admission would
    /// take is a corpus silently missing part of itself.
    fn may_hold_hidden(&self, segments: &[&str]) -> bool {
        if !self.could_reach(segments) {
            return false;
        }
        segments
            .iter()
            .enumerate()
            .all(|(i, segment)| match segment.starts_with('.') {
                false => true,
                // Inside the literal run `could_reach` already established
                // that the component's text *is* this segment.
                true if i < self.literal.len() => true,
                true => self.tail.iter().any(|component| match component {
                    Some(component) => discriminates_on_leading_dot(component, segment),
                    None => true,
                }),
            })
    }

    /// The literal segments, for the one consumer that compares them against
    /// strings the config guarantees carry no glob metacharacter
    /// (`scope.prune_dirs`): equality with such a string can only mean that
    /// literal, so the comparison is exact rather than a guess.
    pub(crate) fn literal_segments(&self) -> &[String] {
        &self.literal
    }
}

/// Whether `component` discriminates on the leading `.` where `segment`
/// sits: it matches the segment as spelled, and stops matching once that dot
/// is replaced.
///
/// This is the hidden-path opt-in's real question, and it is globset's to
/// answer. "Does the pattern spell this segment" — the text reading — fails
/// every escape and character-class spelling of the same literal, and a
/// pattern that can only match a hidden entry (`.*`) spells no segment at
/// all while opting in as plainly as any.
///
/// Exact for the patterns an operator writes, and inexact in the safe
/// direction otherwise. A component matching both `.y` and `xy` through one
/// class (`[.x]y`) discriminates by this test though it does not *insist* on
/// the dot — it is granted, and the tree is walked, where every document is
/// still admitted only by the include globset itself, so the grant costs a
/// walk and admits nothing extra. In the other direction, two probe
/// characters rather than one mean a component that happens to admit one of
/// them answers "does not discriminate": the tree is skipped, and the
/// per-pattern "matched no files" warning says so out loud.
fn discriminates_on_leading_dot(component: &GlobMatcher, segment: &str) -> bool {
    let Some(rest) = segment.strip_prefix('.') else {
        return false;
    };
    component.is_match(segment)
        && ['\u{1}', '\u{2}']
            .iter()
            .all(|probe| !component.is_match(format!("{probe}{rest}")))
}

/// The leading run of each include pattern, in the form both the reachability
/// bound and the hidden-path opt-in read it. `.claude/**/*.md` → literal
/// `[.claude]`, boundary `**`; `docs/[.]drafts/**` → literal `[docs]`,
/// boundary `[.]drafts`.
pub(crate) fn include_leads(include: &[impl AsRef<str>]) -> Vec<IncludeLead> {
    include
        .iter()
        .map(|pattern| {
            let pattern = pattern.as_ref();
            let components: Vec<&str> = pattern.split('/').collect();
            let literal: Vec<String> = components
                .iter()
                .take_while(|seg| !seg.contains(['*', '?', '[', '{', '\\']))
                .map(|seg| (*seg).to_string())
                .collect();
            let tail: Vec<Option<GlobMatcher>> = components[literal.len()..]
                .iter()
                .map(|component| Glob::new(component).ok().map(|g| g.compile_matcher()))
                .collect();
            let whole = Glob::new(pattern)
                .expect("scope.include patterns are compiled at load")
                .compile_matcher();
            IncludeLead {
                literal,
                tail,
                whole,
            }
        })
        .collect()
}

fn hidden_path_skipped(rel: &[&str], leads: &[IncludeLead]) -> bool {
    rel.iter().any(|seg| seg.starts_with('.'))
        && !leads.iter().any(|lead| lead.may_hold_hidden(rel))
}

/// Whether any include pattern opts `rel` in past the hidden-path default —
/// the *admission* half, and the exact one.
///
/// Asked of a whole pattern against a whole path, so no component has to be
/// lined up with a segment: a pattern opts a hidden segment in when it stops
/// matching once that segment's leading dot is replaced. That is the same
/// question [`discriminates_on_leading_dot`] asks of one component, put where
/// globset can answer it for any shape — a `**` in the middle included.
///
/// Per pattern, never over the merged set: one include naming a dotted
/// segment opts that path in however many greedy siblings sit beside it, and
/// asking the set would let a sibling `**/*.md` answer for all of them.
///
/// Each hidden segment is asked about on its own, so a path is opted in only
/// when one pattern insists on *every* dot it carries — which is what keeps
/// `.claude/**/*.md` from reaching `.claude/.cache/x.md`.
fn hidden_admitted(leads: &[IncludeLead], rel: &str) -> bool {
    let segments: Vec<&str> = rel.split('/').collect();
    if !segments.iter().any(|s| s.starts_with('.')) {
        return true;
    }
    leads.iter().any(|lead| {
        lead.whole.is_match(rel)
            && segments
                .iter()
                .enumerate()
                .filter(|(_, segment)| segment.starts_with('.'))
                .all(|(index, segment)| {
                    ['\u{1}', '\u{2}'].iter().all(|probe| {
                        let substituted = format!("{probe}{}", &segment[1..]);
                        let mut probed = segments.clone();
                        probed[index] = substituted.as_str();
                        !lead.whole.is_match(probed.join("/"))
                    })
                })
    })
}

struct WalkDirectory {
    path: PathBuf,
    resolved: Option<PathBuf>,
    ancestors: Vec<PathBuf>,
}

fn walk_dir(
    base: &Path,
    root: &Path,
    policy: &WalkPolicy<'_>,
    ignored: &Ignored,
    found: &mut WalkFindings,
) {
    // Iterative DFS over an explicit stack: the scanner follows symlinks on
    // read (filesystem metadata resolves them), so a symlinked directory that
    // points back into the tree — or a pathologically deep one — must not
    // recurse the call stack into an overflow, which aborted `nodex build`
    // with SIGABRT, outside the JSON envelope.
    //
    // A cycle is a directory that is its own ancestor, so that is the test:
    // each entry carries the canonical identities on the path down to it.
    // Two spellings of one directory that are merely siblings are not a
    // cycle, and both are walked — which spelling represents a document is
    // decided by [`documents_by_file`], where the scope globs have been
    // applied and the question can be answered instead of guessed.
    let mut stack = vec![WalkDirectory {
        path: root.to_path_buf(),
        resolved: std::fs::canonicalize(root).ok(),
        ancestors: Vec::new(),
    }];
    // Which directories the walk has reached, by identity rather than by name.
    // Arriving twice is what makes a document's name ambiguous, and the walk is
    // the only place that knows: it already resolves each directory's identity
    // to bound the descent, so recording it answers for the whole scan what no
    // later step could ask without re-resolving every path.
    let mut reached: BTreeSet<PathBuf> = BTreeSet::new();

    while let Some(WalkDirectory {
        path: dir,
        resolved,
        ancestors,
    }) = stack.pop()
    {
        let identity = resolved.as_ref().cloned().unwrap_or_else(|| dir.clone());
        if ancestors.contains(&identity) {
            // The directory is one the descent already passed through, so it
            // holds nothing new. Recorded like every other decline: a proposal
            // below it names documents the graph carries under the ancestor's
            // name, and a seam told only that the path is "outside
            // scope.include" would send the operator looking at globs that are
            // not the cause.
            found.undescended.push(dir.trim_prefix(base).to_path_buf());
            continue;
        }
        if !reached.insert(identity.clone()) {
            found.aliased = true;
        }
        if policy.follow_symlinks {
            found
                .dir_names
                .entry(identity.clone())
                .or_default()
                .push(dir.trim_prefix(base).to_path_buf());
        }
        let descended: Vec<PathBuf> = ancestors
            .iter()
            .cloned()
            .chain(std::iter::once(identity.clone()))
            .collect();

        let entries = match std::fs::read_dir(&dir) {
            Ok(entries) => entries,
            Err(source) => {
                found.unreadable.push((dir, source));
                continue;
            }
        };

        for entry in entries {
            let entry = match entry {
                Ok(entry) => entry,
                Err(source) => {
                    found.unreadable.push((dir.clone(), source));
                    continue;
                }
            };
            let path = dir.join(crate::path_guard::entry_name(&dir, entry.file_name()));

            let rel = path.trim_prefix(base);
            let rel_str = crate::path_guard::forward_string(rel);
            if ignored.holds(&rel_str) {
                continue;
            }
            let segments: Vec<&str> = rel_str.split('/').collect();
            let entry_type = entry.file_type();
            let linked = entry_type.as_ref().is_ok_and(|kind| kind.is_symlink());
            // Unix non-symlink entries inherit their directory's real location.
            // Windows reparse points still require OS resolution.
            let plain = cfg!(unix) && entry_type.is_ok() && !linked;
            let file_type = match entry_type.as_ref() {
                Ok(kind) if plain => Some(*kind),
                _ => std::fs::metadata(&path)
                    .ok()
                    .map(|metadata| metadata.file_type()),
            };
            let resolve = || match resolved.as_ref() {
                Some(parent) if plain => Some(parent.join(entry.file_name())),
                _ => std::fs::canonicalize(&path).ok(),
            };

            if file_type.is_some_and(|file_type| file_type.is_dir()) {
                // `scope.prune_dirs` basenames (node_modules / target / …)
                // are pruned at any depth regardless of include patterns;
                // dot-prefixed trees are also caught by the hidden guard.
                if !policy.walks(&segments) {
                    continue;
                }
                if !policy.could_admit_below(&rel_str, &segments) {
                    found
                        .excluded
                        .extend(policy.excluding_below(&rel_str, &segments));
                    continue;
                }
                let target = resolve();
                if WalkPolicy::escapes(policy.confine.directories, target.as_deref()) {
                    // A whole subtree the ref does not carry. Recorded rather
                    // than merely skipped: nothing below it will ever surface,
                    // so this entry is the only chance to say it was not read.
                    found.escaping.push(rel.to_path_buf());
                    continue;
                }
                if !policy.follow_symlinks && linked {
                    // The project's path space stays a tree: one name per
                    // directory, so every rule that keys on a path has one
                    // path to key on. Recorded because documents below it are
                    // not graphed, and a drop the operator cannot see is the
                    // one thing the scan must never do.
                    found.unfollowed.push(rel.to_path_buf());
                    found.unfollowed_in_scope.push(rel.to_path_buf());
                    found.undescended.push(rel.to_path_buf());
                    continue;
                }
                stack.push(WalkDirectory {
                    path,
                    resolved: target,
                    ancestors: descended.clone(),
                });
            } else if policy.is_output(&identity, path.file_name()) {
                continue;
            } else if file_type.is_some_and(|file_type| file_type.is_file()) {
                let judged = policy.judge(rel);
                if judged.admitted() {
                    let confine = policy.confine.files;
                    if confine.is_some() && WalkPolicy::escapes(confine, resolve().as_deref()) {
                        found.escaping.push(rel.to_path_buf());
                    } else {
                        found.paths.push(rel.to_path_buf());
                        if linked {
                            found.linked.push(rel.to_path_buf());
                        }
                    }
                } else {
                    found.excluded.extend(judged.excluding);
                }
            } else if policy.walks(&segments) {
                // Neither a directory nor a file: an entry whose target is
                // absent. There is nothing to read, so the walk cannot yield
                // it — but a build that omits an in-scope document without
                // saying so is how a baseline loses one whose lock then never
                // fires, with an empty warnings array.
                found.dangling.push(rel.to_path_buf());
                let judged = policy.judge(rel);
                if judged.admitted() {
                    found.dangling_in_scope.push(rel.to_path_buf());
                } else {
                    found.excluded.extend(judged.excluding);
                }
            }
        }
    }
}

/// Every name the scan would produce for a proposed file: one per name the
/// walk reached its directory under, or the authored path alone where the walk
/// did not reach that directory (a document authored into a new one).
///
/// A proposal names a document, and where its directory has several names the
/// document does too. Judging only the name the caller typed lets the proposal
/// be admitted under a name the post-write build then discards for a smaller
/// one, so a write seam blesses a path the graph will not carry.
fn proposal_names(
    root: &Path,
    rel_path: &Path,
    dir_names: &BTreeMap<PathBuf, Vec<PathBuf>>,
) -> Vec<PathBuf> {
    let Some((parent, name)) = rel_path.parent().zip(rel_path.file_name()) else {
        return vec![rel_path.to_path_buf()];
    };
    let Some(identity) = std::fs::canonicalize(root.join(parent)).ok() else {
        return vec![rel_path.to_path_buf()];
    };
    match dir_names.get(&identity) {
        Some(names) => names.iter().map(|dir| dir.join(name)).collect(),
        None => vec![rel_path.to_path_buf()],
    }
}

/// Whether `rel` lies below any directory the walk declined to enter.
fn beneath(undescended: &[PathBuf], rel: &Path) -> bool {
    undescended.iter().any(|dir| rel.starts_with(dir))
}

/// One document per directory entry, at the smallest path the scope admits it
/// under.
///
/// A directory reachable by several spellings puts the entries inside it at
/// several paths, and the globs judge each on its own. Where more than one is
/// admitted the project would hold one file as two documents, so they are
/// collapsed here rather than while descending: only paths the policy has
/// already accepted take part, and the choice among them is by name, which is
/// the same everywhere `read_dir` is not.
///
/// The surviving name is the document's, and an `identity.id_rules` template
/// reading the path (`{parent}`) infers the id from it — so under an aliased
/// directory the ids the other spellings would have produced are ids the
/// project does not have. A reference written to one of those does not resolve,
/// and says so as an unresolved edge; one written to a path does, by whichever
/// name. Each name it drops is returned in
/// `discarded`, paired with the one kept: a path the operator can read that
/// the graph does not carry is the one decline that would otherwise have no
/// record, and a write seam naming a dropped one has to say which to use.
///
/// Keyed on the entry, which is the canonical directory holding it plus the
/// name it is filed under. A document that is a link to another is a second
/// entry, and [`Linked::document`] says whether it is a name of the first.
fn documents_by_file(
    base: &Path,
    admitted: Vec<PathBuf>,
    discarded: &mut Vec<(PathBuf, PathBuf)>,
) -> Vec<PathBuf> {
    let mut by_entry: BTreeMap<PathBuf, Vec<PathBuf>> = BTreeMap::new();
    for rel in admitted {
        by_entry.entry(entry_of(base, &rel)).or_default().push(rel);
    }
    by_entry
        .into_values()
        .map(|mut names| {
            names.sort();
            let kept = names.remove(0);
            discarded.extend(names.into_iter().map(|name| (name, kept.clone())));
            kept
        })
        .collect()
}

/// Whether `overlay` takes away the file the link at `rel` leads to, which
/// leaves it leading nowhere.
fn strands(root: &Path, overlay: &[(PathBuf, Proposed)], rel: &Path) -> bool {
    let leaving = || {
        (overlay.iter())
            .filter(|(_, proposed)| matches!(proposed, Proposed::Absent))
            .map(|(path, _)| path)
    };
    // Asked of every file a document names: what is no link leads to itself.
    if leaving().next().is_none()
        || !(crate::path_guard::is_symlink(&root.join(rel))
            || leaving().any(|path| path.file_name() == rel.file_name()))
    {
        return false;
    }
    file_linked(root, rel).is_some_and(|file| leaving().any(|path| entry_of(root, path) == file))
}

/// Where the file the link at `rel` leads to is, as [`entry_of`] spells an
/// entry.
fn file_linked(root: &Path, rel: &Path) -> Option<PathBuf> {
    let file = std::fs::canonicalize(root.join(rel)).ok()?;
    let (directory, name) = (file.parent()?, file.file_name()?);
    Some(directory.join(crate::path_guard::entry_name(directory, name.to_owned())))
}

/// The project path of the file the link at `rel` leads to. `None` where
/// `rel` is no link, or leads out of the project.
pub fn file_of_link(root: &Path, rel: &Path) -> Option<PathBuf> {
    if !crate::path_guard::is_symlink(&root.join(rel)) {
        return None;
    }
    let file = file_linked(root, rel)?;
    let inside = file.strip_prefix(std::fs::canonicalize(root).ok()?).ok()?;
    Some(inside.to_path_buf())
}

/// Whether what a write changes in the file the link at `rel` leads to is all
/// there is to change for the link: the file is a document the write reads for
/// itself, and from the directory both are in, their links read alike.
pub fn is_written_with_its_file(
    root: &Path,
    rel: &Path,
    is_document: impl Fn(&Path) -> bool,
) -> bool {
    file_of_link(root, rel).is_some_and(|file| file.parent() == rel.parent() && is_document(&file))
}

/// A document that is a link to a file.
struct Linked {
    link: PathBuf,
    /// Where the file really is.
    file: PathBuf,
}

impl Linked {
    fn of(root: &Path, link: &Path) -> Option<Self> {
        Some(Self {
            link: link.to_path_buf(),
            file: file_linked(root, link)?,
        })
    }

    /// The document this one is another name of: the file's own among `paths`,
    /// `AGENTS.md` for the `CLAUDE.md` linked to it, or one of the `links` read
    /// before it where the scope leaves the file out.
    ///
    /// Only where both paths give the text one id and one kind. As two documents
    /// they would claim that id twice, and no edit of the file could part them. A
    /// link whose path says something else, a record collected into the directory
    /// its kind is locked in, is a document of its own.
    fn document(
        &self,
        root: &Path,
        config: &Config,
        overlay: &[(PathBuf, Proposed)],
        paths: &[PathBuf],
        links: &[Linked],
    ) -> Option<PathBuf> {
        let named = |path: &&PathBuf| {
            path.file_name() == self.file.file_name() && entry_of(root, path) == self.file
        };
        let same_file = links.iter().filter(|other| other.file == self.file);
        let document = (paths.iter().find(named)).or(same_file.map(|other| &other.link).next())?;
        let by_entry = overlay_by_entry(root, overlay, config.scope.follow_symlinks);
        let text = match proposed_document_content(root, overlay, by_entry.as_ref(), document) {
            Some(proposed) => proposed.to_string(),
            None => std::fs::read_to_string(&self.file).ok()?,
        };
        let (authored, _) = crate::parser::frontmatter::parse_frontmatter(document, &text).ok()?;
        let completion = crate::parser::Completion::new(config);
        let identity = |path: &Path| completion.identity_at(&authored, path);
        (identity(&self.link) == identity(document)).then(|| document.clone())
    }
}

/// The directory entry `rel` names: the canonical directory holding it plus the
/// name it is filed under. Two spellings of one directory give their entries the
/// same answer; a document that links to another does not, because it is filed
/// under a name of its own.
pub(crate) fn entry_of(base: &Path, rel: &Path) -> PathBuf {
    let full = base.join(rel);
    full.parent()
        .and_then(|dir| std::fs::canonicalize(dir).ok())
        .zip(full.file_name())
        .map_or_else(|| full.clone(), |(dir, name)| dir.join(name))
}

/// Compile a glob of `key` that is matched against paths from the project
/// root. One written from somewhere else, `../src/**`, `./docs/**` or `/docs/**`,
/// is refused: no such path opens that way, so it would load and hold nothing.
pub(crate) fn project_glob(pattern: &str, key: &str) -> Result<Glob> {
    if pattern.starts_with('/') || pattern.split('/').any(|name| matches!(name, "." | "..")) {
        return Err(Error::Config(format!(
            "{key} {pattern:?} can match nothing: a pattern is matched against the path from the \
             project root, which opens with no `/` and holds no `.` or `..`. Write it from the \
             root; what lies outside the project cannot be read"
        )));
    }
    Glob::new(pattern)
        .map_err(|e| Error::Config(format!("{key} {pattern:?} is not a valid glob: {e}")))
}

/// Compile a glob list into one matcher set, labelling errors with the
/// config surface (`key`) the patterns came from. The single compile
/// path shared by the scanner and `Config::validate_scope` — load-time
/// acceptance and scan-time compilation can never drift, and the
/// load-time error names exactly the key the operator must fix.
pub(crate) fn build_globset(patterns: &[impl AsRef<str>], key: &str) -> Result<GlobSet> {
    let mut builder = GlobSetBuilder::new();
    for pattern in patterns {
        builder.add(project_glob(pattern.as_ref(), &format!("{key} pattern"))?);
    }
    builder
        .build()
        .map_err(|e| Error::Config(format!("{key} globset build error: {e}")))
}

/// The exclude patterns that keep out every descendant of a directory they
/// match, compiled to match the directory itself.
#[derive(Default)]
struct SubtreeExcludes {
    globs: GlobSet,
    /// The position, among the exclude patterns, each of `globs` came from.
    patterns: Vec<usize>,
}

/// A valid glob followed by `/**` excludes every descendant of each path
/// that glob matches only when compilation preserves that concatenation.
/// Recursive wildcards can change meaning when compiled in isolation, so
/// verify the factorisation against globset's whole-pattern regex.
fn build_subtree_excludes(patterns: &[String]) -> Result<SubtreeExcludes> {
    let mut builder = GlobSetBuilder::new();
    let mut owners = Vec::new();
    let universal = Glob::new("**").expect("valid recursive glob");
    for (index, pattern) in patterns.iter().enumerate() {
        if let Some(prefix) = pattern.strip_suffix("/**")
            && let Ok(glob) = Glob::new(prefix)
        {
            let whole =
                Glob::new(pattern).expect("scope.exclude patterns are compiled before pruning");
            if whole.regex() == universal.regex() {
                builder.add(whole);
                owners.push(index);
            } else if glob
                .regex()
                .strip_suffix('$')
                .is_some_and(|prefix| whole.regex() == format!("{prefix}/.*$"))
            {
                builder.add(glob);
                owners.push(index);
            }
        }
    }
    Ok(SubtreeExcludes {
        globs: builder.build().map_err(|e| {
            Error::Config(format!("scope.exclude subtree globset build error: {e}"))
        })?,
        patterns: owners,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use tempfile::TempDir;

    /// The hidden-path opt-in is decided by what the pattern *requires*, and
    /// globset is what says so.
    ///
    /// Every spelling below names the same literal segment; only one of them
    /// spells it in plain text. Reading the pattern's text instead of asking
    /// the matcher admitted the first and silently excluded the rest, so an
    /// include globset matches would scan zero documents. The cases are
    /// paired with the shape each is meant to be distinguished from, because
    /// the mistake in the other direction — admitting a wildcard as an
    /// opt-in — would undo the default the guard exists to keep.
    ///
    /// Asked of the whole pattern, so a component the lead cannot line up
    /// with a segment (`**` in the middle) is answered like any other.
    #[test]
    fn the_hidden_opt_in_asks_globset_what_the_pattern_requires() {
        for (pattern, path, admitted) in [
            // Spellings of the literal `.dotted`, all equivalent to globset.
            (".dotted/**/*.md", ".dotted/doc.md", true),
            ("[.]dotted/**/*.md", ".dotted/doc.md", true),
            ("{.dotted,.d*}/**/*.md", ".dotted/doc.md", true),
            // Requiring a dot without naming the segment.
            (".*/**/*.md", ".dotted/doc.md", true),
            (".do*/**/*.md", ".dotted/doc.md", true),
            // Past anything a lead could line up: the alignment cases.
            ("foo/**/.hidden/**/*.md", "foo/a/b/.hidden/doc.md", true),
            ("**/.obsidian/**/*.md", "x/y/.obsidian/doc.md", true),
            ("*/.dotted/**/*.md", "a/.dotted/doc.md", true),
            // Matching the segment without requiring its dot — the default
            // the guard keeps.
            ("**/*.md", ".dotted/doc.md", false),
            ("docs/**/*.md", "docs/a/.hidden/doc.md", false),
            ("?dotted/**/*.md", ".dotted/doc.md", false),
            ("*dotted/**/*.md", ".dotted/doc.md", false),
            ("{.dotted,*}/**/*.md", ".dotted/doc.md", false),
            ("[!x]dotted/**/*.md", ".dotted/doc.md", false),
            // Every hidden segment must be required, not just one.
            (".a/**/*.md", ".a/.b/doc.md", false),
            (".a/.b/**/*.md", ".a/.b/doc.md", true),
        ] {
            let set = build_globset(&[pattern.to_string()], "scope.include").unwrap();
            assert!(
                set.is_match(path),
                "the fixture must be a pattern globset matches: {pattern:?} / {path:?}"
            );
            let leads = include_leads(&[pattern.to_string()]);
            assert_eq!(hidden_admitted(&leads, path), admitted, "{pattern:?}");
            // And a greedy sibling never answers for it: the opt-in is per
            // pattern, so adding one changes nothing about this verdict.
            let with_sibling = include_leads(&[pattern.to_string(), "**/*.md".to_string()]);
            assert_eq!(
                hidden_admitted(&with_sibling, path),
                admitted,
                "{pattern:?}"
            );
        }
    }

    /// The walk may never stop short of a document admission would take.
    ///
    /// The two halves answer the same question about different things — a
    /// directory the walk has, a document admission has — and they are allowed
    /// to differ in exactly one direction: the walk may go somewhere no
    /// document is admitted (a wasted descent), and may not skip somewhere one
    /// is (a corpus silently missing part of itself, with `check` green over
    /// what it never read). Every ancestor of every admitted path is asked,
    /// because one denial anywhere on the way down is enough to lose it.
    ///
    /// This is the property the split exists under, so it is asserted rather
    /// than reasoned about: the boundary-position case (`**/.obsidian/**/*.md`
    /// with the vault at the root) passed every example test while breaking it.
    #[test]
    fn the_walk_never_stops_short_of_what_admission_would_take() {
        for pattern in [
            "**/.obsidian/**/*.md",
            "**/*.hidden/**/*.md",
            "*/*.d/**/*.md",
            "docs/**/*.vault/**/*.md",
            "docs/**/.obsidian/**/*.md",
            "foo/**/.hidden/**/*.md",
            "*/.dotted/**/*.md",
            ".claude/**/*.md",
            "[.]dotted/**/*.md",
            ".*/**/*.md",
            "{.dotted,.d*}/**/*.md",
            "docs/**/*.md",
            "**/*.md",
            ".a/.b/**/*.md",
        ] {
            let leads = include_leads(&[pattern.to_string()]);
            for path in [
                ".obsidian/doc.md",
                "x/y/.obsidian/doc.md",
                "x/.hidden/doc.md",
                "a/.d/x.md",
                "docs/a/.vault/n.md",
                "docs/.obsidian/doc.md",
                "foo/a/b/.hidden/doc.md",
                "a/.dotted/doc.md",
                ".claude/doc.md",
                ".claude/deep/doc.md",
                ".dotted/doc.md",
                "docs/a/.hidden/doc.md",
                "docs/a/doc.md",
                ".a/.b/doc.md",
                "sub/.claude/doc.md",
            ] {
                // Only the paths this pattern genuinely admits: the walk owes
                // nothing to a document no include matches.
                if !leads[0].whole.is_match(path) || !hidden_admitted(&leads, path) {
                    continue;
                }
                let segments: Vec<&str> = path.split('/').collect();
                for depth in 1..segments.len() {
                    assert!(
                        leads[0].could_reach(&segments[..depth]),
                        "{pattern:?} admits {path:?} but cannot reach {:?}",
                        &segments[..depth]
                    );
                    assert!(
                        leads[0].may_hold_hidden(&segments[..depth]),
                        "{pattern:?} admits {path:?} but the walk stops at {:?}",
                        &segments[..depth]
                    );
                }
            }
        }
    }

    /// The walk has a directory, not a document, so it reads the pattern
    /// positionally and answers "unknown" past its lead — where unknown means
    /// descend, because answering "no" there is what emptied a corpus the
    /// include matched. Admission is exact regardless, so a permissive
    /// descent costs a walk and admits nothing.
    #[test]
    fn the_walk_descends_where_the_lead_cannot_answer() {
        let lead = |pattern: &str| include_leads(&[pattern.to_string()]).pop().unwrap();
        // Known "no" inside the lead still prunes: this is what keeps a
        // greedy include out of every dotted tree.
        assert!(!lead("**/*.md").may_hold_hidden(&[".dotted"]));
        assert!(!lead("docs/**/*.md").may_hold_hidden(&[".git"]));
        // Known "yes".
        assert!(lead("[.]dotted/**/*.md").may_hold_hidden(&[".dotted"]));
        // Past the lead the walk asks whether *any* component could
        // discriminate on this segment's dot — of globset, for the segment in
        // hand, so a wildcard-leading component that still insists on the dot
        // is not read the other way.
        assert!(lead("foo/**/.hidden/**/*.md").may_hold_hidden(&["foo", "a", "b", ".hidden"]));
        assert!(lead("**/.obsidian/**/*.md").may_hold_hidden(&[".obsidian"]));
        assert!(lead("docs/**/.obsidian/**/*.md").may_hold_hidden(&["docs", ".obsidian"]));
        assert!(lead("**/*.hidden/**/*.md").may_hold_hidden(&["x", ".hidden"]));
        // And a pattern no component of which can discriminate still prunes,
        // wherever the hidden segment sits.
        assert!(!lead("docs/**/*.md").may_hold_hidden(&["docs", "a", ".hidden"]));
        assert!(!lead("**/*.md").may_hold_hidden(&[".dotted"]));
        // And a directory no include can reach is still never entered.
        assert!(!lead("docs/**/*.md").may_hold_hidden(&["notes", ".hidden"]));
    }

    /// The literal run is what every path a pattern matches must spell, so a
    /// component that could be anything else must end it. globset decides
    /// what "anything else" means, and this is the property that keeps the
    /// text rule honest: for every component the run accepts, the compiled
    /// component matches its own text and nothing containing a separator.
    ///
    /// The precondition is the config's own — `Config::validate_scope`
    /// compiles every include pattern, so a pattern that is not a valid glob
    /// never reaches a scan. Asserted here rather than assumed, since the run
    /// splits on `/` and a component can only be read back if the whole
    /// pattern parsed.
    #[test]
    fn every_literal_component_is_exactly_one_segment_wide() {
        for pattern in [
            "docs/**/*.md",
            "a-b/c.d/**",
            "x]y/target/**/*.md",
            r"a\-b/target/**",
            "{a,b}/x.md",
            "[.]d/x.md",
            ".claude/routines/*.md",
            "plain.md",
            "x!y/x^y/x,y/x+y/x(y)/é/**",
            // One fixture per construct the stop set excludes, so the run's
            // text rule is exercised against each rather than against the
            // patterns someone happened to list.
            "a?b/x.md",
            "a*b/x.md",
            "a[bc]d/x.md",
            "a{b,c}d/x.md",
            r"a\bc/x.md",
        ] {
            assert!(
                build_globset(&[pattern.to_string()], "scope.include").is_ok(),
                "the fixture must be a pattern a project could configure: {pattern:?}"
            );
            for component in include_leads(&[pattern.to_string()])[0].literal_segments() {
                let matcher = Glob::new(component)
                    .expect("a component of a valid pattern is a valid glob")
                    .compile_matcher();
                assert!(matcher.is_match(component), "{pattern:?} / {component:?}");
                for probe in ["a/b", "/", ".a/b", "x/y", "zzz"] {
                    assert!(!matcher.is_match(probe), "{pattern:?} / {component:?}");
                }
            }
        }
        // And the precondition is real: a component carrying an unopened
        // alternate is not a glob at all, so the config is refused at load and
        // the run is never asked about it.
        assert!(build_globset(&["x}y/target/**".to_string()], "scope.include").is_err());
    }

    #[test]
    fn scan_includes_matching_files() {
        let dir = TempDir::new().unwrap();
        let docs = dir.path().join("docs");
        fs::create_dir_all(&docs).unwrap();
        fs::write(docs.join("guide.md"), "# Guide").unwrap();
        fs::write(docs.join("notes.txt"), "notes").unwrap();
        fs::write(dir.path().join("README.md"), "# Root").unwrap();

        let mut config = Config::default();
        config.scope.include = vec!["**/*.md".into()];

        let paths = scan_scope(dir.path(), &config).unwrap().paths;
        assert_eq!(paths.len(), 2);
        assert!(paths.iter().any(|p| p.ends_with("guide.md")));
        assert!(paths.iter().any(|p| p.ends_with("README.md")));
    }

    #[test]
    fn subtree_exclusions_require_a_complete_prefix_and_recursive_suffix() {
        for (pattern, directory, excluded) in [
            ("_*/**", "_pages", true),
            ("_*/**", "docs/_pages", false),
            ("**/_*/**", "docs/_pages", true),
            ("docs/private", "docs/private", false),
            ("docs/private/*.md", "docs/private", false),
            ("docs/private/**/draft.md", "docs/private", false),
            ("docs/private/**", "docs/private", true),
            ("docs/private/**", "docs/private-copy", false),
            ("{docs,notes}/private/**", "notes/private", true),
            ("[ab]rchive/**", "archive", true),
            ("cache[*]/**", "cache*", true),
            ("[a/]/**", "a", true),
            ("{docs/private,notes}/**", "docs/private", true),
            (r"literal\/**", "literal", false),
            ("{docs/private/**,notes/**}", "docs/private", false),
            ("**/**", "anywhere", true),
            ("**//**", "a", false),
            ("**/**//**", "a", false),
        ] {
            let subtrees = build_subtree_excludes(&[pattern.into()]).unwrap();
            assert_eq!(subtrees.globs.is_match(directory), excluded, "{pattern:?}");
            if excluded {
                let files = Glob::new(pattern).unwrap().compile_matcher();
                for suffix in ["a.md", "a/b.md", ".hidden/a.txt", "한글/문서.md"] {
                    assert!(
                        files.is_match(format!("{directory}/{suffix}")),
                        "{pattern:?}"
                    );
                }
            }
        }
    }

    #[test]
    fn directory_pruning_bounds_the_walk_without_changing_documents() {
        let dir = TempDir::new().unwrap();
        for sub in ["docs/kept", "docs/private", "other", "_pages"] {
            fs::create_dir_all(dir.path().join(sub)).unwrap();
            fs::write(dir.path().join(sub).join("a.md"), "# A").unwrap();
            for index in 0..8 {
                fs::create_dir(dir.path().join(sub).join(index.to_string())).unwrap();
            }
        }
        let include = build_globset(&["docs/**/*.md"], "scope.include").unwrap();
        let exclude = build_globset(&["docs/private/**"], "scope.exclude").unwrap();
        let excluded_subtrees = build_subtree_excludes(&["docs/private/**".into()]).unwrap();
        let empty = SubtreeExcludes::default();
        let mut paths = Vec::new();
        for (patterns, subtrees, expected) in [
            (vec!["**"], &empty, 38),
            (vec!["docs/**/*.md"], &excluded_subtrees, 11),
        ] {
            let leads = include_leads(&patterns);
            let policy = WalkPolicy {
                include: &include,
                exclude: &exclude,
                excluded_subtrees: subtrees,
                leads: &leads,
                prune_dirs: &[],
                follow_symlinks: true,
                confine: Confinement::default(),
                output: None,
            };
            let mut found = WalkFindings::default();
            walk_dir(
                dir.path(),
                dir.path(),
                &policy,
                &Ignored::default(),
                &mut found,
            );
            assert_eq!(found.dir_names.len(), expected);
            paths.push(found.paths);
        }
        assert_eq!(paths[0], paths[1]);
        assert_eq!(paths[1], vec![PathBuf::from("docs/kept/a.md")]);
    }

    #[test]
    #[cfg(unix)]
    fn unreachable_subtrees_are_not_descended() {
        let dir = TempDir::new().unwrap();
        fs::write(dir.path().join("_root.md"), "# Root").unwrap();
        for sub in [
            "docs/kept",
            "docs/private/deep",
            "other/deep",
            "_pages/deep",
        ] {
            fs::create_dir_all(dir.path().join(sub)).unwrap();
            std::os::unix::fs::symlink("absent", dir.path().join(sub).join("gone.md")).unwrap();
            fs::write(dir.path().join(sub).join("a.md"), "# A").unwrap();
        }
        let mut config = Config::default();
        config.scope.include = vec!["docs/**/*.md".into()];
        config.scope.exclude = vec!["docs/private/**".into()];
        let scan = scan_scope(dir.path(), &config).unwrap();
        assert_eq!(scan.paths, vec![PathBuf::from("docs/kept/a.md")]);
        assert_eq!(scan.dangling, vec![PathBuf::from("docs/kept/gone.md")]);

        config.scope.include = vec!["**/*.md".into()];
        config.scope.exclude = vec!["_*/**".into()];
        let scan = scan_scope(dir.path(), &config).unwrap();
        assert_eq!(scan.paths.len(), 4);
        assert_eq!(scan.dangling.len(), 3);
        assert!(!scan.dangling.iter().any(|path| path.starts_with("_pages")));

        config.scope.exclude = vec!["**//**".into()];
        let scan = scan_scope(dir.path(), &config).unwrap();
        assert_eq!(scan.paths.len(), 5);
        assert_eq!(scan.dangling.len(), 4);
    }

    #[test]
    #[cfg(unix)]
    fn a_ref_scan_reads_current_entry_types_through_a_linked_project_root() {
        use std::os::unix::fs::symlink;
        let checkout = TempDir::new().unwrap();
        let outside = TempDir::new().unwrap();
        let project = checkout.path().join("project");
        let nested = project.join("docs/nested");
        fs::create_dir_all(&nested).unwrap();
        fs::write(nested.join("a.md"), "# A").unwrap();
        fs::write(outside.path().join("b.md"), "# B").unwrap();
        let view = outside.path().join("view");
        symlink(&project, &view).unwrap();
        symlink("missing", project.join("docs/gone.md")).unwrap();
        let mut config = Config::default();
        config.scope.include = vec!["docs/**/*.md".into()];
        config.scope.follow_symlinks = true;
        let scan = || scan_ref(&view, checkout.path(), &config).unwrap();

        let original = scan();
        assert_eq!(original.paths, vec![PathBuf::from("docs/nested/a.md")]);
        assert_eq!(original.dangling, vec![PathBuf::from("docs/gone.md")]);
        assert!(original.escaping.is_empty());

        fs::remove_file(nested.join("a.md")).unwrap();
        symlink(outside.path().join("b.md"), nested.join("a.md")).unwrap();
        let linked_file = scan();
        assert!(linked_file.paths.is_empty());
        assert_eq!(linked_file.escaping, original.paths);
        assert_eq!(linked_file.dangling, original.dangling);

        fs::remove_file(nested.join("a.md")).unwrap();
        fs::write(nested.join("a.md"), "# Restored").unwrap();
        let saved = checkout.path().join("saved");
        fs::rename(&nested, &saved).unwrap();
        symlink(outside.path(), &nested).unwrap();
        let linked_directory = scan();
        assert!(linked_directory.paths.is_empty());
        assert_eq!(
            linked_directory.escaping,
            vec![PathBuf::from("docs/nested")]
        );
        assert_eq!(linked_directory.dangling, original.dangling);

        fs::remove_file(&nested).unwrap();
        fs::rename(&saved, &nested).unwrap();
        let restored = scan();
        assert_eq!(restored.paths, original.paths);
        assert!(restored.escaping.is_empty());
        assert_eq!(restored.dangling, original.dangling);
    }

    /// A reached entry of unknown type is recorded under the type-independent
    /// policy. Excluding a directory's own spelling does not exclude its
    /// descendants, so it cannot suppress missing-target accounting.
    #[test]
    #[cfg(unix)]
    fn a_dangling_entry_is_recorded_wherever_the_walk_would_have_gone() {
        let dir = TempDir::new().unwrap();
        let root = dir.path();
        for sub in ["docs", "docs/shared", "node_modules/pkg"] {
            fs::create_dir_all(root.join(sub)).unwrap();
        }
        for at in [
            "docs/gone.md",
            "docs/shared/gone.md",
            "node_modules/pkg/gone.md",
        ] {
            std::os::unix::fs::symlink("nowhere", root.join(at)).unwrap();
        }
        // A sibling under the excluded directory spelling proves the walk
        // still admits documents from there.
        fs::write(root.join("docs/shared/real.md"), "# real").unwrap();

        let mut config = Config::default();
        config.scope.include = vec!["docs/**/*.md".into()];
        config.scope.exclude = vec!["docs/shared".into()];

        let scan = scan_scope(root, &config).unwrap();
        assert!(
            scan.paths.iter().any(|p| p.ends_with("shared/real.md")),
            "the exclude names the directory, not its children: {:?}",
            scan.paths
        );
        assert_eq!(
            scan.dangling,
            vec![
                PathBuf::from("docs/gone.md"),
                PathBuf::from("docs/shared/gone.md")
            ],
            "a pruned tree has lost nothing; everywhere else the walk reaches has"
        );
    }

    /// Which spelling of an aliased directory represents its documents is a
    /// scope question, so it is answered after the globs and not while
    /// descending: an alias the project excludes cannot take the documents its
    /// real directory admits.
    #[test]
    #[cfg(unix)]
    fn an_excluded_alias_does_not_take_the_documents_it_shadows() {
        let dir = TempDir::new().unwrap();
        let root = dir.path();
        fs::create_dir_all(root.join("docs/real")).unwrap();
        fs::write(root.join("docs/real/a.md"), "# A").unwrap();
        std::os::unix::fs::symlink("real", root.join("docs/alias")).unwrap();

        let mut config = Config::default();
        config.scope.follow_symlinks = true;
        config.scope.include = vec!["docs/**/*.md".into()];
        config.scope.exclude = vec!["docs/alias/**".into()];
        assert_eq!(
            scan_scope(root, &config).unwrap().paths,
            vec![PathBuf::from("docs/real/a.md")]
        );

        // With both spellings admitted the file is still one document, and
        // which name it wears is decided by the name rather than by whatever
        // order the filesystem returned its entries in.
        config.scope.exclude.clear();
        let mut seen = Vec::new();
        for _ in 0..3 {
            seen.push(scan_scope(root, &config).unwrap().paths);
        }
        assert_eq!(seen[0], seen[1]);
        assert_eq!(seen[1], seen[2]);
        assert_eq!(seen[0], vec![PathBuf::from("docs/alias/a.md")]);
    }

    /// A directory reached through a symlink is not descended unless the
    /// project asks, which is what keeps the path space a tree: one name per
    /// directory, so every rule that keys on a path has one path to key on.
    #[test]
    #[cfg(unix)]
    fn only_a_link_hiding_a_document_bounds_the_corpus() {
        // The accounting names every reachable link the walk declined. What a validation
        // run says out loud is the part that bounds the *documents*: a link no
        // include pattern can reach below holds nothing the scan would have
        // admitted, and nodex's own output directory holds none under any
        // configuration — announcing either is a warning no configuration can
        // clear. One whose documents are graphed where they stand hides none.
        let dir = TempDir::new().unwrap();
        let root = dir.path();
        fs::create_dir_all(root.join("docs")).unwrap();
        fs::create_dir_all(root.join("real")).unwrap();
        fs::create_dir_all(root.join("_index")).unwrap();
        fs::write(root.join("docs/own.md"), "# Own").unwrap();
        fs::write(root.join("real/r.md"), "# R").unwrap();
        std::os::unix::fs::symlink("../real", root.join("docs/reachable")).unwrap();
        std::os::unix::fs::symlink("real", root.join("elsewhere")).unwrap();
        std::os::unix::fs::symlink("_index", root.join("mirror")).unwrap();

        let mut config = Config::default();
        config.scope.include = vec!["docs/**/*.md".into()];
        let scan = scan_scope(root, &config).unwrap();

        assert_eq!(
            scan.unfollowed,
            vec![PathBuf::from("docs/reachable")],
            "unreachable subtrees do not bound the corpus"
        );
        assert_eq!(
            scan.unfollowed_in_scope,
            vec![PathBuf::from("docs/reachable")],
            "only the one an include pattern could reach below"
        );

        // A pattern reaching the document where it stands leaves the links to
        // it nothing to hide, until one of its own is excluded there.
        config.scope.include = vec!["**/*.md".into()];
        let greedy = scan_scope(root, &config).unwrap();
        assert!(greedy.unfollowed_in_scope.is_empty());
        config.scope.exclude = vec!["real/**".into()];
        let excluded = scan_scope(root, &config).unwrap();
        assert_eq!(
            excluded.unfollowed_in_scope,
            vec![PathBuf::from("docs/reachable"), PathBuf::from("elsewhere")]
        );
    }

    /// The boundary is reported, because documents below it are not graphed.
    #[test]
    #[cfg(unix)]
    fn a_directory_link_is_not_descended_unless_the_project_asks() {
        let dir = TempDir::new().unwrap();
        let root = dir.path();
        fs::create_dir_all(root.join("vendor/docs")).unwrap();
        fs::create_dir_all(root.join("docs")).unwrap();
        fs::write(root.join("docs/own.md"), "# Own").unwrap();
        fs::write(root.join("vendor/docs/v.md"), "# V").unwrap();
        std::os::unix::fs::symlink("../vendor/docs", root.join("docs/vendored")).unwrap();

        let mut config = Config::default();
        config.scope.include = vec!["docs/**/*.md".into()];

        let scan = scan_scope(root, &config).unwrap();
        assert_eq!(scan.paths, vec![PathBuf::from("docs/own.md")]);
        assert_eq!(
            scan.unfollowed,
            vec![PathBuf::from("docs/vendored")],
            "the boundary is named, not passed over in silence"
        );

        config.scope.follow_symlinks = true;
        let followed = scan_scope(root, &config).unwrap();
        assert_eq!(
            followed.paths,
            vec![
                PathBuf::from("docs/own.md"),
                PathBuf::from("docs/vendored/v.md")
            ]
        );
        assert!(followed.unfollowed.is_empty());
    }

    /// A document that is a link to another is one of its own by the id and the
    /// kind its path gives it, and a name of the other where the paths give both
    /// the same. Where a proposal takes the file away the link leads nowhere.
    #[test]
    #[cfg(unix)]
    fn a_link_to_a_document_is_a_name_of_it_where_both_paths_say_the_same() {
        let dir = TempDir::new().unwrap();
        let root = dir.path();
        fs::create_dir_all(root.join("z")).unwrap();
        fs::write(root.join("z/y.md"), "# Y").unwrap();
        fs::write(root.join("note.txt"), "---\nid: note\n---\n").unwrap();
        for (target, link) in [
            ("z/y.md", "x.md"),
            ("note.txt", "n1.md"),
            ("note.txt", "n2.md"),
        ] {
            std::os::unix::fs::symlink(target, root.join(link)).unwrap();
        }

        let mut config = Config::default();
        config.scope.include = vec!["**/*.md".into()];
        let found = |config: &Config, overlay: &[(PathBuf, Proposed)]| {
            let scan = scan_scope_with_overlay(root, config, overlay).unwrap();
            (scan.paths, scan.aliases, scan.dangling_in_scope)
        };
        let [link, file, note, other] = ["x.md", "z/y.md", "n1.md", "n2.md"].map(PathBuf::from);
        let of_the_note = (other, note.clone());
        let apart = (
            vec![note.clone(), link.clone(), file.clone()],
            vec![of_the_note.clone()],
            vec![],
        );
        assert_eq!(found(&config, &[]), apart, "ids come from the paths");
        assert_eq!(
            found(&config, &[(file.clone(), Proposed::Absent)]),
            (
                vec![note.clone()],
                vec![of_the_note.clone()],
                vec![link.clone()]
            )
        );

        fs::write(root.join("z/y.md"), "---\nid: y\n---\n").unwrap();
        assert_eq!(
            found(&config, &[]),
            (
                vec![note, file.clone()],
                vec![of_the_note, (link, file)],
                vec![]
            )
        );
        config.identity.kind_rules = vec![crate::config::KindRule {
            glob: "z/**".into(),
            kind: "other".into(),
            may_be_empty: false,
        }];
        assert_eq!(found(&config, &[]), apart, "the paths give two kinds");
    }

    /// A directory that is its own ancestor is a cycle and is not descended.
    /// Two spellings that are merely siblings are not, and both are walked.
    #[test]
    #[cfg(unix)]
    fn a_directory_link_pointing_upwards_terminates() {
        let dir = TempDir::new().unwrap();
        let root = dir.path();
        fs::create_dir_all(root.join("docs")).unwrap();
        fs::write(root.join("docs/d.md"), "# D").unwrap();
        std::os::unix::fs::symlink("..", root.join("docs/up")).unwrap();

        let mut config = Config::default();
        config.scope.follow_symlinks = true;
        config.scope.include = vec!["**/*.md".into()];
        assert_eq!(
            scan_scope(root, &config).unwrap().paths,
            vec![PathBuf::from("docs/d.md")]
        );
    }

    #[test]
    fn default_prune_dirs_skips_dependency_trees() {
        let dir = TempDir::new().unwrap();
        let nm = dir.path().join("node_modules/pkg");
        fs::create_dir_all(&nm).unwrap();
        fs::write(nm.join("readme.md"), "# dep").unwrap();
        fs::write(dir.path().join("real.md"), "# real").unwrap();

        // Default config prunes node_modules.
        let paths = scan_scope(dir.path(), &Config::default()).unwrap().paths;
        assert!(paths.iter().any(|p| p.ends_with("real.md")));
        assert!(
            !paths
                .iter()
                .any(|p| p.to_string_lossy().contains("node_modules")),
            "node_modules pruned by default: {paths:?}"
        );
    }

    #[test]
    fn prune_dirs_override_admits_a_formerly_pruned_dir() {
        // A project that vaults docs under a directory named like a build
        // tree opts it back in by dropping it from scope.prune_dirs — the
        // prune list is config, not a hardcoded fact.
        let dir = TempDir::new().unwrap();
        let t = dir.path().join("target/docs");
        fs::create_dir_all(&t).unwrap();
        fs::write(t.join("spec.md"), "# spec").unwrap();

        let mut config = Config::default();
        config.scope.prune_dirs = vec!["node_modules".to_string(), ".git".to_string()];
        let paths = scan_scope(dir.path(), &config).unwrap().paths;
        assert!(
            paths.iter().any(|p| p.ends_with("spec.md")),
            "target/ is scannable when not in prune_dirs: {paths:?}"
        );
    }

    #[cfg(unix)]
    #[test]
    fn scan_does_not_overflow_on_a_symlink_cycle() {
        // A symlinked directory pointing back into the tree must not loop
        // the scanner into a stack overflow (the recursive walk aborted
        // `nodex build` with SIGABRT). A descent stops at a directory whose
        // identity it already passed through, so the re-entry ends the branch:
        // the real file is found and the cycle adds no unbounded phantom paths.
        let dir = TempDir::new().unwrap();
        let docs = dir.path().join("docs");
        fs::create_dir_all(&docs).unwrap();
        fs::write(docs.join("a.md"), "# A").unwrap();
        // docs/loop -> project root, i.e. docs/loop/docs/loop/… forever.
        std::os::unix::fs::symlink(dir.path(), docs.join("loop")).unwrap();

        let mut config = Config::default();
        config.scope.include = vec!["**/*.md".into()];

        // Completes (no SIGABRT / hang); the real doc is found and the
        // cycle yields no unbounded multiplication of paths.
        let paths = scan_scope(dir.path(), &config).unwrap().paths;
        assert!(
            paths.iter().any(|p| p.ends_with("a.md")),
            "real file must be found: {paths:?}"
        );
        assert!(paths.len() < 5, "cycle must not multiply paths: {paths:?}");
    }

    #[test]
    fn greedy_include_skips_hidden_paths() {
        // A wildcard include that does not name a dotted segment leaves
        // hidden entries skipped — the ripgrep / fd / git convention.
        let dir = TempDir::new().unwrap();
        let docs = dir.path().join("docs");
        fs::create_dir_all(&docs).unwrap();
        fs::create_dir_all(dir.path().join(".archive")).unwrap();
        fs::write(docs.join("guide.md"), "# Guide").unwrap();
        fs::write(docs.join(".draft.md"), "# Draft").unwrap();
        fs::write(dir.path().join(".archive/old.md"), "# Old").unwrap();

        let mut config = Config::default();
        config.scope.include = vec!["**/*.md".into()];

        let paths = scan_scope(dir.path(), &config).unwrap().paths;
        let names: Vec<String> = paths.iter().map(|p| p.display().to_string()).collect();
        assert!(
            names.iter().any(|n| n.ends_with("guide.md")),
            "regular doc must be scanned: {names:?}"
        );
        assert!(
            !names.iter().any(|n| n.contains(".draft")),
            "hidden file must be skipped under a greedy include: {names:?}"
        );
        assert!(
            !names.iter().any(|n| n.contains(".archive")),
            "hidden directory must be skipped under a greedy include: {names:?}"
        );
    }

    #[test]
    fn include_naming_dotted_segment_admits_hidden_path() {
        // An include pattern that literally names a dotted segment opts
        // exactly that hidden path in — no separate flag. Non-content
        // directories (`.git`, `.venv`, `node_modules`) stay pruned even
        // if a sibling pattern would otherwise reach them.
        let dir = TempDir::new().unwrap();
        fs::create_dir_all(dir.path().join(".claude/skills")).unwrap();
        fs::create_dir_all(dir.path().join("node_modules/pkg")).unwrap();
        fs::create_dir_all(dir.path().join(".git/refs")).unwrap();
        fs::create_dir_all(dir.path().join(".venv/lib")).unwrap();
        fs::write(dir.path().join(".claude/skills/x.md"), "# x").unwrap();
        fs::write(dir.path().join("node_modules/pkg/readme.md"), "# r").unwrap();
        fs::write(dir.path().join(".git/readme.md"), "# git").unwrap();
        fs::write(dir.path().join(".venv/lib/notes.md"), "# venv").unwrap();
        fs::write(dir.path().join("doc.md"), "# doc").unwrap();

        let mut config = Config::default();
        config.scope.include = vec![".claude/**/*.md".into(), "**/*.md".into()];
        let paths = scan_scope(dir.path(), &config).unwrap().paths;
        let names: Vec<String> = paths.iter().map(|p| p.display().to_string()).collect();
        assert!(names.iter().any(|n| n.contains(".claude")), "{names:?}");
        assert!(names.iter().any(|n| n.ends_with("doc.md")), "{names:?}");
        for noise in ["node_modules", ".git", ".venv"] {
            assert!(
                !names.iter().any(|n| n.contains(noise)),
                "non-content dir {noise:?} stays excluded: {names:?}"
            );
        }
    }

    #[test]
    fn dotted_include_is_position_anchored_not_basename() {
        // `.claude/**/*.md` opts in the ROOT `.claude`, not a `.claude`
        // nested anywhere. A vendored `sub/.claude/` must stay hidden
        // even though a sibling greedy `**/*.md` would otherwise match
        // its files once the directory is descended.
        let dir = TempDir::new().unwrap();
        fs::create_dir_all(dir.path().join(".claude")).unwrap();
        fs::create_dir_all(dir.path().join("sub/.claude")).unwrap();
        fs::write(dir.path().join(".claude/root.md"), "# root").unwrap();
        fs::write(dir.path().join("sub/.claude/nested.md"), "# nested").unwrap();
        fs::write(dir.path().join("sub/plain.md"), "# plain").unwrap();

        let mut config = Config::default();
        config.scope.include = vec![".claude/**/*.md".into(), "**/*.md".into()];
        let paths = scan_scope(dir.path(), &config).unwrap().paths;
        let names: Vec<String> = paths.iter().map(|p| p.display().to_string()).collect();
        assert!(
            names
                .iter()
                .any(|n| n.contains(".claude") && n.contains("root")),
            "root .claude must be admitted: {names:?}"
        );
        assert!(
            names.iter().any(|n| n.ends_with("plain.md")),
            "non-hidden sibling must be admitted: {names:?}"
        );
        assert!(
            !names.iter().any(|n| n.contains("nested")),
            "nested sub/.claude must NOT be admitted by the root-anchored pattern: {names:?}"
        );
    }

    #[test]
    fn scan_excludes_patterns() {
        let dir = TempDir::new().unwrap();
        let docs = dir.path().join("docs");
        let index = docs.join("_index");
        fs::create_dir_all(&index).unwrap();
        fs::write(docs.join("guide.md"), "# Guide").unwrap();
        fs::write(index.join("generated.md"), "gen").unwrap();

        let mut config = Config::default();
        config.scope.include = vec!["**/*.md".into()];
        config.scope.exclude = vec!["docs/_index/**".into()];

        let paths = scan_scope(dir.path(), &config).unwrap().paths;
        assert_eq!(paths.len(), 1);
        assert!(paths[0].ends_with("guide.md"));
    }
}
