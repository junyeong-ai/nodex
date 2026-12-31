use anyhow::Result;
use std::path::Path;

use nodex_core::command_result::InitResult;
use nodex_core::error::Error as CoreError;

use crate::format::{Envelope, print_json};

const DEFAULT_CONFIG: &str = r#"# [meta]
# # Binary-compatibility pin: when the running binary is outside the
# # SemVer requirement, read commands still run (attaching a warning)
# # while document-writing commands refuse with VERSION_MISMATCH.
# # Recommended once the project's tooling is on a stable minor —
# # contributors and CI catch a mismatched binary before it writes
# # frontmatter the project can't read back.
# nodex_version = "__VERSION_PIN__"

[scope]
include = ["**/*.md"]
exclude = []
# Dot-prefixed files and directories (`.draft.md`, `.archive/`,
# `.claude/`, …) are skipped by default — same convention as
# `ripgrep` / `fd` / `git`. An include pattern that literally names a
# dotted segment opts that hidden path in (e.g. `.claude/**/*.md`).
# An entry matching nothing is reported, since a typo'd path would
# otherwise validate green over a corpus nobody read. Where an area is
# empty on purpose — a specs directory between milestones — say so at
# the declaration and the report goes quiet for that one only:
# include = ["docs/**/*.md", { glob = "specs/**/*.md", may_be_empty = true }]
# The same field is accepted on exclude entries — an exclude that keeps
# nothing out is reported too — and on [[identity.kind_rules]] and
# [[identity.id_rules]] entries.
# Directory basenames pruned from the walk at any depth (default shown).
# Tune for your stack; an empty list prunes nothing.
# prune_dirs = ["node_modules", "__pycache__", "target", ".git", ".venv"]
# A directory reached through a symlink is not descended (default),
# which keeps the path space a tree so every path-keyed rule has one
# path per document; each undescended link is named in the build's
# `unfollowed_paths`. Turn it on for documents that live behind a link
# — every extra name a document is then reachable under is reported in
# `aliased_paths` beside the one in use.
# follow_symlinks = false

# Files that are not documents and cite them: code, agent instructions,
# workflows. A citation is a document's id, or its path from the project root
# or, opening `./` or `../`, from the file itself, standing as a whole word. A
# bare file name is none: name a document at the root `./NAME.md`.
# As in [scope], `**` passes over dot-prefixed paths, so name them: `.github/**`.
# A file git ignores is not read.
# `query backlinks` and `query node` list them, one keeps a document from being
# an orphan, and `removed_citation` reports those a removal or a move breaks.
# Of a document read here too, the paths it writes as text are listed and count
# against an orphan; its links are references already.
# `rename` rewrites the path of the document it moves in them, so exclude text
# that has to keep the path of its day: a changelog, an applied migration.
# [citations]
# include = ["src/**", "AGENTS.md", ".claude/**/*.md"]
# exclude = ["**/fixtures/**"]

# Carries every kind the commented examples below illustrate with — the
# `adr` a project locks and gives a lifecycle, the `runbook` whose history
# grows but is not rewritten. An example naming a kind this list does not
# is one the loader would refuse the moment it was uncommented.
[kinds]
allowed = ["adr", "generic", "guide", "readme", "runbook"]

[statuses]
allowed = ["active", "superseded", "archived", "deprecated", "abandoned"]
terminal = ["superseded", "archived", "deprecated", "abandoned"]

# Kind inference rules (first match wins)
# [[identity.kind_rules]]
# glob = "docs/decisions/**"
# kind = "adr"

# ID template rules
[[identity.id_rules]]
kind = "*"
template = "{kind}-{path_slug}"

[scaffold.paths]
generic = "{stem}.md"
# adr = "docs/decisions/{stem}.md"
# Paths are independent of classification globs. Use {slug} in a directory
# and {stem} for a filename with optional configured sequence numbering.
# guide = "docs/guides/{slug}/guide.md"

[schema]
# Fields every document must author; an empty value (`""`, `[]`) counts as
# missing. id / title / kind / status / orphan_ok are resolved by the parser
# for every document (identity rules, H1 fallback, the [[statuses.flow]]
# initial of a governed kind, else statuses.initial) — listing them here is
# rejected at load.
# required = ["created", "owner"]
#
# `mode = "lenient"` (default) lets undeclared frontmatter keys land in
# `attrs`. Switch to `"strict"` to surface typos like `relatd:` as
# `unknown_field` violations — every key must be built-in or declared
# in `types` / `enums` / `required` / `cross_field` (global + override)
# or an override's `forbidden`.
# mode = "strict"
#
# The inferrable built-ins a document must author rather than inherit
# from a fallback. `required` cannot ask for these — the parser always
# resolves them — so this is how a project says the resolved value is
# not good enough; an inferred one reds `check` via `explicit_field`.
# `orphan_ok` is refused: a bool is structurally always present.
# require_explicit = ["id", "kind"]
#
# Global cross-field constraint: every superseded document must declare
# its successor. Integrity rules live in config, so projects can
# see — and override — exactly what is enforced.
cross_field = [
  { when = "status=superseded", require = "superseded_by" },
  # { when = "status in {superseded,archived}", require = "superseded_by" },
  # { when = "owner exists", require = "reviewed" },
  # { when = "reviewed not_exists", require = "owner" },
]

# Per-kind schema enforcement. Overrides merge on top of the globals
# above: `required` is unioned with the global list (an override adds
# per-kind fields, never drops a global one), and `types` / `enums` /
# `cross_field` accumulate the same way. `forbidden` exists only here:
# the fields a document of these kinds must not carry. Each sub-block is
# opt-in; omit what you don't need.
#
# Override enum values must be a subset of the global allowed lists
# (`kinds.allowed` / `statuses.allowed`); `Config::load` rejects
# mismatches at startup. Lifecycle targets are validated at the write
# seam instead — `lifecycle set` / `supersede` refuse a status the
# document's kind doesn't allow, so a project only declares the
# statuses it actually uses.
#
# [[schema.overrides]]
# kinds = ["adr"]
# required = ["decision_date"]   # added on top of the global required set
# types = { decision_date = "date" }
# enums = { priority = ["low", "medium", "high"] }
# forbidden = ["covers"]         # a decision record does not describe live code

[rules]
severity = { unresolved_reference = "error" }
# Uncomment to make every warning rule `severity` does not name an error,
# so `check` fails on a rule a nodex upgrade adds until it is placed here.
# Policy rows and external blocks keep the severity they declare.
# default_severity = "error"
# Ref that `nodex check` diffs against when `--since` is omitted, so the
# diff-aware immutability rules below are enforced by default (against
# the last commit) instead of only when a ref is passed. Set to a branch
# (e.g. "origin/main") in CI to check a whole branch; clear it to make
# immutability opt-in per command.
immutable_baseline = "HEAD"

# Relations whose edge graph must stay acyclic (a cycle is reported at
# Error severity). Every entry must be a known relation — built-in or
# declared via [[parser.link_patterns]]; an empty list is rejected.
# acyclic_relations = ["implements"]

# Filename / numbering checks (opt-in per glob).
# [[rules.naming]]
# glob = "docs/decisions/**"
# pattern = "^\\d{4}-[a-z0-9-]+\\.md$"
# sequential = true
# unique = true

# Diff-aware frontmatter lock — one block per locking policy, so what a
# project freezes from the first commit, what it freezes once a record is
# finished with, and what it freezes for one kind at one status are three
# declarations rather than one compromise.
# Enforced against `immutable_baseline` by default (or an explicit
# `--since`). Violations carry
# `rule_id = "frontmatter_immutable/<name>"`; `Config::load` rejects
# duplicate names so violation ids stay distinguishable.
#
# `trigger` picks when the lock engages, and both lock families read
# the same word: "terminal" (default) locks once status is terminal;
# "status" locks at the statuses the block names in `statuses` — the
# acceptance boundary, for a record editable while it is a draft and
# fixed once the project has adopted it; "creation" locks as soon as a
# prior committed snapshot exists, regardless of status. Whichever it
# is, the write that first arms the lock may set what the block locks
# in that same edit.
#
# Which lifecycle a record answers to, settled by the commit that
# creates it: every kind-scoped rule reads `kind` first, and a lock at
# terminal would settle it only once the record is finished with.
# [[rules.frontmatter_immutable]]
# name = "identity"
# fields = ["kind"]
# trigger = "creation"
#
# What superseded a record does not move once the record is finished
# with — and the write that supersedes it sets both in one edit.
# [[rules.frontmatter_immutable]]
# name = "supersession"
# fields = ["superseded_by"]
#
# Frozen from the status the project publishes at, for one kind only.
# [[rules.frontmatter_immutable]]
# name = "published-guide"
# fields = ["owner"]
# kinds = ["guide"]
# trigger = "status"
# statuses = ["active"]

# Diff-aware body lock — one block per locking policy so a project
# can freeze some kinds outright while permitting append-only growth
# on others. Enforced against `immutable_baseline` by default (or an
# explicit `--since`). `mode = "frozen"` rejects any body edit;
# `mode = "append_only"` requires the locked body to remain a prefix
# of the new body (suits log-shaped documents).
# `trigger` and `statuses` read as they do above: "creation" here is
# the immutable-from-day-one contract for ADR-style records, where
# frontmatter (including `status`) stays editable for supersession.
# Violations carry `rule_id = "body_immutable/<name>"`; `Config::load`
# rejects duplicate names so violation ids stay distinguishable.
#
# [[rules.body_immutable]]
# name = "adr-decisions"
# mode = "frozen"
# trigger = "creation"
# kinds = ["adr"]
#
# [[rules.body_immutable]]
# name = "runbook-history"
# mode = "append_only"
# kinds = ["runbook"]

# A rule the project judges with a program of its own, one block per
# program. `check`, `query issues` and, at error severity, every write
# hand it the documents of `kinds` as JSON on stdin and read its findings
# from stdout. Violations carry `rule_id = "external/<name>"`, and a
# program that fails refuses the command. nodex runs whatever this
# declares: read it before running nodex in a repository you do not trust.
#
# [[rules.external]]
# name = "adr-outline"
# command = ["python3", "tools/adr-outline.py"]   # runs in the project root
# kinds = ["adr"]
# # severity = "warning"   # default "error"

# [parser]
# # Which link targets count as documents. Entries carry the leading dot.
# extensions = [".md"]
# # `[[wikilink]]` body syntax, off by default.
# wikilink_enabled = false
#
# # Extraction for a corpus that cites in its own syntax. Exactly one
# # capture group, plus the relation the match becomes. The built-ins
# # whose resolution is fixed in code are refused here — path-only
# # `covers` and id-only `supersedes` / `implements` / `related`;
# # `references` is legal. `code_spans` additionally reads an inline
# # code span whose *entire* content the pattern matches, so a corpus
# # writing ids as `adr-001` is reachable as edges and `retarget`
# # repoints them.
# [[parser.link_patterns]]
# pattern = '''@ref:([\w-]+)'''
# relation = "references"
# code_spans = false

[detection]
stale_days = 180
# Days after `created:` a document may stand with nothing pointing at it. Above
# 0, a commit that adds one passes and an unrelated later run reports it.
orphan_grace_days = 0
# Kinds whose nodes are leaf-by-design and never expected to have inbound
# edges (entry-point skills, package READMEs, runbooks). Listed kinds are
# skipped by orphan detection wholesale; the per-node `orphan_ok: true`
# escape hatch remains for one-off exceptions inside tracked kinds. Every
# entry must also appear in `kinds.allowed` — `Config::load` rejects typos.
# orphan_ok_kinds = ["readme"]
# Kinds whose documents cite superseded documents by design — an ADR
# index, a decision log. `superseded_reference` does not ask them to
# repoint those citations. Every entry must also appear in `kinds.allowed`.
# superseded_reference_ok_kinds = ["readme"]

# Git-aware drift signal (opt-in). When set, `check` and `query issues`
# look at how many commits touched a node's referenced files since its
# `reviewed` date and surface high counts as maintenance signals / warnings.
# Requires `git` on PATH and a git work tree holding the project;
# without them every command that loads this config refuses. Every
# `git_drift_relations` entry must be a known relation, threshold set
# or not.
# git_drift_threshold = 5
# Which relations carry the measurement (default shown).
# git_drift_relations = ["references", "implements", "covers"]

# Unresolved-reference policy — ordered, first match wins. Each row
# maps a typed cause (id_not_found | missing | target_unparsed |
# excluded_from_scope | escapes_source | absolute) to a severity:
# "error" and "warning" register `unresolved_reference/<name>` check
# findings, counted once through their violation category in `query issues`.
# Errors fail `check`; warnings do not. "info" reports outside `total`
# under the policy row's name. Unmatched references use the registered
# `unresolved_reference` rule; this starter promotes it to error.
#
# Optional axes narrow a row. `relations` picks which relation the
# edge carries (omitted = every one) — the axis that tells a structural
# edge from a prose citation when both name the same dead id, and the
# only place `superseded_by` is nameable, since a resolved successor
# reference is materialised as a `supersedes` edge. `glob` matches the
# names the resolution sought: the node id for an id relation, the
# normalized root-relative candidates for a document reference, so
# `../docs/x.md` written from `designs/a.md` matches `docs/**`. It is
# refused at load on `escapes_source` / `absolute`, which are refused
# before anything is looked up. `source_kinds` and `source_statuses` select
# the kind and status of the document holding the reference, so a settled
# record can keep a citation a living document may not. `history` (on
# `missing` / `id_not_found`) tells a removed document from a name no
# document carried, and needs the whole git history. `rename = "keep"` (on
# `missing`, below `error`) has `nodex rename` leave a reference the row would
# claim as it is written, for a record that keeps the path of its day; without
# it every reference follows the move.
#
# A row the earlier rows already claim is refused at load — first match
# wins, so it could never fire, and an error row that never fires
# reports a clean gate over what it was declared to catch. Declare the
# narrow rows before the broad ones. Declaring the table replaces the
# default row below; re-declare it to keep it.
#
# [[detection.unresolved_policy]]
# name = "dead-successor"
# cause = "id_not_found"
# relations = ["superseded_by"]
# severity = "error"
#
# [[detection.unresolved_policy]]
# name = "excluded_target"
# cause = "excluded_from_scope"
# severity = "info"

[output]
dir = "_index"

[report]
title = "Document Graph"
god_node_display_limit = 10
orphan_display_limit = 20
stale_display_limit = 20

# [similarity]
# # Compare title-token, tag and graph-neighbour Jaccard overlap.
# # Only positive-overlap candidates are returned; readers decide meaning.
# default_limit = 10
# weights = { title = 0.4, tags = 0.2, linked = 0.2 }
# # Tokens excluded from titles; an empty list keeps every token.
# title_stop_words = ["the","a","an","and","or","of","to","for","in","on","with","is","are","be","by","as","at","from"]

# [search]
# # Keyword ranking for `nodex query search`. A node's score is the sum
# # of the fields it matched — additive rather than renormalised, so a
# # node matching on both id and title outranks one matching on either.
# # `id` and `title` each carry an exact and a partial (substring) tier,
# # which puts the exact-over-partial preference in config instead of a
# # constant. Every entry reports the per-field breakdown that produced
# # its score.
# weights = { id_exact = 3.0, id_partial = 1.5, title_exact = 2.5, title_partial = 1.0, tag = 0.5 }
"#;

/// The SemVer pin example for the running binary: same-minor for 0.x
/// (where minor bumps are breaking) and same-major from 1.0 on. Derived
/// from the binary version so the generated template can never point at
/// a stale release.
fn compatible_version_pin(version: &str) -> String {
    let mut parts = version.split('.');
    let major: u64 = parts
        .next()
        .and_then(|p| p.parse().ok())
        .expect("CARGO_PKG_VERSION has a numeric major");
    let minor: u64 = parts
        .next()
        .and_then(|p| p.parse().ok())
        .expect("CARGO_PKG_VERSION has a numeric minor");
    if major == 0 {
        format!(">={major}.{minor}, <{major}.{next}", next = minor + 1)
    } else {
        format!(">={major}.{minor}, <{next}", next = major + 1)
    }
}

pub fn run(root: &Path, pretty: bool) -> Result<()> {
    let config_path = root.join(nodex_core::CONFIG_FILE);
    if config_path.exists() {
        return Err(CoreError::Exists(config_path).into());
    }

    let config = DEFAULT_CONFIG.replace(
        "__VERSION_PIN__",
        &compatible_version_pin(env!("CARGO_PKG_VERSION")),
    );
    nodex_core::path_guard::write_atomic_in_root(root, &config_path, &config)?;

    print_json(
        &Envelope::success(InitResult {
            path: nodex_core::path_guard::forward_string(&config_path),
        }),
        pretty,
    );

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn version_pin_tracks_the_running_binary() {
        assert_eq!(compatible_version_pin("0.15.0"), ">=0.15, <0.16");
        assert_eq!(compatible_version_pin("1.2.3"), ">=1.2, <2");
        // The shipped template always carries the live binary's pin —
        // never a hardcoded release that can go stale.
        assert!(!DEFAULT_CONFIG.contains(">=0."));
        assert!(DEFAULT_CONFIG.contains("__VERSION_PIN__"));
    }
}
