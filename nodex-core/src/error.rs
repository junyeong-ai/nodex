use std::path::PathBuf;

/// A cycle as the claims that close it: `a supersedes b supersedes a`.
fn supersession(chain: &[String]) -> String {
    let round: Vec<&str> = (chain.iter().chain(chain.first()))
        .map(String::as_str)
        .collect();
    round.join(" supersedes ")
}

/// What a graph lookup asked for. A reverse lookup names a path rather than
/// an id, and both can miss, so the subject is carried as a type instead of
/// being encoded into the id field — a `path=…` sentinel inside a string
/// named `id` reads back as an id no document could ever have, and the
/// message that renders it says so.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Lookup {
    Id(String),
    Path(PathBuf),
}

/// What the project held when a lookup missed.
///
/// `NOT_FOUND` is the right code for all three — what was asked for really is
/// not in the project — but only one of them is answered by correcting the
/// lookup. Over a project that governs nothing, nothing resolves and no
/// correction to this could; over a project whose documents all failed to
/// parse, what was asked for lives in a file nothing could read. Each is
/// derived from the graph the lookup was made against, so the seam that
/// reports the absence states the remedy that can actually succeed rather than
/// the one that usually does.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Corpus {
    /// Documents the lookup could have matched. The id is simply not one.
    Documents,
    /// Documents, and these files, which did not parse and may hold the id.
    Unparsed(Vec<String>),
    /// What was asked for as an id is the path of the document of this id.
    PathOf(String),
    /// The very file asked for, which did not parse, and why.
    AskedUnparsed(String),
    /// No node, and every document the build attempted failed to parse.
    OnlyParseFailures,
    /// No node and no parse failure: the scan selected nothing.
    Empty,
}

impl std::fmt::Display for Corpus {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Documents => Ok(()),
            Self::Unparsed(paths) => write!(
                f,
                "; {} document(s) did not parse, and one may hold it ({})",
                paths.len(),
                paths.join(", ")
            ),
            Self::PathOf(id) => write!(f, " — that is the path of the document {id:?}"),
            Self::AskedUnparsed(why) => write!(f, " — the file is there and did not parse: {why}"),
            Self::OnlyParseFailures => write!(
                f,
                " — every document the build read failed to parse, so nothing resolves; \
                 `nodex check` names them"
            ),
            Self::Empty => write!(
                f,
                " — the project governs no documents at all, so nothing resolves; \
                 verify the [scope] config"
            ),
        }
    }
}

impl std::fmt::Display for Lookup {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Id(id) => write!(f, "id {id:?}"),
            Self::Path(path) => {
                write!(f, "path {:?}", crate::path_guard::forward_string(path))
            }
        }
    }
}

/// Errors raised by `nodex-core`.
///
/// Every variant maps to a single stable `code()` string, which is the
/// only error surface CLI / IDE consumers should pattern-match on.
/// The compiler holds a new variant to `code()`; the published vocabulary,
/// `export::ERROR_CODES`, is a list it also joins.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("io error at {path}")]
    Io {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },

    // Display names only this layer; the `#[source]` cause is appended
    // once by the chain renderer (`{:#}`). Interpolating `{source}` here
    // too would double it — the `Io` variant is the pattern to match.
    #[error("parse error at {path}")]
    Parse {
        path: PathBuf,
        #[source]
        source: ParseError,
    },

    /// A write that edits frontmatter met a document with no block to edit.
    /// The document parses — the graph holds it — so this is not
    /// [`Self::Parse`]; it shares that code because either way the seam
    /// cannot edit the document as written, and the message names the remedy.
    #[error("no frontmatter block to edit in {0}; `nodex migrate --apply <path>` writes one")]
    FrontmatterAbsent(PathBuf),

    /// `nodex.toml` declares something this binary cannot honour: a value
    /// load-time validation refuses, or a requirement the environment does
    /// not meet (a baseline ref that does not resolve, a drift threshold
    /// without git). The remedy is the config or the environment.
    #[error("config error: {0}")]
    Config(String),

    /// The directory a command was pointed at is no project. Every answer
    /// depends on the configuration, so none is given on a guessed one: from
    /// a directory below the project the guess would name other documents,
    /// pass a failing check and write past a lock.
    #[error("{}", missing_config(.root, .above.as_deref()))]
    ConfigMissing {
        root: PathBuf,
        /// The nearest directory above that holds one.
        above: Option<PathBuf>,
    },

    /// The program an external rule declares could not answer for the
    /// documents it was given: it did not start, did not exit cleanly, or
    /// answered outside the protocol. Coded as config, whose remedy it
    /// shares: the program the project declares, or the environment it
    /// needs. A rule that cannot judge refuses the command rather than
    /// passing it.
    #[error("config error: external rule {rule} could not judge the project: {reason}")]
    ExternalRule { rule: String, reason: String },

    /// The invocation cannot be served as given: a malformed or
    /// out-of-vocabulary flag value, a path the project would not graph, a
    /// spelling the filesystem does not use. The remedy is the arguments; the
    /// message names a config alternative where one exists.
    #[error("invalid argument: {0}")]
    InvalidArgument(String),

    /// A write would change what an immutability lock holds, or the document
    /// already differs from its baseline where a lock holds it. Neither is
    /// cleared by different content: `reason` says whether to revert a drift
    /// or leave the frozen part unmade, and a changed decision belongs in a
    /// successor that supersedes the record.
    #[error("{subject} cannot complete: {reason}")]
    Locked { subject: String, reason: String },

    /// An invariant of nodex's own output failed — a defect in nodex, never
    /// in the project or the invocation.
    #[error("internal error: {0}")]
    Internal(String),

    /// Documents that supersede each other in a circle, each the one after it
    /// and the last the first.
    #[error("supersession cycle: {}", supersession(chain))]
    Cycle { chain: Vec<String> },

    #[error(
        "duplicate node id {id:?} at {first} and {second}{}",
        match one_file {
            true => ". They are one file: write `kind:` in it, which makes the link a name of \
                     it, or leave one path out of the scope",
            false => "",
        }
    )]
    DuplicateId {
        id: String,
        first: PathBuf,
        second: PathBuf,
        /// Whether a link makes the two one file, whose `id` no edit can part.
        one_file: bool,
    },

    #[error("invalid transition for {node_id:?}: {from:?} → {to:?} — {because}")]
    Transition {
        node_id: String,
        from: String,
        to: String,
        because: String,
    },

    #[error("missing node: {asked}{corpus}")]
    MissingNode { asked: Lookup, corpus: Corpus },

    /// The file a `rename` was to move is not there. `at_destination` is where
    /// it was to go, when a file stands there.
    #[error(
        "no file at {from:?}{}",
        match at_destination {
            Some(to) => format!(
                ", and there is one at {to:?}. If it was moved by hand and no link has been \
                 added or repaired since, move it back (undoing the commit that moved it, \
                 if there is one) and run this again, which repoints them"
            ),
            None => String::new(),
        }
    )]
    MissingSource {
        from: String,
        at_destination: Option<String>,
    },

    /// [`crate::find_history`] has nothing to print of what was asked for.
    /// `unparsed` are the paths a revision that does not parse left, one of
    /// which may have held it.
    #[error(
        "no removed document: {asked}. Read one the project holds from its file; `--path` \
         names one by path, and `nodex history` lists every removed one. Only paths today's \
         [scope] admits are looked at, under the ids today's [identity] rules give{}",
        if unparsed.is_empty() {
            String::new()
        } else {
            format!(
                ". A revision removed from {} does not parse, so what it held is unknown",
                unparsed.join(", ")
            )
        }
    )]
    NeverRemoved {
        asked: Lookup,
        unparsed: Vec<String>,
    },

    #[error("document changed since it was read: {0} — retry against the current revision")]
    WriteConflict(PathBuf),

    #[error("path already exists: {0}")]
    Exists(PathBuf),

    #[error("path escapes project root: {0}")]
    OutsideRoot(PathBuf),

    /// A document write named a symlink. Refused wherever it points,
    /// including inside the project: replacing the link is never what a
    /// document mutation means, and following it would write through a
    /// name the next scan does not produce. Distinct from
    /// [`Self::OutsideRoot`] because a link inside the root escapes
    /// nothing, and a consumer told it did would go looking for a
    /// traversal that is not there.
    #[error("path is a symlink: {0}")]
    SymlinkTarget(PathBuf),

    /// A write gate refused a proposal because the project's own `check`
    /// flags what it would produce: each finding is `rule_id: message` for
    /// an Error-severity violation the proposal *introduces* (absent from
    /// the pre-proposal report — pre-existing project violations never
    /// refuse a write). The remediation is the proposal, never
    /// `nodex.toml`. `subject` is what the seam was asked to do, worded as
    /// the seam's other refusals open, so a command reads one way whatever
    /// refused it.
    #[error(
        "{subject} cannot complete: it would introduce check violations — {}",
        findings.join("; ")
    )]
    ContentViolations {
        subject: String,
        findings: Vec<String>,
    },

    #[error("version mismatch: nodex {actual} does not satisfy {requirement:?}")]
    VersionMismatch {
        actual: &'static str,
        requirement: String,
    },

    #[error("git: {context} — {stderr}")]
    Git { context: String, stderr: String },
}

fn missing_config(root: &std::path::Path, above: Option<&std::path::Path>) -> String {
    match above {
        Some(project) => format!(
            "no nodex.toml in {root:?}, which is inside the project at {project:?}: run nodex \
             there, or pass `-C {project:?}`; paths are written from that directory"
        ),
        None => format!(
            "no nodex.toml in {root:?} or any directory above it: run nodex where the project's \
             is, or `nodex init` to write one"
        ),
    }
}

impl Error {
    /// Stable error code consumed by the JSON envelope.
    pub fn code(&self) -> &'static str {
        match self {
            Self::Io { .. } => "IO_ERROR",
            Self::Parse { .. } | Self::FrontmatterAbsent(_) => "PARSE_ERROR",
            Self::Config(_) | Self::ConfigMissing { .. } | Self::ExternalRule { .. } => {
                "CONFIG_ERROR"
            }
            Self::InvalidArgument(_) => "INVALID_ARGUMENT",
            Self::Locked { .. } => "LOCKED",
            Self::Internal(_) => "INTERNAL_ERROR",
            Self::Cycle { .. } => "CYCLE_DETECTED",
            Self::DuplicateId { .. } => "DUPLICATE_ID",
            Self::Transition { .. } => "INVALID_TRANSITION",
            Self::MissingNode { .. } | Self::MissingSource { .. } | Self::NeverRemoved { .. } => {
                "NOT_FOUND"
            }
            Self::WriteConflict(_) => "WRITE_CONFLICT",
            Self::Exists(_) => "ALREADY_EXISTS",
            Self::OutsideRoot(_) => "PATH_ESCAPES_ROOT",
            Self::SymlinkTarget(_) => "SYMLINK_TARGET",
            Self::ContentViolations { .. } => "CONTENT_VIOLATIONS",
            Self::VersionMismatch { .. } => "VERSION_MISMATCH",
            Self::Git { .. } => "GIT_ERROR",
        }
    }
}

/// Structured input parse failures. Always wrapped in [`Error::Parse`]
/// so the failing path is preserved alongside the cause.
#[derive(Debug, thiserror::Error)]
pub enum ParseError {
    #[error("frontmatter missing closing delimiter")]
    FrontmatterDelimiter,

    #[error(
        "frontmatter opens on line {line}, and only a block opening the file is read; move it to \
         line 1"
    )]
    FrontmatterDisplaced { line: usize },

    #[error("frontmatter is not a YAML mapping")]
    FrontmatterShape,

    #[error("field {field:?} expected {expected}")]
    InvalidField { field: String, expected: String },

    // Display names only this layer; the wrapped error is the `#[from]`
    // source, appended once by the chain renderer (`{:#}`) — never
    // interpolate it here too.
    #[error("yaml")]
    Yaml(#[from] yaml_serde::Error),

    #[error("json")]
    Json(#[from] serde_json::Error),
}

/// Render an error with its full `source` chain, layers joined by `: `.
/// The library-side equivalent of anyhow's `{:#}` (which nodex-core
/// cannot use — `thiserror` only): every `Display` here names a single
/// layer, so the few places nodex-core formats an error into a message
/// itself (e.g. a build warning) use this to surface the wrapped cause.
pub fn chain(err: &dyn std::error::Error) -> String {
    let mut out = err.to_string();
    let mut source = err.source();
    while let Some(inner) = source {
        out.push_str(": ");
        out.push_str(&inner.to_string());
        source = inner.source();
    }
    out
}

pub type Result<T> = std::result::Result<T, Error>;

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    #[test]
    fn chain_renders_each_layer_once() {
        // A `serde_json` custom error wrapped in `ParseError::Json` wrapped
        // in `Error::Parse`. Each layer's Display names only itself, so the
        // chain is the three layers joined once — never the doubling that a
        // source-interpolating Display produces under `{:#}`.
        let json_err: serde_json::Error = serde_json::from_str::<i32>("not json").unwrap_err();
        let detail = json_err.to_string();
        let err = Error::Parse {
            path: PathBuf::from("graph.json"),
            source: ParseError::Json(json_err),
        };
        let rendered = chain(&err);
        assert_eq!(
            rendered,
            format!("parse error at graph.json: json: {detail}")
        );
        // The cause text appears exactly once (no `{:#}`/Display doubling).
        assert_eq!(rendered.matches(&detail).count(), 1);
    }
}
