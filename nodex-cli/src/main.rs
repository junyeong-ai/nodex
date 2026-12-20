mod commands;
mod envelope;
mod format;

use chrono::{Local, NaiveDate};
use clap::{Parser, Subcommand};
use commands::build::BuildArgs;
use commands::check::CheckArgs;
use commands::classify::ClassifyArgs;
use commands::diff::DiffArgs;
use commands::export::ExportCommand;
use commands::history::HistoryArgs;
use commands::impact::ImpactArgs;
use commands::lifecycle::LifecycleCommand;
use commands::migrate::MigrateArgs;
use commands::query::QueryArgs;
use commands::rename::RenameArgs;
use commands::retarget::RetargetArgs;
use commands::scaffold::ScaffoldArgs;
use std::path::PathBuf;

#[derive(Parser)]
#[command(name = "nodex", about = "Universal graph-based document tool", version)]
pub(crate) struct Cli {
    /// Run as if started in DIR
    #[arg(short = 'C', global = true)]
    dir: Option<PathBuf>,

    /// Pretty-print JSON output
    #[arg(long, global = true)]
    pretty: bool,

    /// Limit parallel workers per process. Without this flag Rayon uses RAYON_NUM_THREADS or the available CPUs.
    #[arg(long, global = true, value_name = "N")]
    jobs: Option<std::num::NonZeroUsize>,

    /// Refuse to run unless the binary version satisfies the SemVer
    /// requirement (e.g. `0.5`, `>=0.5,<0.6`). CI sets this to pin
    /// the installed binary.
    #[arg(long, global = true, value_name = "REQ")]
    check_version: Option<String>,

    /// Evaluate date-relative rules and queries as if today were DATE
    /// (`YYYY-MM-DD`), instead of reading the system clock. Staleness,
    /// orphan grace, recency windows, and the dates
    /// written into scaffolded documents are all measured from it, so
    /// pinning it makes a run reproducible: the same graph and the same
    /// date give the same answer on any machine, on any day.
    #[arg(long, global = true, value_name = "DATE")]
    today: Option<NaiveDate>,

    #[command(subcommand)]
    command: Command,
}

/// Top-level subcommand. Each variant is a single-argument forward to
/// the matching `commands::<name>::run` — every command's CLI shape
/// lives in its own file, so this enum stays a thin dispatch table.
#[derive(Subcommand)]
enum Command {
    /// Create a nodex.toml in current directory
    Init,
    /// Parse all in-scope docs and build the graph
    Build(BuildArgs),
    /// Report the graph snapshot's state (absent / unreadable / schema_mismatch / outdated / current)
    Status,
    /// Report whether the scope admits a document at each path, and the kind, id and status it infers there
    Classify(ClassifyArgs),
    /// Structural diff between two git refs (added/removed nodes & edges, status transitions, field changes)
    Diff(DiffArgs),
    /// What depends on what a diff changed: removed, moved and modified nodes paired with their dependents
    Impact(ImpactArgs),
    /// The documents history held that the project no longer holds: under an id, at a path, or all
    History(HistoryArgs),
    /// Search and explore the graph
    Query(QueryArgs),
    /// Run validation rules
    Check(CheckArgs),
    /// Manage document lifecycle
    Lifecycle {
        #[command(subcommand)]
        sub: LifecycleCommand,
    },
    /// Generate reports
    Report,
    /// Inject missing frontmatter into legacy docs
    Migrate(MigrateArgs),
    /// Move file and update references
    Rename(RenameArgs),
    /// Repoint references from one node id to another (e.g. after a supersession)
    Retarget(RetargetArgs),
    /// Create a new document node with valid frontmatter
    Scaffold(ScaffoldArgs),
    /// Emit authoritative manifests of the project's schema / enums / rules
    Export {
        #[command(subcommand)]
        sub: ExportCommand,
    },
}

fn main() -> std::process::ExitCode {
    let cli = match Cli::try_parse() {
        Ok(cli) => cli,
        Err(err) => match err.kind() {
            // Only an explicit `--help` / `--version` prints human text
            // (exit 0). Every other clap error — including a missing
            // required subcommand or argument — is a failure that must
            // emit the JSON error envelope, so a JSON-first consumer
            // never gets bare help text on stderr with empty stdout.
            clap::error::ErrorKind::DisplayHelp | clap::error::ErrorKind::DisplayVersion => {
                err.exit();
            }
            _ => {
                let envelope = format::ErrorEnvelope::from_clap_error(&err);
                format::print_json(&envelope, false);
                return std::process::ExitCode::from(2);
            }
        },
    };

    if let Some(jobs) = cli.jobs
        && let Err(error) = rayon::ThreadPoolBuilder::new()
            .num_threads(jobs.get())
            .build_global()
    {
        format::print_json(
            &format::ErrorEnvelope::new("INTERNAL_ERROR", error.to_string()),
            cli.pretty,
        );
        return std::process::ExitCode::from(2);
    }

    // The project root is absolute from here on. `-C <dir>` accepts a
    // relative path, and a relative root would be re-resolved against
    // whatever working directory each consumer happens to run in — git
    // invocations run in the repository's work tree, so a relative
    // scratch path would land a checkout outside the project entirely.
    // Absolute, not canonical: the symlinked route the operator typed is
    // the route their paths and diagnostics should keep.
    let root = match cli
        .dir
        .or_else(|| std::env::current_dir().ok())
        .and_then(|dir| std::path::absolute(dir).ok())
    {
        Some(p) => p,
        None => {
            let err = nodex_core::error::Error::Io {
                path: std::path::PathBuf::new(),
                source: std::io::Error::new(
                    std::io::ErrorKind::NotFound,
                    "cannot determine current directory",
                ),
            };
            let anyhow_err: anyhow::Error = err.into();
            let envelope = format::ErrorEnvelope::from_error(&anyhow_err);
            format::print_json(&envelope, false);
            return std::process::ExitCode::from(2);
        }
    };
    let pretty = cli.pretty;
    // The one place the process reads a clock. Everything downstream
    // takes the date as an argument, so no library function can reach
    // ambient time and no verdict can change with the calendar alone.
    let today = cli.today.unwrap_or_else(|| Local::now().date_naive());

    if let Some(req) = cli.check_version.as_deref()
        && let Err(err) = nodex_core::verify_version(req)
    {
        let anyhow_err: anyhow::Error = err.into();
        let envelope = format::ErrorEnvelope::from_error(&anyhow_err);
        format::print_json(&envelope, pretty);
        return std::process::ExitCode::from(2);
    }

    // A document-writing invocation holds the project lock from its first
    // read through its final write, taken once the baseline it will lock
    // against resolves.
    let writes_documents = match &cli.command {
        Command::Lifecycle { sub } => Some(sub.baseline()),
        Command::Rename(args) => (!args.dry_run).then_some(&args.baseline),
        Command::Retarget(args) => (!args.dry_run).then_some(&args.baseline),
        Command::Migrate(args) => args.apply.then_some(&args.baseline),
        Command::Scaffold(args) => (!args.dry_run).then_some(&args.baseline),
        // Named rather than `_`: a writer missing here would run unlocked.
        Command::Init
        | Command::Build(_)
        | Command::Status
        | Command::Classify(_)
        | Command::Diff(_)
        | Command::Impact(_)
        | Command::History(_)
        | Command::Query(_)
        | Command::Check(_)
        | Command::Report
        | Command::Export { .. } => None,
    };
    let lock = writes_documents
        .map(|named| nodex_core::mutate::ProjectLock::acquire(&root, named.baseline.as_deref()))
        .transpose();
    let result = lock.map_err(anyhow::Error::from).and_then(|_lock| {
        match cli.command {
            Command::Init => commands::init::run(&root, pretty),
            Command::Build(args) => commands::build::run(&root, args, pretty),
            Command::Status => commands::status::run(&root, pretty),
            Command::Classify(args) => commands::classify::run(&root, args, pretty),
            Command::Diff(args) => commands::diff::run(&root, args, pretty),
            Command::Impact(args) => commands::impact::run(&root, args, pretty),
            Command::History(args) => commands::history::run(&root, args, pretty),
            Command::Query(args) => commands::query::run(&root, args, pretty, today),
            Command::Check(args) => commands::check::run(&root, args, pretty, today),
            Command::Lifecycle { sub } => commands::lifecycle::run(&root, sub, pretty, today),
            Command::Report => commands::report::run(&root, pretty, today),
            Command::Migrate(args) => return commands::migrate::run(&root, args, pretty, today),
            Command::Rename(args) => return commands::rename::run(&root, args, pretty, today),
            Command::Retarget(args) => return commands::retarget::run(&root, args, pretty, today),
            Command::Scaffold(args) => commands::scaffold::run(&root, args, pretty, today),
            Command::Export { sub } => commands::export::run(&root, sub, pretty),
        }?;
        Ok(std::process::ExitCode::SUCCESS)
    });

    match result {
        Ok(code) => code,
        Err(err) => {
            let envelope = format::ErrorEnvelope::from_error(&err);
            format::print_json(&envelope, pretty);
            std::process::ExitCode::from(2)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeSet;

    /// The skill's entry point is what a session carries, and a compacted
    /// session carries only the first 5,000 tokens of it — so a body that
    /// outgrows that budget does not merely cost more, it silently loses its
    /// tail, and the tail is where the vocabularies and workflows sit. The
    /// detail lives in bundled references instead, read on demand and never
    /// competing for the budget.
    ///
    /// Both directions of that pointing are asserted, because they fail
    /// differently: a bundled file nothing names is one nothing will open,
    /// and a name pointing at no file costs a reader the Read it took to
    /// find out. The second is the one an author produces by renaming.
    #[test]
    fn the_skill_body_fits_what_a_compacted_session_carries() {
        /// Every file the skill bundles lives here, so the prefix a reader
        /// follows is also the one the check reads.
        const BUNDLE: &str = "reference/";

        let dir = std::path::Path::new(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../.claude/skills/nodex"
        ));
        let skill = std::fs::read_to_string(dir.join("SKILL.md"))
            .expect("the packaged skill is part of the repository");

        // The whole file, not the body: what a compacted session re-attaches
        // is the message the skill arrived in, frontmatter included. Four
        // chars per token slightly *over*-counts English prose, so the assert
        // fires a little before the real budget rather than after it.
        //
        // Counted as characters of the canonical text, because that is what
        // the budget is about and neither of the other two readings is. Bytes
        // charge three for every em dash the prose uses; and line endings
        // belong to the checkout rather than to the document, so a CRLF one
        // adds a byte per line and decides the same file's fate differently
        // on one platform than another.
        let carried = nodex_core::parser::frontmatter::canonicalize(&skill)
            .chars()
            .count();
        const BUDGET_CHARS: usize = 5_000 * 4;
        assert!(
            carried <= BUDGET_CHARS,
            "SKILL.md is {carried} chars (~{} tokens); compaction re-attaches only the first \
             5,000 tokens, so everything past that is dropped. Move detail into reference/.",
            carried / 4
        );

        // The frontmatter is what decides whether the skill is offered at
        // all: a document a YAML parser rejects loads with empty metadata,
        // so the skill keeps working under `/nodex` and silently stops being
        // matched. Parsed here rather than scanned, because the ways to
        // break YAML are not a list anyone maintains — an unquoted `: ` in a
        // plain scalar is one, and it is invisible to every check that reads
        // the file as text.
        let frontmatter = skill
            .split("---")
            .nth(1)
            .expect("SKILL.md opens with a YAML frontmatter block");
        let parsed: yaml_serde::Value =
            yaml_serde::from_str(frontmatter).expect("SKILL.md frontmatter must parse as YAML");
        // The Agent Skills spec's whole vocabulary. Claude Code accepts more,
        // but a key outside this set is what claude.ai uploads, the Skills
        // API and `package_skill.py` reject the file over — and a rejected
        // skill is one nobody notices is gone. A closed set is the only
        // reading that catches a key nobody has thought of yet, which is
        // exactly the shape the one that shipped here had.
        const SPEC_FIELDS: [&str; 6] = [
            "name",
            "description",
            "license",
            "compatibility",
            "metadata",
            "allowed-tools",
        ];
        let declared: BTreeSet<&str> = parsed
            .as_mapping()
            .expect("SKILL.md frontmatter is a YAML mapping")
            .keys()
            .filter_map(yaml_serde::Value::as_str)
            .collect();
        let unexpected: Vec<&&str> = declared
            .iter()
            .filter(|key| !SPEC_FIELDS.contains(key))
            .collect();
        assert!(
            unexpected.is_empty(),
            "SKILL.md frontmatter declares {unexpected:?}, outside the Agent Skills spec \
             {SPEC_FIELDS:?}; a packaging path that validates against the spec rejects the file"
        );

        let description = parsed
            .get("description")
            .and_then(yaml_serde::Value::as_str)
            .expect("the skill declares a description");
        // The spec's cap sits under the 1,536 a skill listing shares between
        // `description` and `when_to_use`, so it is the one that binds.
        let length = description.chars().count();
        assert!(
            length <= 1_024,
            "description is {length} chars; the Agent Skills spec caps it at 1,024"
        );
        // The spec forbids XML tags in a description, and the packaging
        // validator refuses any angle bracket — `<ref>` included.
        assert!(
            !description.contains(['<', '>']),
            "description contains an angle bracket, which packaging refuses as an XML tag"
        );
        // The release refuses a mismatch, which is one push too late: this is
        // the file a bump is easiest to forget, and `check.sh` is what runs
        // before the push.
        assert_eq!(
            parsed
                .get("metadata")
                .and_then(|m| m.get("version"))
                .and_then(yaml_serde::Value::as_str),
            Some(env!("CARGO_PKG_VERSION")),
            "SKILL.md metadata.version drifted from the crate version"
        );

        // Everything the skill bundles lives under one prefix, so one
        // reading answers both directions: what the directory holds against
        // what the prose names. A second namespace would need a second
        // mechanism, and the two would disagree about exactly the file
        // neither was written for.
        let mut bundled: BTreeSet<String> = BTreeSet::new();
        let mut stack = vec![dir.join(BUNDLE)];
        while let Some(next) = stack.pop() {
            for entry in std::fs::read_dir(&next).expect("the skill bundles a reference directory")
            {
                let path = entry.expect("a readable directory entry").path();
                if path.is_dir() {
                    stack.push(path);
                    continue;
                }
                bundled.insert(
                    path.strip_prefix(dir)
                        .expect("every bundled file sits under the skill directory")
                        .to_str()
                        .expect("a UTF-8 file name")
                        .replace('\\', "/"),
                );
            }
        }
        assert_eq!(
            std::fs::read_dir(dir)
                .expect("the skill directory is readable")
                .filter_map(|entry| entry.ok())
                .filter(|entry| entry.path().is_file())
                .map(|entry| entry.file_name().to_string_lossy().into_owned())
                .collect::<BTreeSet<_>>(),
            BTreeSet::from(["SKILL.md".to_string()]),
            "the skill's only loose file is its entry point; a bundle lives under {BUNDLE}/ so one \
             reading of the prose answers for all of them"
        );

        // Read off the spelling a reader would follow, to its own end: a
        // prefix match would let `reference/config.md` in the prose answer
        // for a bundled `reference/config.md.bak` nothing names.
        let named: BTreeSet<String> = skill
            .match_indices(BUNDLE)
            .map(|(at, _)| {
                let rest = &skill[at..];
                let end = rest
                    .find(|c: char| !(c.is_alphanumeric() || "._/-".contains(c)))
                    .unwrap_or(rest.len());
                rest[..end].to_string()
            })
            .collect();

        assert_eq!(
            bundled, named,
            "SKILL.md and {BUNDLE}/ disagree: a bundled file the prose never names is one nothing \
             opens, and a name that resolves to no file costs a reader the Read that discovers it"
        );
    }

    /// Every page that lists a vocabulary the binary publishes lists all of
    /// it: the skill an agent reads, and the READMEs a person reads.
    ///
    /// `SKILL.md` tells its reader the binary is the source of truth and
    /// points at the generated manifests; this is that instruction enforced,
    /// so the pointer cannot outlive the prose it qualifies. The frontmatter
    /// version guards the other axis — which release the file describes — and
    /// cannot see this one: a code added and documented between releases
    /// leaves both versions equal and the file wrong, which is the ordinary
    /// state of an edit and exactly what a release must not ship. The READMEs
    /// explain the same codes to people, and a table missing a row presents
    /// itself as complete just the same.
    ///
    /// Presence, not explanation. These are closed generated sets of exact
    /// identifiers, and a consumer branches on them, so a name a page never
    /// mentions is one its reader cannot know exists. What each means is
    /// prose, and prose is reviewed, not asserted.
    ///
    /// The haystack is the published list itself, delimited on each page by
    /// `<!-- published:… -->`. Any wider reading answers with prose: asked of
    /// the whole file, the question was satisfied by a sentence elsewhere —
    /// which is how `GRAPH_OUTDATED` stayed off the skill's error-code list
    /// while the test passed — and asked of the enclosing section it is
    /// satisfied by the paragraphs that explain the very codes the list is
    /// supposed to enumerate. The list is what presents itself as complete, so
    /// the list is what must be.
    #[test]
    fn every_page_lists_the_published_vocabularies_whole() {
        let diagnostics = nodex_core::export::export_diagnostics();
        let invocations: Vec<String> = commands::export::commands_manifest()
            .commands
            .iter()
            .map(|entry| format!("nodex {}", entry.path.join(" ")))
            .collect();
        let mut missing: Vec<String> = Vec::new();
        for page in [".claude/skills/nodex/SKILL.md", "README.md", "README.ko.md"] {
            let text = std::fs::read_to_string(format!("{}/../{page}", env!("CARGO_MANIFEST_DIR")))
                .unwrap_or_else(|e| panic!("{page} is part of the repository: {e}"));
            let published = |name: &str| {
                let open = format!("<!-- published:{name} -->");
                let close = format!("<!-- /published:{name} -->");
                text.split_once(&open)
                    .unwrap_or_else(|| {
                        panic!("{page} must delimit the published {name} with {open}")
                    })
                    .1
                    .split_once(&close)
                    .unwrap_or_else(|| {
                        panic!("{page} must close the published {name} with {close}")
                    })
                    .0
            };
            let error_codes = published("error-codes");
            let warning_codes = published("warning-codes");
            for code in &diagnostics.error_codes {
                if !error_codes.contains(code) {
                    missing.push(format!("{page}: error code {code}"));
                }
            }
            for code in &diagnostics.warning_codes {
                if !warning_codes.contains(code) {
                    missing.push(format!("{page}: warning code {code}"));
                }
            }
            for invocation in &invocations {
                if !text.contains(invocation) {
                    missing.push(format!("{page}: {invocation}"));
                }
            }
        }
        assert!(
            missing.is_empty(),
            "a page listing a published vocabulary leaves out: {}",
            missing.join(", ")
        );
    }

    /// Every markdown page the repository authors. The population is the
    /// whole of it rather than a list, so a page added later is read by
    /// whatever asks a question of the documentation.
    fn documentation_pages() -> Vec<std::path::PathBuf> {
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .expect("the crate sits inside the workspace");
        let mut pages: Vec<std::path::PathBuf> = Vec::new();
        let mut stack = vec![root.to_path_buf()];
        while let Some(next) = stack.pop() {
            for entry in std::fs::read_dir(&next).expect("a readable directory") {
                let path = entry.expect("a readable directory entry").path();
                let name = path.file_name().unwrap_or_default().to_string_lossy();
                if path.is_dir() {
                    // Build output and the object store are not pages the
                    // repository authors, and the walk that reads a project
                    // prunes the same two.
                    if name != "target" && name != ".git" {
                        stack.push(path);
                    }
                } else if path.extension().is_some_and(|ext| ext == "md") {
                    pages.push(path);
                }
            }
        }
        assert!(!pages.is_empty(), "the walk found no documentation");
        pages
    }

    /// The toolchain a badge advertises is the one a reader installs before
    /// cloning, so it answers to `rust-version` in the workspace manifest —
    /// the value cargo itself enforces. Both are spelled the same way, so
    /// the comparison is equality and never a normalisation: a badge that
    /// completed the patch level would be a second spelling of one value,
    /// and deciding they agree is the step that lets them stop agreeing.
    #[test]
    fn every_advertised_toolchain_is_the_one_the_workspace_requires() {
        const BADGE: &str = "img.shields.io/badge/rust-";

        let manifest =
            std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/../Cargo.toml"))
                .expect("the workspace manifest is part of the repository");
        let required = manifest
            .lines()
            .find_map(|line| line.trim().strip_prefix("rust-version"))
            .and_then(|rest| rest.trim_start_matches([' ', '=']).split('"').nth(1))
            .expect("the workspace declares rust-version");

        let mut refused: Vec<String> = Vec::new();
        for page in documentation_pages() {
            let text = std::fs::read_to_string(&page).expect("a UTF-8 page");
            for (number, line) in text.lines().enumerate() {
                for (at, _) in line.match_indices(BADGE) {
                    let advertised = line[at + BADGE.len()..]
                        .split('-')
                        .next()
                        .unwrap_or_default();
                    if advertised != required {
                        refused.push(format!(
                            "{}:{} advertises {advertised}",
                            page.display(),
                            number + 1
                        ));
                    }
                }
            }
        }
        assert!(
            refused.is_empty(),
            "the workspace requires Rust {required}: {}",
            refused.join(", ")
        );
    }

    /// A pin the documentation spells out is one a reader copies, so the
    /// release it names has to be a release the binary beside it satisfies.
    /// `init` writes the running binary's own pin for exactly this reason,
    /// and `version_pin_tracks_the_running_binary` keeps a literal out of
    /// the template; the prose that teaches the field had no such guard and
    /// carried `>=0.26, <0.27` well past 0.26, which is not a stale example
    /// but a working one for a binary nobody has — copied into `nodex.toml`
    /// it refuses every write command, and pasted at a shell it refuses
    /// every command at all.
    ///
    /// Read off the documentation rather than a list of pages, so one added
    /// later is covered by the same reading. Markdown is the whole
    /// population: a pin in a test corpus lives in that fixture's
    /// `nodex.toml`, where mismatching is the point of the fixture, and is
    /// never something a reader is being told to write.
    #[test]
    fn every_documented_version_pin_admits_the_binary_beside_it() {
        /// Written where the field is named and where the flag is passed;
        /// both teach the same value.
        const MARKERS: [&str; 2] = ["nodex_version", "check-version"];

        let pages = documentation_pages();
        let running =
            semver::Version::parse(env!("CARGO_PKG_VERSION")).expect("the crate version is SemVer");
        let mut refused: Vec<String> = Vec::new();
        for page in &pages {
            let text = std::fs::read_to_string(page).expect("a UTF-8 page");
            for (number, line) in text.lines().enumerate() {
                for marker in MARKERS {
                    for (at, _) in line.match_indices(marker) {
                        // The value is the literal the marker introduces —
                        // read only across the punctuation that can stand
                        // between them, so a prose mention never pairs with
                        // an unrelated quote further along the line.
                        let after = line[at + marker.len()..].trim_start_matches([' ', '=', '`']);
                        let Some(value) = after
                            .strip_prefix('"')
                            .and_then(|rest| rest.split_once('"'))
                            .map(|(value, _)| value)
                        else {
                            continue;
                        };
                        // `<semver-req>` names the shape rather than a
                        // requirement, and reads as one by its brackets.
                        if value.starts_with('<') && value.ends_with('>') {
                            continue;
                        }
                        let requirement = semver::VersionReq::parse(value).unwrap_or_else(|e| {
                            panic!(
                                "{}:{} teaches `{value}`, which is not a SemVer requirement: {e}",
                                page.display(),
                                number + 1
                            )
                        });
                        if !requirement.matches(&running) {
                            refused.push(format!(
                                "{}:{} teaches `{value}`",
                                page.display(),
                                number + 1
                            ));
                        }
                    }
                }
            }
        }
        assert!(
            refused.is_empty(),
            "nodex {running} does not satisfy the pin its own documentation teaches: {}",
            refused.join(", ")
        );
    }

    /// Exhaustiveness guard, mirroring core's
    /// `rules_manifest_mirrors_registered_rules_exactly`: the commands
    /// manifest is derived from the same clap tree the binary parses,
    /// and the envelope-schema registry must biject with it — so the
    /// grammar manifest, the clap tree, and the typed-codegen contract
    /// are provably in lockstep. A new leaf cannot ship without its
    /// schema, and a removed leaf cannot leave a stale entry.
    #[test]
    fn every_cli_leaf_has_a_per_command_schema() {
        let manifest = commands::export::commands_manifest();
        assert!(
            !manifest.commands.is_empty(),
            "clap walk found no leaf commands"
        );

        // Each entry's schema key is exactly its dotted invocation path.
        for entry in &manifest.commands {
            assert_eq!(
                entry.schema,
                entry.path.join("."),
                "schema key must be the dotted path of {:?}",
                entry.path
            );
        }

        // Exact set equality, both directions: every leaf's schema is
        // registered, and every registered schema is a leaf's.
        let declared: BTreeSet<String> = manifest
            .commands
            .iter()
            .map(|entry| entry.schema.clone())
            .collect();
        let envelope = nodex_core::export_envelope_schema(false)
            .expect("the default emission form performs no inlining");
        let registered: BTreeSet<String> = envelope.per_command.keys().cloned().collect();
        assert_eq!(
            declared, registered,
            "commands manifest and per_command registry must biject; register new leaves in \
             nodex_core::export::per_command_schemas"
        );
    }

    /// Global flags are listed once, and a leaf lists every other flag an
    /// invocation of it may spell, a group's (`query --allow-stale`) included.
    #[test]
    fn the_commands_manifest_spells_each_leafs_flags() {
        let manifest = commands::export::commands_manifest();
        let leaf = |path: &[&str]| {
            manifest
                .commands
                .iter()
                .find(|entry| entry.path == path)
                .unwrap_or_else(|| panic!("no leaf {path:?}"))
        };
        let flag = |path: &[&str], long: &str| {
            leaf(path)
                .flags
                .iter()
                .find(|flag| flag.long.as_deref() == Some(long))
                .unwrap_or_else(|| panic!("{path:?} has no --{long}"))
                .clone()
        };

        assert!(
            manifest
                .global_flags
                .iter()
                .any(|flag| flag.short.as_deref() == Some("C") && flag.takes_value)
        );
        let content = flag(&["check"], "content");
        assert!(content.takes_value && content.repeatable && !content.required);
        assert!(flag(&["scaffold"], "kind").required);
        assert!(!flag(&["rename"], "dry-run").takes_value);
        flag(&["query", "nodes"], "allow-stale");
        assert!(
            manifest
                .commands
                .iter()
                .flat_map(|entry| &entry.flags)
                .all(|flag| flag.long.as_deref() != Some("pretty")),
            "a global flag is not repeated on a leaf"
        );
    }
}
