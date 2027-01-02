//! Checking the project's git history out to read it. `diff` and `impact`
//! read both refs; `check` (under `--since` or `rules.immutable_baseline`),
//! `query issues` and every document-writing command (`write_baseline`) read
//! the baseline; and the commits the step rules judge are read here too.
//!
//! Every tree is written into a [`Checkout`] and graphed through
//! an invocation-local build session, which persists no ref cache and keeps
//! its scan to the checkout. The operator's work tree is never
//! touched. A checkout carries the whole repository, so what is graphed is
//! the project's own location inside it, which is the checkout root only
//! when the project *is* the repository top level. This module owns the
//! checkouts only; the repository binding they are written from lives in
//! `nodex_core::git`, and the `rules.immutable_baseline` resolution behind
//! [`baseline_diff`] lives in `nodex_core::BaselineProbe`, shared with the
//! write seams it locks.

use anyhow::{Context, Result};
use nodex_core::builder::scanner::ProjectFiles;
use nodex_core::builder::{BuildOutcome, RefRead};
use nodex_core::rules::external::PriorDocuments;
use nodex_core::{
    Ancestry, BaselineProbe, Before, Comparison, GraphedBaseline, Lines, MergeBase, Position,
    Positions, RefState, Repository, Step, Warning, WarningCode,
};
use std::cell::RefCell;
use std::collections::{BTreeSet, HashMap};
use std::fs::{File, TryLockError};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;

use nodex_core::error::Error as CoreError;

/// The repository the project at `root` is tracked in. Surfaces
/// `GIT_ERROR` when git is unavailable or the project is not in a work
/// tree — the JSON envelope therefore distinguishes "operator is in the
/// wrong place" from a generic runtime failure (and from a `nodex.toml`
/// validation problem, which uses `CONFIG_ERROR`).
pub fn ensure_repository(root: &Path, who: &str) -> Result<Repository> {
    match Repository::discover(root) {
        Ok(Some(repository)) => Ok(repository),
        Ok(None) => Err(CoreError::Git {
            context: format!("{who} requires a git work tree at the project root"),
            stderr: format!("no git work tree was found for {}", root.display()),
        }
        .into()),
        Err(e) => Err(CoreError::Git {
            context: format!("{who} could not resolve the repository for the project"),
            stderr: e.to_string(),
        }
        .into()),
    }
}

/// The project a read judges against its history: the graph built of it,
/// and where on disk the files that graph was built from are — the working
/// tree, or the checkout of the index `check --staged` holds.
#[derive(Clone, Copy)]
pub struct Current<'a> {
    pub graph: &'a nodex_core::Graph,
    pub files: &'a Path,
}

/// Build the graph at `at` (content only — the config of the project
/// being judged stays the single lens) in a [`Checkout`] and diff it
/// against the already-built `current` graph: the seam behind `check
/// --since`. [`baseline_diff`] resolves `rules.immutable_baseline` for a
/// plain `check` and `query issues`, and both read the ref through one
/// implementation, so their violation sets can never diverge.
///
/// `repository` decides what git measures and where the project sits
/// inside a checkout. Returns [`BaselineResolution::Inert`] — never
/// `NotApplicable` — when the ref does not carry the project at all, which
/// is an ordinary state for a subdirectory project introduced after the
/// ref.
pub fn diff_against_ref(
    repository: &Repository,
    git_ref: &str,
    at: &ResolvedRef,
    config: &nodex_core::Config,
    current: Current<'_>,
    steps: Steps<'_>,
) -> Result<Prior> {
    prior(
        repository,
        git_ref,
        at,
        config,
        current,
        steps,
        ReadFor::Change,
    )
}

/// The baseline at `at`, the commit read for `git_ref`, and the history
/// `steps` reaches, read through one checkout where the ref carries the
/// project.
fn prior(
    repository: &Repository,
    git_ref: &str,
    at: &ResolvedRef,
    config: &nodex_core::Config,
    current: Current<'_>,
    steps: Steps<'_>,
    read_for: ReadFor,
) -> Result<Prior> {
    let since = match steps {
        Steps::None | Steps::Uncommitted => None,
        Steps::Range(source) => Some(source),
    };
    let (baseline, ancestry) = match baseline_graph(
        current.files,
        repository,
        at,
        config,
        steps,
        Judged::Graph(current.graph),
        read_for,
    )? {
        BaselineSnapshot::Absent { warning } => (
            BaselineResolution::Inert { warning },
            if matches!(steps, Steps::None) {
                None
            } else {
                history(repository, config, since)?
            },
        ),
        BaselineSnapshot::Graphed(baseline) => (
            BaselineResolution::Resolved(Box::new(BaselineDiff {
                comparison: Comparison::new(
                    &baseline.graph,
                    current.graph,
                    Arc::new(baseline.documents),
                )
                .with_commit(git_ref, at.object()),
                warnings: baseline.warnings,
            })),
            baseline.ancestry,
        ),
    };
    Ok(Prior {
        baseline,
        unread: ancestry
            .as_ref()
            .map(|ancestry| ancestry.warnings().to_vec())
            .unwrap_or_default(),
        steps: ancestry.map(|ancestry| ancestry.through(current.graph)),
    })
}

/// What a read judges against: the baseline the locks read, and the history
/// the rules that judge steps read, which is git's and not the baseline's.
pub struct Prior {
    pub baseline: BaselineResolution,
    /// Every step ending at the graph judged, where a registered rule judges
    /// steps and the project is in a git work tree.
    pub steps: Option<Vec<Step>>,
    /// What reading that history could not read — a commit whose tree the
    /// build refuses. The records its step carried are counted rather than
    /// judged, and a count alone does not say why.
    pub unread: Vec<Warning>,
}

/// What a ref turned out to hold for the project.
pub enum BaselineSnapshot {
    /// The ref does not carry the project. Carries the advisory naming which
    /// condition it was, constructed where the ref state is known.
    Absent { warning: Warning },
    /// The project as that ref holds it, plus the build's own warnings.
    /// Boxed so the enum's footprint is not dominated by the graph-sized
    /// variant the absent state never carries — the same reason
    /// [`BaselineResolution`] boxes its diff.
    Graphed(Box<GraphedBaseline>),
}

/// How much history a read takes along, for the rules that judge it a step
/// at a time. Read only where a registered rule does
/// (`Config::judges_steps`).
#[derive(Debug, Clone, Copy)]
pub enum Steps<'a> {
    /// Only materialise the comparison snapshot.
    None,
    /// What the uncommitted change is made on, and nothing earlier: what a
    /// plain `check`, `query issues` and every write seam judge. A step
    /// finding is about a commit, so re-judging every commit since a
    /// configured baseline on each run would keep a finding nothing short of
    /// rewriting history clears.
    Uncommitted,
    /// Every commit the heads reach and the ref does not, as well — what
    /// `check --since <ref>` asks about, named by the
    /// [`ResolvedRef::object`] the ref resolved to.
    Range(&'a str),
}

/// What a ref is graphed to answer for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReadFor {
    /// The rules that judge a record against its past, each of which reads
    /// the record alone.
    Locks,
    /// A report of what changed since. It answers for who points at a
    /// document too, so what cites one is read, and it cannot answer for what
    /// a changed `nodex.toml` did itself, which is said.
    Change,
}

/// The project a baseline is read against, which decides what an id several
/// of the baseline's documents claim stands for ([`RefRead::PriorOf`]).
#[derive(Clone, Copy)]
pub enum Judged<'a> {
    /// The project's graph, built before its baseline is read.
    Graph(&'a nodex_core::Graph),
    /// The working tree, not graphed yet: a write seam takes its baseline
    /// before it builds anything, so it reads the baseline as
    /// [`RefRead::Prior`] and graphs the working tree only when the baseline
    /// holds a duplicate id.
    WorkingTree,
}

/// The project graphed at `git_ref`, plus everything about that build a
/// caller must surface. `None` when the ref does not carry the project at
/// all — an ordinary state for a subdirectory project introduced after the
/// ref, which the caller reports as an advisory or a refusal depending on
/// whether the ref was configured or named.
///
/// The one definition of "the baseline" for both planes: the read side diffs
/// this graph, and a write seam's [`nodex_core::BaselineProbe`] judges its
/// locks against it. Neither can hold a different baseline than the other,
/// because there is only this one to hold.
///
/// The config of the project being judged stays the single lens — a diff is
/// a question asked from the newer contract, and the ref supplies content
/// only. `files` is where that project is on disk, and `judged` what an id
/// several of the ref's documents claim is read against.
pub fn baseline_graph(
    files: &Path,
    repository: &Repository,
    at: &ResolvedRef,
    config: &nodex_core::Config,
    steps: Steps<'_>,
    judged: Judged<'_>,
    read_for: ReadFor,
) -> Result<BaselineSnapshot> {
    let git_ref = &at.name;
    let tree = match at.recorded(repository)? {
        Recorded::Tree(tree) => tree,
        Recorded::Absent(detail) => {
            return Ok(BaselineSnapshot::Absent {
                warning: Warning::new(
                    WarningCode::BaselineInert,
                    format!("baseline {git_ref}: {detail} — diff-aware rules are inert this run"),
                ),
            });
        }
    };
    let checkout = Checkout::acquire(repository)?;
    let working_tree;
    let mut before_result = match judged {
        Judged::Graph(graph) => checkout.graph(&tree, config, RefRead::PriorOf(graph))?,
        Judged::WorkingTree => match checkout.graph(&tree, config, RefRead::Prior) {
            Err(e)
                if matches!(
                    e.downcast_ref::<CoreError>(),
                    Some(CoreError::DuplicateId { .. })
                ) =>
            {
                working_tree = nodex_core::builder::build_with_overlay(files, config, &[])?;
                checkout.graph_held(config, RefRead::PriorOf(&working_tree.graph))?
            }
            read => read?,
        },
    };
    let held = repository.locate(checkout.dir());
    let mut reconfigured = None;
    if read_for == ReadFor::Change {
        // What the citing files of the ref's day leave unsaid is no gap in an
        // answer about today's.
        let warnings = before_result.warnings.clone();
        before_result = before_result.with_citations(&held, checkout.dir(), config)?;
        before_result.warnings = warnings;
        if nodex_core::Config::declared(&held) != nodex_core::Config::declared(files) {
            reconfigured = Some(Warning::new(
                WarningCode::ConfigChanged,
                format!(
                    "{} changed since {git_ref}, and both were read under it as it is now, so what \
                     that change did, such as removing a lock, is not in this answer",
                    nodex_core::CONFIG_FILE
                ),
            ));
        }
    }
    // An entry the walk classified by type and could place in neither class —
    // a socket, a symlink resolving to nothing, a boundary it declined to
    // cross — may never have been a document at all, and an advisory about it
    // would assert one existed. The project being judged is asked, at or
    // under the path because such a channel can name a directory the walk
    // reaches documents through, and a document standing there is what
    // establishes there was one to guard.
    let current: Vec<String> = nodex_core::builder::scanner::scan_scope(files, config)?
        .paths
        .iter()
        .map(|p| nodex_core::path_guard::forward_string(p))
        .collect();
    let holds_a_document = |path: &str| {
        current
            .iter()
            .any(|doc| doc == path || doc.starts_with(&format!("{path}/")))
    };
    // Surface the baseline build's own advisories, ref-tagged, and beside them
    // every path the ref held that this build could not read. Those are what
    // the baseline is missing through no decision of the project's: the
    // document vanishes from the before graph, so it reads as added and the
    // diff-aware rules have nothing to judge it against.
    let warnings: Vec<Warning> = before_result
        .warnings
        .into_iter()
        .map(|w| Warning::new(w.code, format!("baseline {git_ref}: {}", w.message)))
        .chain(before_result.graph.parse_failures().iter().map(|f| {
            Warning::new(
                WarningCode::BaselineInert,
                format!(
                    "baseline {git_ref}: {} — the document has no baseline node, so diff-aware \
                     rules are inert for it",
                    f.message
                ),
            )
        }))
        // A claimant the baseline does not graph has no baseline node, so what
        // the project now holds at its path reads as authored since; where no
        // claimant is graphed, so does the record the project holds under that
        // id elsewhere. A claimant whose path the project no longer holds
        // leaves nothing to judge, and nothing to name.
        .chain(before_result.duplicate_ids.iter().filter_map(|duplicate| {
            let inert: Vec<&str> = duplicate
                .paths
                .iter()
                .map(String::as_str)
                .filter(|path| Some(*path) != duplicate.graphed.as_deref())
                .filter(|path| holds_a_document(path))
                .collect();
            let message = match &duplicate.graphed {
                None => format!(
                    "baseline {git_ref}: {duplicate} under this config, and the project holds \
                     that id elsewhere with other bytes — no baseline node stands for the record, \
                     so diff-aware rules are inert for it and for what stands at those paths, and \
                     `--since` reads a reference into those paths as no change"
                ),
                Some(_) if inert.is_empty() => return None,
                Some(graphed) => format!(
                    "baseline {git_ref}: {duplicate} under this config, read as the one at \
                     {graphed} — {} has no baseline node, so diff-aware rules are inert for \
                     what the project holds there",
                    inert.join(", ")
                ),
            };
            Some(Warning::new(WarningCode::BaselineInert, message))
        }))
        .chain(
            before_result
                .dangling_paths
                .iter()
                .filter(|path| holds_a_document(path))
                .map(|path| {
                    Warning::new(
                        WarningCode::BaselineInert,
                        format!(
                            "baseline {git_ref}: {path} holds no readable document there (a \
                             symlink whose target the ref does not carry, or an entry that is \
                             not a file) — the document has no baseline node, so diff-aware \
                             rules are inert for it"
                        ),
                    )
                }),
        )
        .chain(before_result.escaping_paths.iter().filter(|path| holds_a_document(path)).map(|path| {
            Warning::new(
                WarningCode::BaselineInert,
                format!(
                    "baseline {git_ref}: {path} resolves outside the checkout, so the ref does \
                     not record what it holds — it was not read, and diff-aware rules are \
                     inert for it"
                ),
            )
        }))
        .chain(before_result.unfollowed_paths.iter().filter(|path| holds_a_document(path)).map(|path| {
            Warning::new(
                WarningCode::BaselineInert,
                format!(
                    "baseline {git_ref}: {path} is a directory symlink there and \
                     scope.follow_symlinks is off, so nothing below it was read — the document \
                     has no baseline node, so diff-aware rules are inert for it"
                ),
            )
        }))
        .chain(reconfigured)
        .collect();
    let documents = PriorDocuments::read(
        config,
        &before_result.graph,
        ProjectFiles::working_tree(&held),
    )?;
    let ancestry = match config.judges_steps() && !matches!(steps, Steps::None) {
        true => {
            let mut snapshots = Snapshots::new(repository, config, Some(checkout));
            // A baseline read against the project is not the tree a step
            // reads: history graphs a tree with a duplicate id itself, and
            // refuses it (`Snapshots::readable`).
            if before_result.duplicate_ids.is_empty() {
                snapshots.graphed.insert(
                    tree,
                    Arc::new(snapshots.documents.snapshot(&before_result.graph)),
                );
            }
            Some(snapshots.ancestry(match steps {
                Steps::None | Steps::Uncommitted => None,
                Steps::Range(source) => Some(source),
            })?)
        }
        false => None,
    };
    Ok(BaselineSnapshot::Graphed(Box::new(GraphedBaseline {
        graph: before_result.graph,
        documents,
        ancestry,
        warnings,
    })))
}

/// Where each record stood at every step from the heads back to `since` —
/// only the heads when `since` is `None` — read by checking each commit out
/// in turn in one [`Checkout`] and graphing it under the working tree's
/// config. Used without an applicable baseline; diff-aware locks cannot run.
pub fn history(
    repository: &Repository,
    config: &nodex_core::Config,
    since: Option<&str>,
) -> Result<Option<Ancestry>> {
    if !needs_unbound_history(config) {
        return Ok(None);
    }
    Ok(Some(
        Snapshots::new(repository, config, None).ancestry(since)?,
    ))
}

/// [`history`] for the uncommitted change alone, for a project whose
/// repository nothing has bound yet. `None` outside a git work tree, where
/// there is no commit to step from — the rules say so as they skip.
pub fn uncommitted_history(root: &Path, config: &nodex_core::Config) -> Result<Option<Ancestry>> {
    if !needs_unbound_history(config) {
        return Ok(None);
    }
    match Repository::discover(root) {
        Ok(Some(repository)) => history(&repository, config, None),
        Ok(None) => Ok(None),
        Err(e) => Err(CoreError::Git {
            context: "the repository whose history step rules judge could not be resolved"
                .to_string(),
            stderr: e.to_string(),
        }
        .into()),
    }
}

fn needs_unbound_history(config: &nodex_core::Config) -> bool {
    nodex_core::rules::registered_rules(config)
        .iter()
        .any(|rule| rule.judges_steps(config) && !rule.diff_aware())
}

/// Whether any record stands differently on one of these snapshots than on
/// another.
fn disagree(carried: &[Arc<Positions>]) -> bool {
    let ids: BTreeSet<&str> = carried
        .iter()
        .flat_map(|line| line.iter())
        .map(|(id, _)| id)
        .collect();
    ids.into_iter().any(|id| {
        carried
            .windows(2)
            .any(|pair| pair[0].at(id) != pair[1].at(id) || !pair[0].same_document(&pair[1], id))
    })
}

/// The positions graphed so far on one walk: by the tree each commit records,
/// so a commit whose tree another already graphed — the baseline itself when
/// it is `HEAD`, a merge that took one side whole — costs nothing more; and by
/// commit once what its unreadable documents held is read back in, which
/// depends on the history behind it and not only on its tree.
struct Snapshots<'a> {
    repository: &'a Repository,
    config: &'a nodex_core::Config,
    /// Taken at the first commit that carries the project, and moved from
    /// commit to commit after that.
    checkout: Option<Checkout>,
    trees: HashMap<String, String>,
    graphed: HashMap<String, Arc<Positions>>,
    recovered: HashMap<String, Arc<Positions>>,
    /// What each path stands for at each commit the recovery walk reached.
    /// A document broken once and left alone is unreadable at every commit
    /// after it, and each of them stands on the same line behind the break —
    /// so answered per asking the walk costs the square of the commits it
    /// crosses, and answered per commit it costs the commits.
    stands: HashMap<(String, String), Held>,
    /// The paths whose earlier state this clone cut off, reported once each:
    /// the walk meets the same cut again from every commit standing on it.
    cut: BTreeSet<String>,
    /// The commits whose trees this walk could not graph.
    unread: Vec<Warning>,
    documents: nodex_core::ancestry::DocumentPool,
}

/// What a path stands for at one commit, once the walk has answered it.
#[derive(Clone)]
struct Held {
    records: Vec<(String, Position)>,
    documents: Vec<Arc<nodex_core::Node>>,
    /// Whether that is the whole of what stood there, or a line ended at a
    /// shallow clone's cut before reaching a commit that could read the path.
    known: bool,
}

/// One step of the recovery walk: a commit to answer for, and the join that
/// answers for the commit its lines were reached from.
enum Visit {
    Ask(String),
    Join(String, Vec<String>, bool),
}

impl<'a> Snapshots<'a> {
    fn new(
        repository: &'a Repository,
        config: &'a nodex_core::Config,
        checkout: Option<Checkout>,
    ) -> Self {
        Self {
            repository,
            config,
            checkout,
            trees: HashMap::new(),
            graphed: HashMap::new(),
            recovered: HashMap::new(),
            stands: HashMap::new(),
            cut: BTreeSet::new(),
            unread: Vec::new(),
            documents: nodex_core::ancestry::DocumentPool::default(),
        }
    }

    fn ancestry(&mut self, since: Option<&str>) -> Result<Ancestry> {
        let unreadable = |e: std::io::Error| CoreError::Git {
            context: "the history step rules judge could not be read".to_string(),
            stderr: e.to_string(),
        };
        let heads = self.repository.heads().map_err(unreadable)?;
        let range = match since {
            Some(since) => self.repository.range(since, &heads).map_err(unreadable)?,
            None => nodex_core::git::Range::default(),
        };
        self.trees.extend(
            range
                .added
                .iter()
                .chain(&range.boundary)
                .map(|commit| (commit.id.clone(), commit.tree.clone())),
        );
        let mut committed = Vec::with_capacity(range.added.len());
        for commit in &range.added {
            let parents: Vec<Arc<Positions>> = commit
                .parents
                .iter()
                .map(|parent| self.at(parent))
                .collect::<Result<_>>()?;
            committed.push(Step {
                commit: Some(commit.id.clone()),
                lines: self.agreed(&parents, &commit.parents)?,
                parents,
                child: self.at(&commit.id)?,
            });
        }
        let carried: Vec<Arc<Positions>> = heads
            .iter()
            .map(|head| self.at(head))
            .collect::<Result<_>>()?;
        let head_lines = self.agreed(&carried, &heads)?;
        let ignored = self.repository.ignored().map_err(unreadable)?;
        Ok(Ancestry::new(
            committed,
            carried,
            head_lines,
            ignored,
            std::mem::take(&mut self.unread),
        ))
    }

    /// What the lines behind a step last agreed on, read only where they were
    /// several and disagree about a record: what every line carries alike a
    /// base can only confirm, and reading it would cost a snapshot to learn
    /// nothing.
    fn agreed(&mut self, carried: &[Arc<Positions>], commits: &[String]) -> Result<Lines> {
        if carried.len() < 2 || !disagree(carried) {
            return Ok(Lines::Agreeing);
        }
        let agreed = self
            .repository
            .merge_base(commits)
            .map_err(|e| CoreError::Git {
                context: format!(
                    "where the lines behind {commits:?} last agreed could not be read"
                ),
                stderr: e.to_string(),
            })?;
        let bases = match agreed {
            Before::Cut => {
                let lines: Vec<&str> = commits
                    .iter()
                    .map(|commit| commit.get(..12).unwrap_or(commit))
                    .collect();
                self.unread.push(Warning {
                    code: WarningCode::HistoryUnread,
                    details: None,
                    message: format!(
                        "this shallow clone holds no commit behind both {}, so the records \
                         they disagree about are counted rather than judged: fetch the \
                         history behind them to find out whether they share one, since a \
                         clone this shallow reads a place they agreed beyond its cut exactly \
                         as it reads lines that never met",
                        lines.join(" and ")
                    ),
                });
                return Ok(Lines::Cut);
            }
            Before::Commits(bases) => bases,
        };
        if bases.is_empty() {
            return Ok(Lines::Unrelated);
        }
        Ok(Lines::Agreed(
            bases
                .iter()
                .map(|base| self.at(base))
                .collect::<Result<_>>()?,
        ))
    }

    /// Where each record stood at `commit`, a document it could not parse
    /// holding the record it held before the change that broke it — and where
    /// a shallow clone cuts that off, standing for a record this walk cannot
    /// name.
    fn at(&mut self, commit: &str) -> Result<Arc<Positions>> {
        if let Some(positions) = self.recovered.get(commit) {
            return Ok(Arc::clone(positions));
        }
        let graphed = self.graphed_at(commit)?;
        let unreadable: Vec<String> = graphed.unreadable().map(str::to_string).collect();
        let positions = match unreadable.is_empty() {
            true => graphed,
            false => {
                let mut records = Vec::new();
                let mut documents = Vec::new();
                let mut unknown = BTreeSet::new();
                for path in &unreadable {
                    let stood = self.stands_for(commit, path)?;
                    records.extend(stood.records);
                    documents.extend(stood.documents);
                    if !stood.known {
                        unknown.insert(path.clone());
                    }
                }
                Arc::new(
                    graphed
                        .recovering(records, unknown)
                        .recovering_documents(documents),
                )
            }
        };
        self.recovered
            .insert(commit.to_string(), Arc::clone(&positions));
        Ok(positions)
    }

    /// What `path` stands for at `commit`: what its own snapshot reads there,
    /// and where it cannot read it, what it stood for on every line behind the
    /// change that broke it. Every line is followed, because a merge's parents
    /// may each hold a record there.
    ///
    /// [`Held::known`] is false where a line ends at a shallow clone's cut
    /// instead of at a commit that could read the path: the record that stood
    /// there is beyond what this clone holds, and the records the other lines
    /// gave are still theirs.
    ///
    /// Walked with its own stack rather than by recursion — a line of history
    /// is as deep as the project is old — and every commit it reaches is
    /// answered once, its answer standing for every later commit that stands
    /// on it.
    fn stands_for(&mut self, commit: &str, path: &str) -> Result<Held> {
        let key = |at: &str| (path.to_string(), at.to_string());
        let mut walk = vec![Visit::Ask(commit.to_string())];
        while let Some(visit) = walk.pop() {
            match visit {
                Visit::Ask(at) => {
                    if self.stands.contains_key(&key(&at)) {
                        continue;
                    }
                    let graphed = self.graphed_at(&at)?;
                    if !graphed.unreadable().any(|unread| unread == path) {
                        let held = Held {
                            documents: graphed
                                .documents()
                                .filter(|n| nodex_core::path_guard::forward_string(&n.path) == path)
                                .cloned()
                                .collect(),
                            records: graphed
                                .at_path(path)
                                .map(|(id, position)| (id.to_string(), position.clone()))
                                .collect(),
                            // A tree the build refused holds no document at
                            // this path the way a commit that never had one
                            // does, and the two are not the same answer: it
                            // holds records this walk cannot name.
                            known: graphed.readable(),
                        };
                        self.stands.insert(key(&at), held);
                        continue;
                    }
                    let mut known = true;
                    let earlier = self.before_change(&at, path, &mut known)?;
                    walk.push(Visit::Join(at, earlier.clone(), known));
                    walk.extend(earlier.into_iter().map(Visit::Ask));
                }
                Visit::Join(at, earlier, known) => {
                    let mut held = Held {
                        records: Vec::new(),
                        documents: Vec::new(),
                        known,
                    };
                    for line in earlier {
                        let stood = &self.stands[&key(&line)];
                        held.known &= stood.known;
                        held.records.extend(stood.records.iter().cloned());
                        held.documents.extend(stood.documents.iter().cloned());
                    }
                    held.records.sort();
                    held.records.dedup();
                    self.stands.insert(key(&at), held);
                }
            }
        }
        Ok(self.stands[&key(commit)].clone())
    }

    /// The commits to read `path` from, one change back from `commit`. A cut
    /// clears `known` rather than ending the walk: the other lines still have
    /// answers to give, and the run says which path it could not read back,
    /// because the count it leaves behind does not say why.
    fn before_change(&mut self, commit: &str, path: &str, known: &mut bool) -> Result<Vec<String>> {
        let before = self
            .repository
            .before_change(commit, Path::new(path))
            .map_err(|e| CoreError::Git {
                context: format!(
                    "what {path} held before commit {commit} broke it could not be read"
                ),
                stderr: e.to_string(),
            })?;
        Ok(match before {
            Before::Commits(earlier) => earlier,
            Before::Cut => {
                *known = false;
                if self.cut.insert(path.to_string()) {
                    self.unread.push(Warning {
                        code: WarningCode::HistoryUnread,
                        details: None,
                        message: format!(
                            "what {path} held before the change that broke it lies beyond this \
                             shallow clone's cut, so the records it may have stood for are \
                             counted rather than judged: fetch the history behind it to judge \
                             them"
                        ),
                    });
                }
                Vec::new()
            }
        })
    }

    /// The project as `commit`'s tree holds it, graphed once per tree.
    fn graphed_at(&mut self, commit: &str) -> Result<Arc<Positions>> {
        let tree = match self.trees.get(commit) {
            Some(tree) => tree.clone(),
            None => self.repository.tree(commit).map_err(|e| CoreError::Git {
                context: format!("the tree commit {commit} records could not be read"),
                stderr: e.to_string(),
            })?,
        };
        if let Some(positions) = self.graphed.get(&tree) {
            return Ok(Arc::clone(positions));
        }
        let built = self.graph_commit(commit, &tree);
        let outcome = self.readable(commit, built)?;
        let positions = Arc::new(match outcome {
            Read::Graphed(Some(outcome)) => self.documents.snapshot(&outcome.graph),
            Read::Graphed(None) => Positions::empty(),
            Read::Refused => Positions::unread(),
        });
        self.graphed.insert(tree, Arc::clone(&positions));
        Ok(positions)
    }

    /// The project as `commit` records it at `tree`, or `None` where the
    /// commit carries no project.
    fn graph_commit(&mut self, commit: &str, tree: &str) -> Result<Option<BuildOutcome>> {
        let carries = self
            .repository
            .carries_project(tree)
            .map_err(|e| CoreError::Git {
                context: format!("commit {commit} could not be checked out"),
                stderr: e.to_string(),
            })?;
        if !carries {
            return Ok(None);
        }
        let checkout = match self.checkout.take() {
            Some(checkout) => checkout,
            None => Checkout::acquire(self.repository)?,
        };
        self.checkout
            .insert(checkout)
            .graph(tree, self.config, RefRead::Project)
            .with_context(|| format!("graphing the project at commit {commit}"))
            .map(Some)
    }

    /// What a commit's build says about its tree. A build that refuses the
    /// tree is this walk's to carry rather than the run's to die of: nothing
    /// short of rewriting that commit could make it readable, so the records
    /// around it are counted rather than judged and the envelope says which
    /// commit went unread. A failure that is not the build's verdict on the
    /// tree — git itself, the filesystem — still ends the run.
    fn readable(&mut self, commit: &str, built: Result<Option<BuildOutcome>>) -> Result<Read> {
        match built {
            Ok(outcome) => Ok(Read::Graphed(outcome.map(Box::new))),
            Err(e) => match e
                .downcast_ref::<CoreError>()
                .filter(|e| refuses_the_tree(e))
            {
                // The verdict itself, not the context the build wrapped it
                // in: that context names the commit this message already
                // names, and the operator's question is what the tree does
                // that this config refuses.
                Some(refusal) => {
                    self.unread.push(Warning {
                        code: WarningCode::HistoryUnread,
                        details: None,
                        message: format!(
                            "commit {short} could not be graphed under this project's config, so \
                             the records its step carried are counted rather than judged: \
                             {refusal}",
                            short = commit.get(..12).unwrap_or(commit)
                        ),
                    });
                    Ok(Read::Refused)
                }
                None => Err(e),
            },
        }
    }
}

/// What one commit's build produced. Boxed so the enum's footprint is not
/// dominated by the graph-sized variant, the same reason
/// [`BaselineSnapshot`] boxes its own.
enum Read {
    /// The project as that commit holds it, or `None` where it holds none.
    Graphed(Option<Box<BuildOutcome>>),
    /// The build refused the tree.
    Refused,
}

/// Whether an error is the build's verdict on a tree rather than a failure of
/// the machinery that read it — the first is a fact about that commit and
/// stays true however often it is read.
fn refuses_the_tree(error: &CoreError) -> bool {
    matches!(
        error,
        CoreError::DuplicateId { .. }
            | CoreError::Parse { .. }
            | CoreError::Config(_)
            | CoreError::Cycle { .. }
    )
}

/// A diff against a git ref plus the ref build's own warnings — a parse
/// failure at the baseline silently disables the diff-aware rules for
/// that document, so the warning must reach the envelope, not be dropped.
pub struct BaselineDiff {
    pub comparison: Comparison,
    pub warnings: Vec<Warning>,
}

/// A resolved `rules.immutable_baseline` — what a default `check` and
/// `query issues` run under. The three states are typed so neither
/// consumer can drop the inert advisory: a configured baseline that
/// cannot engage is a warning the operator must see, never a silent
/// `None`.
pub enum BaselineResolution {
    /// No baseline applies: none configured, or no immutability rules
    /// for it to feed. Nothing to surface.
    NotApplicable,
    /// A baseline is configured and immutability rules exist, but it
    /// cannot be read — the project is not a git work tree, or the ref
    /// does not carry the project. The diff-aware rules are inert this
    /// run; carries the advisory.
    Inert { warning: Warning },
    /// The baseline diff plus the ref build's own warnings. Boxed so
    /// the enum's footprint is not dominated by the `GraphDiff`-sized
    /// variant the other two states never carry.
    Resolved(Box<BaselineDiff>),
}

/// The findings the project carried at `at`, judged under `config` by every
/// registered rule over what git had recorded by that commit: what `check
/// --since <ref> --introduced` does not report again.
///
/// The ref is judged in the frame the checked project is. Where that one is
/// judged against a baseline (`baselined`), the ref is judged against itself,
/// as a check of that commit with nothing uncommitted is: what a lock arms
/// there holds, so a citation it protects is read as protected, and the lock
/// finds no drift. With no steps either, every lock and step finding the
/// checked project carries stays reported, and so does every finding about
/// the clone rather than a commit's project, which the ref's judgment in the
/// same clone meets too. A ref that does not carry the project carried
/// nothing.
pub fn violations_at(
    repository: &Repository,
    at: &ResolvedRef,
    config: &nodex_core::Config,
    baselined: bool,
    work_tree: &Path,
    current: &nodex_core::Graph,
    today: jiff::civil::Date,
) -> Result<Vec<nodex_core::Violation>> {
    let tree = match at.recorded(repository)? {
        Recorded::Tree(tree) => tree,
        Recorded::Absent(_) => return Ok(Vec::new()),
    };
    let history = nodex_core::ProjectHistory::at(config, work_tree, at.object())?;
    let checkout = Checkout::acquire(repository)?;
    let files = repository.locate(checkout.dir());
    let outcome = checkout
        .graph(&tree, config, RefRead::PriorOf(current))
        .and_then(|outcome| Ok(outcome.with_citations(&files, checkout.dir(), config)?))
        .with_context(|| format!("the project at {} could not be graphed", at.name))?;
    let read = ProjectFiles::working_tree(&files).checked_out_from(work_tree);
    let unchanged = baselined
        .then(|| {
            let documents = PriorDocuments::read(config, &outcome.graph, read)?;
            Ok::<_, CoreError>(Comparison::new(
                &outcome.graph,
                &outcome.graph,
                Arc::new(documents),
            ))
        })
        .transpose()?;
    let report = nodex_core::rules::check(
        &outcome.graph,
        config,
        read,
        &history,
        unchanged.as_ref().map_or(
            nodex_core::rules::Since::None,
            nodex_core::rules::Since::Baseline,
        ),
        None,
        today,
    )
    .with_context(|| format!("the project at {} could not be judged", at.name))?;
    Ok(report
        .violations
        .into_iter()
        .filter(|violation| !violation.details.about_the_clone())
        .collect())
}

/// Resolve `rules.immutable_baseline` and take the snapshot the write seams
/// judge against — the one place a mutating command obtains a probe, so
/// every one of them locks against the same baseline `check` reports on.
///
/// Checks a tree out where a baseline is bound, or where a registered rule
/// judges steps and so reads `HEAD` whatever the baseline; a project with
/// neither spawns nothing and snapshots nothing.
pub fn write_baseline(root: &Path, config: &nodex_core::Config) -> Result<BaselineProbe> {
    let binding = nodex_core::BaselineBinding::resolve(root, config)?;
    Ok(binding.snapshot(
        |repository, git_ref| {
            match ResolvedRef::resolve(repository, git_ref).and_then(|at| {
                baseline_graph(
                    root,
                    repository,
                    &at,
                    config,
                    Steps::Uncommitted,
                    Judged::WorkingTree,
                    ReadFor::Locks,
                )
            }) {
                Ok(BaselineSnapshot::Graphed(baseline)) => Ok(*baseline),
                // The binding is only bound for a ref that carries the project,
                // so reading it cannot find otherwise. Say so rather than
                // assume it: a lock that cannot be evaluated refuses the write.
                Ok(BaselineSnapshot::Absent { warning }) => Err(CoreError::Git {
                    context: format!("{git_ref:?} carries the project but was read without it"),
                    stderr: warning.message,
                }),
                Err(e) => Err(typed(e, || {
                    format!("the baseline at {git_ref:?} could not be graphed")
                })),
            }
        },
        || {
            uncommitted_history(root, config).map_err(|e| {
                typed(e, || {
                    "the history step rules judge could not be graphed".to_string()
                })
            })
        },
    )?)
}

/// The core error behind a failed read of a ref. Graphing a ref runs the
/// same build `check` runs, so it fails the same typed ways; keep that cause,
/// because the two planes must name one condition with one code, and only a
/// failure with no typed cause is genuinely a git failure.
fn typed(error: anyhow::Error, context: impl FnOnce() -> String) -> CoreError {
    error
        .downcast::<CoreError>()
        .unwrap_or_else(|untyped| CoreError::Git {
            context: context(),
            stderr: untyped.to_string(),
        })
}

/// Resolve the configured `rules.immutable_baseline` into the diff a
/// default `check` runs under. The single resolution seam for `check`
/// (without `--since`) and `query issues`, so the two commands can
/// never disagree about the immutability violations — nor about the
/// advisory when the baseline is inert: activation and wording come from
/// `nodex_core::BaselineProbe`, the same resolution the write seams lock
/// against. `root` is the project's working tree, which binds the
/// repository; `current` is what is judged.
pub fn baseline_diff(
    root: &Path,
    config: &nodex_core::Config,
    current: Current<'_>,
    steps: Steps<'_>,
) -> Result<Prior> {
    // A baseline whose ref cannot be read refuses the run outright, the
    // same way every write seam does: a `check` that went green here would
    // be reporting on rules that can never fire.
    let binding = nodex_core::BaselineBinding::resolve(root, config)?;
    match binding.bound() {
        Some((repository, git_ref, commit)) => prior(
            repository,
            git_ref,
            &ResolvedRef::resolve(repository, commit)?,
            config,
            current,
            steps,
            ReadFor::Locks,
        ),
        None => {
            let ancestry = match steps {
                Steps::None => None,
                Steps::Uncommitted => uncommitted_history(root, config)?,
                Steps::Range(source) => history(
                    &ensure_repository(root, "nodex check --since")?,
                    config,
                    Some(source),
                )?,
            };
            Ok(Prior {
                baseline: match binding.advisory() {
                    Some(warning) => BaselineResolution::Inert { warning },
                    None => BaselineResolution::NotApplicable,
                },
                unread: ancestry
                    .as_ref()
                    .map(|ancestry| ancestry.warnings().to_vec())
                    .unwrap_or_default(),
                steps: ancestry.map(|ancestry| ancestry.through(current.graph)),
            })
        }
    }
}

/// A directory the repository's trees are checked out into, one at a time,
/// held by this process until it is dropped.
///
/// The directories live under the repository's common git directory and
/// persist between runs, so checking a tree out writes only what differs
/// from the tree the directory last held: a read costs what changed, not the
/// repository. Each is held through an exclusive lock on a file beside it,
/// and a process finding one held takes the next, so concurrent runs never
/// share a directory and none waits on another.
///
/// A tree is written with `read-tree --reset -u` against the directory's own
/// index, which rewrites every file that differs from the tree — edited,
/// removed, or left half-written by a run that stopped. A file no index lists
/// is outside what that sees, so taking a directory cleans it out.
pub struct Checkout {
    repository: Repository,
    dir: PathBuf,
    held: File,
    builds: RefCell<nodex_core::builder::BuildSession>,
}

impl Checkout {
    /// Take the first directory no other process holds, creating one when
    /// every existing directory is held.
    pub fn acquire(repository: &Repository) -> Result<Self> {
        let pool = repository
            .common_dir()
            .map_err(|e| CoreError::Git {
                context: "the repository's common git directory could not be resolved".to_string(),
                stderr: e.to_string(),
            })?
            .join("nodex")
            .join("checkout");
        std::fs::create_dir_all(&pool).map_err(|source| CoreError::Io {
            path: pool.clone(),
            source,
        })?;
        let mut slot = 0usize;
        loop {
            let dir = pool.join(slot.to_string());
            let lock = beside(&dir, "lock");
            let held = File::options()
                .read(true)
                .write(true)
                .create(true)
                .truncate(false)
                .open(&lock)
                .map_err(|source| CoreError::Io {
                    path: lock.clone(),
                    source,
                })?;
            match held.try_lock() {
                Ok(()) => return Self::take(repository, dir, held),
                Err(TryLockError::WouldBlock) => slot += 1,
                Err(TryLockError::Error(source)) => {
                    return Err(CoreError::Io { path: lock, source }.into());
                }
            }
        }
    }

    /// Leave a directory this process now holds with nothing its index does
    /// not list.
    fn take(repository: &Repository, dir: PathBuf, held: File) -> Result<Self> {
        let checkout = Self {
            repository: repository.clone(),
            dir,
            held,
            builds: RefCell::default(),
        };
        // Git locks an index by creating a file beside it, and only a holder
        // of this directory writes its indexes, so a lock found now was left
        // by a run that stopped mid-write.
        for index in [checkout.index(), checkout.copy()] {
            remove_if_present(&beside(&index, "lock"))?;
        }
        std::fs::create_dir_all(&checkout.dir).map_err(|source| CoreError::Io {
            path: checkout.dir.clone(),
            source,
        })?;
        let converted = checkout.converted();
        let stopped = converted.try_exists().map_err(|source| CoreError::Io {
            path: converted.clone(),
            source,
        })?;
        if stopped {
            checkout.discard_converted()?;
        }
        std::fs::write(&converted, "").map_err(|source| CoreError::Io {
            path: converted.clone(),
            source,
        })?;
        checkout.git(&["clean", "-ffdxq"])?;
        Ok(checkout)
    }

    /// The directory's own index.
    fn index(&self) -> PathBuf {
        beside(&self.dir, "index")
    }

    /// A copy of an index this checkout writes a tree from.
    fn copy(&self) -> PathBuf {
        beside(&self.dir, "copy")
    }

    /// Present while the directory may hold a file git wrote through a
    /// conversion ([`Repository::converted_files`]): from when a process
    /// takes it until that process has removed them.
    fn converted(&self) -> PathBuf {
        beside(&self.dir, "converted")
    }

    /// The tree the index at `index` records, as `git write-tree` makes it.
    /// Written from a copy: `write-tree` locks the index it reads and stores
    /// its cache tree back into it, and the index a commit is made from is
    /// the operator's own or, under `git commit -a`, the lock file of the
    /// `git commit` running the hook. An index that does not exist is empty,
    /// as git reads it. Writes the tree's objects into the repository, as
    /// committing it would; an index with unmerged entries has no tree, and
    /// git's refusal is the error.
    pub fn tree_of_index(&self, index: &Path) -> Result<String> {
        let copy = self.copy();
        remove_if_present(&copy)?;
        match std::fs::copy(index, &copy) {
            Ok(_) => {}
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(source) => {
                return Err(CoreError::Io {
                    path: index.to_path_buf(),
                    source,
                }
                .into());
            }
        }
        let output = self
            .writer(&copy)?
            .arg("write-tree")
            .output()
            .map_err(|e| CoreError::Git {
                context: "could not invoke `git write-tree`".to_string(),
                stderr: e.to_string(),
            })?;
        if !output.status.success() {
            return Err(CoreError::Git {
                context: "the index could not be written as a tree".to_string(),
                stderr: String::from_utf8_lossy(&output.stderr).trim().to_string(),
            }
            .into());
        }
        Ok(String::from_utf8_lossy(&output.stdout).trim().to_string())
    }

    /// Check `tree` out, leaving exactly what it records, and return where
    /// the project sits in it.
    pub fn hold(&self, tree: &str) -> Result<PathBuf> {
        self.git(&["read-tree", "--reset", "-u", tree])?;
        Ok(self.repository.locate(&self.dir))
    }

    /// The project as `tree` records it, graphed under `config` as `read`
    /// says the tree is read. The tree carries the project —
    /// [`ResolvedRef::recorded`] is what establishes that.
    pub fn graph(
        &self,
        tree: &str,
        config: &nodex_core::Config,
        read: RefRead,
    ) -> Result<BuildOutcome> {
        self.hold(tree)?;
        self.graph_held(config, read)
    }

    /// Graph the checkout already held, without running git's conversions again.
    pub fn graph_held(&self, config: &nodex_core::Config, read: RefRead) -> Result<BuildOutcome> {
        let project = self.repository.locate(&self.dir);
        Ok(self
            .builds
            .borrow_mut()
            .build_of_ref(&project, &self.dir, config, read)?)
    }

    /// The directory's own root: what the tree recorded, whole. The
    /// confinement boundary for graphing it, because the project inside may
    /// hold an in-scope link to a tracked sibling outside itself, and the
    /// tree records that sibling too.
    pub fn dir(&self) -> &Path {
        &self.dir
    }

    /// Remove the converted files of the tree the directory holds, so the
    /// next tree checked out writes each of them afresh under the
    /// configuration it runs with — the one a fresh checkout would use.
    fn discard_converted(&self) -> Result<()> {
        let converted = self
            .repository
            .converted_files(&self.dir, &self.index())
            .map_err(|e| CoreError::Git {
                context: format!(
                    "could not list the converted files in {}, a checkout only nodex reads and \
                     which may be deleted while no nodex runs",
                    self.dir.display()
                ),
                stderr: e.to_string(),
            })?;
        for path in converted {
            remove_if_present(&self.dir.join(path))?;
        }
        remove_if_present(&self.converted())
    }

    /// A `git` invocation that writes into the directory or one of its
    /// indexes. Its stdin, which git does not read for these commands, is the
    /// directory's lock: on Unix the lock is `flock`'s, which every
    /// descriptor of the file shares, so the directory stays held for as
    /// long as git writes into it — past a nodex killed mid-write, whose
    /// directory the next run would otherwise take and write into beside it.
    fn writer(&self, index: &Path) -> Result<Command> {
        let lock = self.held.try_clone().map_err(|source| CoreError::Io {
            path: beside(&self.dir, "lock"),
            source,
        })?;
        let mut git = self.repository.checkout_command(&self.dir, index);
        git.stdin(lock);
        Ok(git)
    }

    fn git(&self, args: &[&str]) -> Result<()> {
        let output = self
            .writer(&self.index())?
            .args(args)
            .output()
            .map_err(|e| CoreError::Git {
                context: format!("could not invoke `git {}`", args.join(" ")),
                stderr: e.to_string(),
            })?;
        if !output.status.success() {
            return Err(CoreError::Git {
                context: format!(
                    "`git {}` failed in {}, a checkout only nodex reads and which may be \
                     deleted while no nodex runs",
                    args.join(" "),
                    self.dir.display()
                ),
                stderr: String::from_utf8_lossy(&output.stderr).trim().to_string(),
            }
            .into());
        }
        Ok(())
    }
}

impl Drop for Checkout {
    /// A converted file holds what the configuration produced when it was
    /// written — a decrypted document, for one — so none outlives the run.
    fn drop(&mut self) {
        // Nothing is left to report to. A failure keeps the marker, and the
        // next process to take the directory removes them before reading it.
        let _ = self.discard_converted();
    }
}

/// `path` with `.{suffix}` appended: the name of a file a checkout keeps
/// beside it.
fn beside(path: &Path, suffix: &str) -> PathBuf {
    let mut name = path.as_os_str().to_owned();
    name.push(".");
    name.push(suffix);
    PathBuf::from(name)
}

/// Remove `path`, which may already be gone.
fn remove_if_present(path: &Path) -> Result<()> {
    match std::fs::remove_file(path) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(source) => Err(CoreError::Io {
            path: path.to_path_buf(),
            source,
        }
        .into()),
    }
}

/// What a ref records for the project, established of git before anything
/// is checked out: checking out a ref that turns out not to carry the
/// project would write a whole repository to then refuse it.
pub enum Recorded {
    /// The tree the ref's commit records, which carries the project's
    /// directory.
    Tree(String),
    /// Why the ref holds no project to read. Named as what git records rather
    /// than as what is on disk, because a ref may carry the name and not the
    /// project — a submodule gitlink at the prefix, say.
    Absent(String),
}

/// A ref as the operator named it, and what git answered the one time the
/// run asked: every message names the ref as written, and every later
/// question — the tree it records, the range `check --since` walks, git
/// drift's `since..HEAD` — is asked of that answer, so a fetch that moves
/// the name mid-run cannot split one run across two commits.
pub struct ResolvedRef {
    name: String,
    named: Named,
}

/// What a resolved name names: [`RefState`] less a name that names
/// nothing, which [`ResolvedRef::resolve`] refuses.
enum Named {
    Unborn,
    WithoutProject(String),
    CarriesProject(String),
}

impl ResolvedRef {
    /// Ask git what `name` names. A ref that names nothing is refused rather
    /// than read as an absent project, on both planes: `check --since` would
    /// otherwise report every node as in scope and exit 0 on a typo, while
    /// the same name in `rules.immutable_baseline` refuses — and `diff` would
    /// blame the project's location for a ref that does not exist.
    /// `BaselineProbe` draws the line in the same place.
    pub fn resolve(repository: &Repository, name: &str) -> Result<Self> {
        let state = repository.ref_state(name).map_err(|e| CoreError::Git {
            context: format!("could not establish what {name:?} carries"),
            stderr: e.to_string(),
        })?;
        let named = match state {
            RefState::Unresolvable => {
                return Err(CoreError::Git {
                    context: format!("{name:?} cannot be read"),
                    stderr: nodex_core::git::unresolvable(name).to_string(),
                }
                .into());
            }
            RefState::Unborn => Named::Unborn,
            RefState::WithoutProject(commit) => Named::WithoutProject(commit),
            RefState::CarriesProject(commit) => Named::CarriesProject(commit),
        };
        Ok(Self {
            name: name.to_string(),
            named,
        })
    }

    /// What the next question about the ref names: the commit it named, or,
    /// in a repository that has recorded no commit, the name, which named
    /// none and leaves a range nothing to walk.
    pub fn object(&self) -> &str {
        match &self.named {
            Named::Unborn => &self.name,
            Named::WithoutProject(commit) | Named::CarriesProject(commit) => commit,
        }
    }

    /// The commit a change made since this ref starts at, for a project at
    /// `heads`: the ref's own where a head reaches it, else the last one the
    /// two share. What the ref gained after that is no part of the change, and
    /// a comparison with it reads each addition as a removal.
    ///
    /// Where git names no one such commit the warning says what stands in.
    pub fn start_of_change(
        self,
        repository: &Repository,
        heads: &[String],
    ) -> Result<(Self, Option<Warning>)> {
        let unread = |e: std::io::Error| CoreError::Git {
            context: format!(
                "could not establish where the change since {} starts",
                self.name
            ),
            stderr: e.to_string(),
        };
        if heads.is_empty() || matches!(self.named, Named::Unborn) {
            return Ok((self, None));
        }
        for head in heads {
            // A clone cut at a pull request's merge commit holds the parent it
            // was made on once that is fetched, and no line between the two.
            if (repository.is_ancestor(self.object(), head)).map_err(unread)?
                || (repository.recorded_parents(head).map_err(unread)?)
                    .iter()
                    .any(|parent| parent == self.object())
            {
                return Ok((self, None));
            }
        }
        let short = |commit: &str| commit.get(..12).unwrap_or(commit).to_string();
        let as_they_stand = |reason: String| {
            Warning::new(
                WarningCode::ChangeStart,
                format!(
                    "{reason}, so the change is measured from {} as it stands, and what it gained \
                     since the two parted reads as undone; fetch the history between them",
                    self.name
                ),
            )
        };
        let (base, warning) = match repository.parting_point(self.object(), heads) {
            Ok(MergeBase::Unique(base)) => (base, None),
            Ok(MergeBase::Several(bases)) => {
                let named: Vec<String> = bases.iter().map(|base| short(base)).collect();
                let message = format!(
                    "the project parted from {} at several commits ({}); the change is measured \
                     from {}, so what the others brought reads as part of it",
                    self.name,
                    named.join(", "),
                    named[0]
                );
                let warning = Warning::new(WarningCode::ChangeStart, message);
                (bases.into_iter().next().expect("several"), Some(warning))
            }
            Ok(MergeBase::Unrelated) => return Ok((self, None)),
            Ok(MergeBase::Cut) => {
                let warning = as_they_stand(format!(
                    "this shallow clone does not hold the commit the project parted from {} at",
                    self.name
                ));
                return Ok((self, Some(warning)));
            }
            Err(cut) => {
                let warning = as_they_stand(cut.to_string());
                return Ok((self, Some(warning)));
            }
        };
        let start = Self {
            name: format!("{} at {}", self.name, short(&base)),
            ..Self::resolve(repository, &base)?
        };
        Ok((start, warning))
    }

    /// The ref as messages name it.
    pub fn name(&self) -> &str {
        &self.name
    }

    /// The tree the ref records, for a comparison that cannot proceed without
    /// the project on both sides (`nodex diff`, `nodex impact`).
    pub fn required_tree(&self, repository: &Repository) -> Result<String> {
        match self.recorded(repository)? {
            Recorded::Tree(tree) => Ok(tree),
            Recorded::Absent(detail) => Err(CoreError::Git {
                context: format!("{:?} does not carry this project", self.name),
                stderr: detail,
            }
            .into()),
        }
    }

    /// What the ref records for the project.
    pub fn recorded(&self, repository: &Repository) -> Result<Recorded> {
        match &self.named {
            // Only reachable for a project with a prefix: a ref always records
            // a tree at a repository's own top level.
            Named::WithoutProject(_) => Ok(Recorded::Absent(format!(
                "that ref records no project directory at {:?}",
                nodex_core::path_guard::forward_string(repository.prefix())
            ))),
            Named::Unborn => Ok(Recorded::Absent(
                "no ref in the repository names a commit, so there is nothing to compare against"
                    .to_string(),
            )),
            Named::CarriesProject(commit) => {
                repository.tree(commit).map(Recorded::Tree).map_err(|e| {
                    CoreError::Git {
                        context: format!("the tree {:?} records could not be read", self.name),
                        stderr: e.to_string(),
                    }
                    .into()
                })
            }
        }
    }
}

/// The tree the next commit records, established to carry the project and
/// written in `checkout`.
///
/// The index read is the one git is committing: a commit under way names
/// its own in `GIT_INDEX_FILE` for the hooks it runs (`git commit -a`, `git
/// commit <path>`), and anywhere else the work tree's index is the one. The
/// variable is read here and nowhere else; every other invocation clears it,
/// because there it would redirect a read of the repository.
pub fn staged_tree(repository: &Repository, checkout: &Checkout) -> Result<String> {
    let named = std::env::var_os("GIT_INDEX_FILE").filter(|named| !named.is_empty());
    let index = repository
        .index_file(named.as_deref().map(Path::new))
        .map_err(|e| CoreError::Git {
            context: "could not establish where the index is".to_string(),
            stderr: e.to_string(),
        })?;
    if named.is_some() && !index.is_file() {
        return Err(CoreError::Git {
            context: "GIT_INDEX_FILE names no index".to_string(),
            stderr: format!("{} is not a file", index.display()),
        }
        .into());
    }
    let tree = checkout.tree_of_index(&index)?;
    let carries = repository
        .carries_project(&tree)
        .map_err(|e| CoreError::Git {
            context: "could not establish what the index carries".to_string(),
            stderr: e.to_string(),
        })?;
    if !carries {
        return Err(CoreError::Git {
            context: "the index does not carry this project".to_string(),
            stderr: format!(
                "it records no project directory at {:?}; stage the project's files first",
                nodex_core::path_guard::forward_string(repository.prefix())
            ),
        }
        .into());
    }
    Ok(tree)
}

/// The project at two refs, each graphed as what it records.
pub struct Sides {
    /// The later ref's own config, the one lens both are read through: the
    /// question is asked from the newer contract, and a config each would
    /// deadlock the change that migrates the config itself.
    pub config: nodex_core::Config,
    pub before: BuildOutcome,
    pub after: BuildOutcome,
    /// What neither graph says it is missing.
    pub warnings: Vec<Warning>,
}

impl Sides {
    /// Read both refs through `checkout`, which is left holding `before`.
    ///
    /// The later side refuses a duplicate id as a check of it would; the
    /// earlier is read against it, so one there stands for the record the
    /// later side holds at the same path ([`RefRead::PriorOf`]).
    pub fn read(
        root: &Path,
        repository: &Repository,
        checkout: &Checkout,
        before: &ResolvedRef,
        after: &ResolvedRef,
    ) -> Result<Self> {
        // Both are established before either is checked out.
        let before_tree = before.required_tree(repository)?;
        let after_root = checkout.hold(&after.required_tree(repository)?)?;
        let config = nodex_core::Config::load_recorded(&after_root, after.name())?;
        let declared = nodex_core::Config::declared(&after_root);
        let after_build = checkout
            .graph_held(&config, RefRead::Project)
            .with_context(|| format!("the project at {} could not be graphed", after.name()))?;
        let before_build =
            checkout.graph(&before_tree, &config, RefRead::PriorOf(&after_build.graph))?;
        // Neither ref depends on the working tree's config, so one that does
        // not load is no reason to fail.
        let mut warnings: Vec<Warning> = nodex_core::Config::load(root)
            .ok()
            .and_then(|config| nodex_core::binary_compat_warning(&config))
            .into_iter()
            .collect();
        warnings.extend(ref_omissions(before.name(), &before_build, &after_build));
        warnings.extend(ref_omissions(after.name(), &after_build, &before_build));
        if nodex_core::Config::declared(&after_root) != declared {
            warnings.push(Warning::new(
                WarningCode::ConfigChanged,
                format!(
                    "{} is not the same at {} and {}; both were read under the one at {}, so \
                     what its own change did is not in this answer",
                    nodex_core::CONFIG_FILE,
                    before.name(),
                    after.name(),
                    after.name()
                ),
            ));
        }
        Ok(Self {
            config,
            before: before_build,
            after: after_build,
            warnings,
        })
    }
}

/// Everything a ref build could not read, named against the ref it came
/// from — the completeness accounting a ref-to-ref report carries.
///
/// A ref build is confined to what the ref records, so what it drops is
/// invisible in the report itself: a document absent from one side reads as
/// added or removed, and one absent from both reads as no change at all. The
/// build's own advisories (a boundary the walk did not cross, a coverage gap)
/// travel with the ref name prefixed; the paths the ref does not record, the
/// documents and values that did not parse, and the claimants of a duplicate
/// id graphed under none of their paths, are named here, because nothing else
/// reports them. What `other`, the side it is compared with, holds byte for
/// byte hides no change and is not named.
///
/// The baseline plane ([`baseline_graph`]) enumerates the same causes in its
/// own words: there an omission means a lock did not engage, here it means a
/// comparison lost one side.
fn ref_omissions(git_ref: &str, build: &BuildOutcome, other: &BuildOutcome) -> Vec<Warning> {
    let unparsed =
        (build.graph.parse_failures().iter())
            .filter(|failure| {
                !other.graph.parse_failures().iter().any(|held| {
                    held.path == failure.path && held.content_hash == failure.content_hash
                })
            })
            .map(|failure| {
                format!(
                    "{git_ref}: {} — it is absent from that side of the comparison, and reads as \
                 added or removed where the other holds it",
                    failure.message
                )
            });
    let unread_values = (build.graph.nodes().values())
        .filter(|node| {
            !node.parse_issues.is_empty()
                && (other.graph.node(&node.id))
                    .is_none_or(|held| held.content_hash != node.content_hash)
        })
        .map(|node| {
            let fields: Vec<String> = (node.parse_issues.iter())
                .map(|issue| {
                    let (field, expected, found) = (&issue.field, &issue.expected, &issue.found);
                    format!("{field:?} expected {expected}, got {found}")
                })
                .collect();
            format!(
                "{git_ref}: {} holds a value that was not read ({}), which reads as unset",
                nodex_core::path_guard::forward_string(&node.path),
                fields.join("; ")
            )
        });
    let unread: Vec<Warning> = unparsed
        .chain(unread_values)
        .map(|message| Warning::new(WarningCode::ScopeCoverage, message))
        .collect();
    build
        .warnings
        .iter()
        .map(|w| Warning::new(w.code, format!("{git_ref}: {}", w.message)))
        .chain(
            build
                .dangling_paths
                .iter()
                .chain(build.escaping_paths.iter())
                .map(|path| {
                    Warning::new(
                        WarningCode::BaselineInert,
                        format!(
                            "{git_ref}: {path} is not something the ref records (it resolves to \
                             nothing, or outside the checkout), so it is absent from that side of \
                             the comparison"
                        ),
                    )
                }),
        )
        .chain(build.duplicate_ids.iter().map(|duplicate| {
            let absent: Vec<&str> = duplicate
                .paths
                .iter()
                .map(String::as_str)
                .filter(|path| Some(*path) != duplicate.graphed.as_deref())
                .collect();
            Warning::new(
                WarningCode::BaselineInert,
                match &duplicate.graphed {
                    Some(graphed) => format!(
                        "{git_ref}: {duplicate} under this config, read as the one at {graphed}, \
                         so {} is absent from that side of the comparison",
                        absent.join(", ")
                    ),
                    None => format!(
                        "{git_ref}: {duplicate} under this config, none of them at the path or \
                         with the bytes the other side holds that id with, so none is on that side \
                         of the comparison"
                    ),
                },
            )
        }))
        .chain(unread)
        .collect()
}
