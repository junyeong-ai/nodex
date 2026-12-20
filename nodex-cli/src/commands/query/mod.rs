mod detect;
mod filter;
mod markers;
mod score;
mod traverse;

use anyhow::Result;
use chrono::NaiveDate;
use clap::{Args, Subcommand, ValueEnum};
use std::path::{Path, PathBuf};

use nodex_core::query::recent::{DEFAULT_LIMIT, DEFAULT_SINCE_DAYS, RecentField};

/// `nodex query`: one leaf, and the flag every leaf takes.
#[derive(Args)]
pub struct QueryArgs {
    /// Read the indexed snapshot without verifying document content.
    #[arg(long, global = true)]
    pub allow_stale: bool,
    #[command(subcommand)]
    pub sub: QueryCommand,
}

/// Query subcommands. Each variant carries exactly the arguments its
/// query needs; the top-level dispatcher just passes this value to
/// [`run`].
#[derive(Subcommand)]
pub enum QueryCommand {
    /// Keyword search over id, title and tags
    Search(SearchArgs),
    /// Show nodes linking to target
    Backlinks {
        id: String,
        /// Cap returned backlinks (`total` still reports every match).
        #[arg(long)]
        limit: Option<usize>,
    },
    /// Show supersession chain
    Chain { id: String },
    /// List nodes with no incoming edges
    Orphans {
        /// Cap returned orphans (applied after deterministic id-sort;
        /// `total` still reports every match).
        #[arg(long)]
        limit: Option<usize>,
    },
    /// List docs past review threshold
    Stale {
        /// Cap returned entries (applied after staleness-then-id sort;
        /// `total` still reports every match).
        #[arg(long)]
        limit: Option<usize>,
    },
    /// List every node whose state satisfies every named predicate.
    /// AND across categories, OR within a category. Empty filter
    /// returns every node in deterministic id order. See also
    /// `query orphans` / `stale` / `recent` for semantic predicates
    /// that aren't pure filters.
    Nodes(NodesArgs),
    /// Show full node detail. Pass either the node `<id>` or
    /// `--path <file>` (mutually exclusive). `--path` is the natural
    /// form for editor / IDE integrations that hold the on-disk path
    /// rather than the node id.
    #[command(group(
        clap::ArgGroup::new("node_lookup")
            .required(true)
            .multiple(false)
            .args(["id", "path"])
    ))]
    Node {
        /// Node identifier (mutually exclusive with `--path`).
        #[arg(value_name = "ID")]
        id: Option<String>,
        /// Project-relative file path (mutually exclusive with `<id>`).
        #[arg(long, value_name = "FILE")]
        path: Option<String>,
        /// Attach the document's body text to the entry. The graph
        /// stores fingerprints only, so this re-reads the file —
        /// saving the agent a separate read round-trip.
        #[arg(long)]
        with_body: bool,
        /// Inclusive file-line range START:END inside the body (requires
        /// --with-body).
        #[arg(long, requires = "with_body", value_name = "START:END")]
        body_lines: Option<String>,
    },
    /// Reverse lookup: docs claiming authority over source-code paths
    CoveredBy {
        #[arg(required = true)]
        paths: Vec<String>,
    },
    /// Unified report of every actionable problem (orphans, stale, unresolved edges, rule violations)
    Issues {
        #[command(flatten)]
        baseline: crate::commands::baseline::BaselineArg,
    },
    /// Find documents similar to an existing node or a prospective one
    Similar(SimilarityArgs),
    /// List documents whose configured date field falls inside a recent window
    Recent(RecentArgs),
    /// Partition the graph into connected components (undirected projection)
    Components {
        /// Keep only components of at most N members, such as the islands
        /// beside a corpus's main component. Each keeps its
        /// `component_id`, its rank in the whole partition.
        #[arg(long)]
        max_size: Option<usize>,
        /// Cap returned components (applied after size-desc sort;
        /// `total` still reports every component kept).
        #[arg(long)]
        limit: Option<usize>,
    },
    /// Nodes within `--depth` hops of `<id>` (undirected, no policy).
    /// `--depth 0` is rejected at the CLI for symmetry with every
    /// other zero-cap input — use `--depth 1` for "seed plus its
    /// immediate neighbours".
    Neighborhood {
        id: String,
        #[arg(long, default_value_t = 1)]
        depth: u32,
    },
    /// Group body-text annotations (`[[annotations]]`) by pattern + key
    Annotations {
        /// Restrict output to a single pattern name (matches `[[annotations]].name`).
        #[arg(long)]
        name: Option<String>,
        /// Frontmatter fields to attach to each source (comma-separated).
        /// Each name must be either a built-in frontmatter field or
        /// declared in `[schema]` (validated against
        /// `Config::declared_fields_universe` at load).
        #[arg(long, value_delimiter = ',')]
        with_frontmatter: Vec<String>,
        /// Drop entries whose occurrence `count` is below the
        /// threshold. `--min-count 3` surfaces only keys repeated at
        /// least three times. Groups left empty after the filter are
        /// dropped from the output entirely. Default `1` keeps every
        /// entry (no-op).
        #[arg(long, default_value_t = 1)]
        min_count: usize,
    },
    /// Every node whose dependency chain reaches `<id>` within `--depth`
    /// hops (reverse traversal, follows incoming edges only).
    Dependents {
        id: String,
        /// Expand to N hops (default 1: the documents that reference `<id>`
        /// directly)
        #[arg(long, default_value_t = 1)]
        depth: u32,
        /// Restrict to specific edge relations (comma-separated).
        /// Defaults to "every known relation".
        #[arg(long, value_delimiter = ',')]
        relations: Vec<String>,
    },
}

#[derive(Args)]
pub struct SearchArgs {
    pub keyword: String,
    /// Filter by status (comma-separated)
    #[arg(long)]
    pub status: Option<String>,
    /// Cap returned documents after ranking. `total` reports every matching
    /// document, `returned` the cap.
    #[arg(long)]
    pub limit: Option<usize>,
}

/// Args for `query nodes` — the generic listing's predicate flags plus
/// its presentation knobs (`--limit` cap, `--fields` projection).
#[derive(Args)]
pub struct NodesArgs {
    /// CSV of kinds to include (e.g. `--kind spec,adr`).
    #[arg(long, value_delimiter = ',')]
    pub kind: Vec<String>,
    /// CSV of statuses to include (e.g. `--status active,draft`).
    #[arg(long, value_delimiter = ',')]
    pub status: Vec<String>,
    /// CSV of tags to include (any-of by default).
    #[arg(long, value_delimiter = ',')]
    pub tag: Vec<String>,
    /// Require every tag in `--tag` to be present (switch from OR to AND).
    #[arg(long)]
    pub all_tags: bool,
    /// Cap the number of returned nodes (applied after deterministic
    /// id-sort; `total` still reports every match).
    #[arg(long)]
    pub limit: Option<usize>,
    /// CSV of fields to project on each item: identity-spine fields
    /// (`id,title,kind,status,path`) in place, any project-declared
    /// field (other built-ins / `attrs` keys) under `attrs`. Omit for
    /// the full spine.
    #[arg(long, value_delimiter = ',')]
    pub fields: Vec<String>,
    /// Narrow to nodes where a field equals a value (repeatable;
    /// `--where owner=alice --where status=active`). Exact equality only
    /// — no operators — over the scalar fields of the same vocabulary as
    /// `--fields` (a collection-valued built-in is rejected; use `--tag`
    /// for tag membership), matched with the same read as a `cross_field`
    /// `when` predicate.
    #[arg(long = "where", value_name = "FIELD=VALUE")]
    pub where_: Vec<String>,
    /// Require each field to be absent (CSV); e.g. --missing reviewed --status active.
    #[arg(long, value_delimiter = ',')]
    pub missing: Vec<String>,
    /// Narrow to documents whose body contains TEXT (case-insensitive), read
    /// at the revision the snapshot indexed.
    #[arg(long, value_name = "TEXT")]
    pub body_contains: Option<String>,
}

/// Args for `query similar`. Exactly one of `--id` (existing node) or
/// `--title` (pre-creation probe) is required; clap rejects both and
/// rejects neither via the `similar_target` group.
#[derive(Args)]
#[command(group(
    clap::ArgGroup::new("similar_target")
        .required(true)
        .multiple(false)
        .args(["id", "title"])
))]
pub struct SimilarityArgs {
    /// Restrict comparison candidates to this lifecycle status.
    #[arg(long)]
    pub status: Option<String>,
    /// Existing node id to search neighbours of. Mutually exclusive
    /// with `--title` (pick exactly one).
    #[arg(long)]
    pub id: Option<String>,
    /// Title text for a not-yet-created document. Mutually exclusive
    /// with `--id` (pick exactly one).
    #[arg(long)]
    pub title: Option<String>,
    /// Restrict comparison candidates to this kind.
    #[arg(long)]
    pub kind: Option<String>,
    /// Tags for the prospective document (comma-separated).
    #[arg(long, value_delimiter = ',', requires = "title", conflicts_with = "id")]
    pub tags: Vec<String>,
    /// Restrict candidates to this exact project-relative parent directory.
    #[arg(long)]
    pub parent_dir: Option<PathBuf>,
    /// Maximum candidates returned. Defaults to
    /// `config.similarity.default_limit` — the operator-capacity cap.
    #[arg(long)]
    pub limit: Option<usize>,
    /// Opt-in score cutoff: keep only candidates whose composite
    /// similarity is at least this value. Defaults to no cutoff
    /// (positive-overlap candidates up to `--limit` are returned).
    #[arg(long)]
    pub min_score: Option<f64>,
}

/// Flags for `query recent`. Grouped so clap rejects passing both
/// `--since` (absolute) and `--days` (relative) at parse time.
#[derive(Args)]
pub struct RecentArgs {
    /// Absolute cut-off date (YYYY-MM-DD); entries on or after are returned.
    #[arg(long, conflicts_with = "days")]
    pub since: Option<NaiveDate>,
    /// Last N days, anchored to today.
    #[arg(long, default_value_t = DEFAULT_SINCE_DAYS)]
    pub days: u32,
    /// Filter by document kind (must be in `kinds.allowed`).
    #[arg(long)]
    pub kind: Option<String>,
    /// Which date field to consult.
    #[arg(long, value_enum, default_value_t = FieldArg::Any)]
    pub field: FieldArg,
    /// Maximum entries returned.
    #[arg(long, default_value_t = DEFAULT_LIMIT)]
    pub limit: usize,
}

#[derive(Clone, Copy, ValueEnum)]
pub enum FieldArg {
    Created,
    Updated,
    Reviewed,
    Any,
}

impl From<FieldArg> for RecentField {
    fn from(f: FieldArg) -> Self {
        match f {
            FieldArg::Created => Self::Created,
            FieldArg::Updated => Self::Updated,
            FieldArg::Reviewed => Self::Reviewed,
            FieldArg::Any => Self::Any,
        }
    }
}

pub(super) struct QueryContext<'a> {
    root: &'a Path,
    require_current: bool,
    snapshot: std::cell::RefCell<Option<nodex_core::SnapshotRead>>,
}

impl QueryContext<'_> {
    fn load_graph(&self, config: &nodex_core::Config) -> nodex_core::Result<nodex_core::Snapshot> {
        let snapshot = if self.require_current {
            nodex_core::load_current_graph(self.root, config)
        } else {
            nodex_core::load_graph(self.root, config)
        }?;
        self.snapshot.replace(Some(snapshot.read_info().clone()));
        Ok(snapshot)
    }

    /// How every snapshot query answers: `format::emit_read_with` plus the
    /// envelope's `snapshot`, which says what was verified and how many
    /// documents no answer holds because they did not parse. A leaf emitting
    /// through `format` directly drops it.
    fn emit_read_with<T: serde::Serialize>(
        &self,
        data: T,
        warnings: Vec<nodex_core::Warning>,
        config: &nodex_core::Config,
        pretty: bool,
    ) {
        crate::format::emit_read_snapshot(
            data,
            warnings,
            config,
            self.snapshot.borrow().clone(),
            pretty,
        );
    }
}

pub fn run(root: &Path, args: QueryArgs, pretty: bool, today: NaiveDate) -> Result<()> {
    let context = QueryContext {
        root,
        require_current: !args.allow_stale,
        snapshot: std::cell::RefCell::new(None),
    };
    let root = &context;
    match args.sub {
        QueryCommand::Search(args) => filter::run_search(root, args, pretty),
        QueryCommand::Backlinks { id, limit } => traverse::run_backlinks(root, &id, limit, pretty),
        QueryCommand::Chain { id } => traverse::run_chain(root, &id, pretty),
        QueryCommand::Orphans { limit } => detect::run_orphans(root, limit, pretty, today),
        QueryCommand::Stale { limit } => detect::run_stale(root, limit, pretty, today),
        QueryCommand::Nodes(args) => filter::run_nodes(root, args, pretty),
        QueryCommand::Node {
            id,
            path,
            with_body,
            body_lines,
        } => traverse::run_node(
            root,
            id.as_deref(),
            path.as_deref(),
            with_body,
            body_lines.as_deref(),
            pretty,
        ),
        QueryCommand::CoveredBy { paths } => traverse::run_covered_by(root, &paths, pretty),
        QueryCommand::Issues { baseline } => detect::run_issues(root, &baseline, pretty, today),
        QueryCommand::Similar(args) => score::run_similar(root, args, pretty),
        QueryCommand::Recent(args) => filter::run_recent(root, args, pretty, today),
        QueryCommand::Components { max_size, limit } => {
            traverse::run_components(root, max_size, limit, pretty)
        }
        QueryCommand::Neighborhood { id, depth } => {
            traverse::run_neighborhood(root, &id, depth, pretty)
        }
        QueryCommand::Annotations {
            name,
            with_frontmatter,
            min_count,
        } => markers::run_annotations(root, name.as_deref(), with_frontmatter, min_count, pretty),
        QueryCommand::Dependents {
            id,
            depth,
            relations,
        } => traverse::run_dependents(root, &id, depth, relations, pretty),
    }
}

fn reject_empty_csv_entries(flag: &str, values: &[String]) -> Result<()> {
    if values.iter().any(|v| v.is_empty()) {
        return Err(nodex_core::error::Error::InvalidArgument(format!(
            "{flag} contains an empty entry — drop the stray comma"
        ))
        .into());
    }
    Ok(())
}

fn reject_unknown_vocabulary(flag: &str, values: &[String], allowed: &[String]) -> Result<()> {
    let unknown: Vec<&str> = values
        .iter()
        .filter(|v| !allowed.iter().any(|a| a == *v))
        .map(String::as_str)
        .collect();
    if !unknown.is_empty() {
        return Err(nodex_core::error::Error::InvalidArgument(format!(
            "{flag} contains unknown value(s) {unknown:?}; declared: {allowed:?}"
        ))
        .into());
    }
    Ok(())
}

/// Reject a zero `usize` cap on a positional or `--flag` input. A zero
/// here is silently equivalent to "empty result" — the operator's
/// intent of "show me candidates" never matches that semantic, so we
/// fail fast at the CLI with a clear error that names the flag.
pub(super) fn reject_zero_usize(value: usize, flag: &str) -> Result<()> {
    if value == 0 {
        return Err(nodex_core::error::Error::InvalidArgument(format!(
            "{flag} must be > 0 (use a positive cap, or omit for the default behaviour)"
        ))
        .into());
    }
    Ok(())
}

/// Reject a zero `u32` cap — same rationale as [`reject_zero_usize`],
/// for flags clap parsed as `u32` (`--depth`, `--days`, …).
pub(super) fn reject_zero_u32(value: u32, flag: &str) -> Result<()> {
    if value == 0 {
        return Err(nodex_core::error::Error::InvalidArgument(format!(
            "{flag} must be > 0 (use a positive value, or omit for the default behaviour)"
        ))
        .into());
    }
    Ok(())
}

/// Reject `NaN` / `±Infinity` and any value outside `[0.0, 1.0]` on a
/// composite-score cutoff flag. `f64::parse` accepts every IEEE-754
/// value, so without this guard `--below=NaN` filters everything,
/// `--below=inf` keeps everything, and `--below=1.5` produces an
/// always-true or always-false cutoff the operator never asked for.
/// Composite scores are always in `[0, 1]` by construction, so any
/// cutoff outside that range is degenerate.
pub(super) fn reject_non_finite_or_out_of_unit_range(value: f64, flag: &str) -> Result<()> {
    if !value.is_finite() {
        return Err(nodex_core::error::Error::InvalidArgument(format!(
            "{flag} {value} is not a finite number; supply a real cutoff or omit the flag"
        ))
        .into());
    }
    if !(0.0..=1.0).contains(&value) {
        return Err(nodex_core::error::Error::InvalidArgument(format!(
            "{flag} {value} is out of range; composite scores live in [0.0, 1.0]"
        ))
        .into());
    }
    Ok(())
}
