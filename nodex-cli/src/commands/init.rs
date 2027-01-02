use anyhow::Result;
use std::path::Path;

use nodex_core::command_result::InitResult;
use nodex_core::error::Error as CoreError;

use crate::format::{Envelope, print_json};

const DEFAULT_CONFIG: &str = r#"# Which nodex may write here: outside the range, reads warn and writes refuse.
# [meta]
# nodex_version = "__VERSION_PIN__"

[scope]
include = ["**/*.md"]
exclude = []
# A dot-prefixed path is read only where a pattern names it: `.claude/**/*.md`.
# A pattern that matches nothing is reported. Where that is expected, say so,
# here or on an entry of [[identity.kind_rules]], [[identity.id_rules]] or of
# the [[rules.naming]] below:
# include = ["docs/**/*.md", { glob = "specs/**/*.md", may_be_empty = true }]
# Directory names never entered, at any depth (default shown).
# prune_dirs = ["node_modules", "__pycache__", "target", ".git", ".venv"]
# Read directories behind a symlink too. `nodex build` names those left out in
# `unfollowed_paths`, and a document reachable under two paths in `aliased_paths`.
# follow_symlinks = false

# Files that are not documents and cite them: code, agent instructions,
# workflows. A citation is a document's id, or its path from the project root
# or, opening `./` or `../`, from the file itself, standing as a whole word. A
# bare file name is none: a document at the root is `./NAME.md` from a file
# there and `../NAME.md` from one in `src/`.
# As in [scope], `**` passes over dot-prefixed paths. Unlike a document, a file
# git ignores is not read.
# `query backlinks` and `query node` list them, one keeps a document from being
# an orphan, and `removed_citation` reports those a removal or a move breaks.
# Of a document read here too, the paths it writes as text are listed and count
# against an orphan; its links are references already.
# `rename` rewrites the path of the document it moves in them, so exclude text
# that has to keep the path of its day: a changelog, an applied migration.
# [citations]
# include = ["src/**", "AGENTS.md", ".claude/**/*.md"]
# exclude = ["**/fixtures/**"]

# "generic" is what a document no kind rule matches becomes, so it stays. The
# others are the ones the examples below use.
[kinds]
allowed = ["adr", "generic", "guide", "readme", "runbook"]

[statuses]
allowed = ["active", "superseded", "archived", "deprecated", "abandoned"]
terminal = ["superseded", "archived", "deprecated", "abandoned"]
# What a document that declares no status has (default: the first allowed).
# initial = "active"

# The first matching rule decides, for kinds and for ids.
# [[identity.kind_rules]]
# glob = "docs/decisions/**"
# kind = "adr"

[[identity.id_rules]]
kind = "*"
template = "{kind}-{path_slug}"

# Where `nodex scaffold` puts a new document of each kind. {stem} is the title
# as a file name, numbered where [[rules.naming]] is sequential; {slug} is the
# title alone, for a directory.
[scaffold.paths]
generic = "{stem}.md"
# adr = "docs/decisions/{stem}.md"
# guide = "docs/guides/{slug}/guide.md"

[schema]
# Fields every document must author; an empty value counts as missing.
# required = ["created", "owner"]
# nodex infers id, title, kind and status where a document leaves them out.
# These have to be written.
# require_explicit = ["id", "kind", "status"]
# Types and values of the project's own fields: string, integer, bool, date.
# types = { sprint = "integer" }
# enums = { priority = ["low", "medium", "high"] }
# Report a key neither nodex nor this section declares, such as `relatd:`.
# mode = "strict"
cross_field = [
  { when = "status=superseded", require = "superseded_by" },
  # { when = "status in {superseded,archived}", require = "superseded_by" },
  # { when = "owner exists", require = "reviewed" },
  # { when = "reviewed not_exists", require = "owner" },
]

# Added to the above for documents of these kinds, along with the fields they
# must not carry.
# [[schema.overrides]]
# kinds = ["adr"]
# required = ["decision_date"]
# types = { decision_date = "date" }
# enums = { impact = ["low", "high"] }
# forbidden = ["covers"]

[rules]
severity = { unresolved_reference = "error" }
# Make every warning rule `severity` does not name an error, those a later
# nodex adds included. Policy rows and external rules keep their own.
# default_severity = "error"
# The commit the locks below compare with. "HEAD" refuses a change until it is
# committed and passes it after, so CI passes `--baseline` an older commit.
immutable_baseline = "HEAD"
# Relations that may not form a cycle.
# acyclic_relations = ["implements"]

# File names. `sequential` reports a gap in the numbering, `unique` a number
# used twice.
# [[rules.naming]]
# glob = "docs/decisions/**"
# pattern = "^\\d{4}-[a-z0-9-]+\\.md$"
# sequential = true
# unique = true

# Locks, one block per policy; a finding is `frontmatter_immutable/<name>` or
# `body_immutable/<name>`. `trigger` says when a document is locked: "terminal"
# (default) once its status is terminal, "status" at the `statuses` the block
# lists, "creation" once it is committed. The edit that brings a document into
# the lock may still set what it holds. An edit of `status` lifts the first two
# where no [[statuses.flow]] governs the kind.
#
# Every rule for a kind reads `kind`, so a document keeps the one it began with.
# [[rules.frontmatter_immutable]]
# name = "identity"
# fields = ["kind"]
# trigger = "creation"
#
# [[rules.frontmatter_immutable]]
# name = "supersession"
# fields = ["superseded_by"]
#
# [[rules.frontmatter_immutable]]
# name = "published-guide"
# fields = ["owner"]
# kinds = ["guide"]
# trigger = "status"
# statuses = ["active"]
#
# "frozen" refuses any edit of the body, "append_only" any but text added at
# its end. Two branches that both append are joined by a rebase: a merge puts
# the text of one before the other's.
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

# A rule a program of the project judges: it gets the documents of `kinds` as
# JSON on stdin and answers its findings on stdout, reported as
# `external/<name>`. `check`, `query issues` and, at severity "error", every
# write run it, and one that fails refuses the command. Read these before
# running nodex in a repository you do not trust.
# [[rules.external]]
# name = "adr-outline"
# command = ["python3", "tools/adr-outline.py"]
# kinds = ["adr"]
# severity = "error"

# Which link targets are documents, and whether `[[target]]` in the body is a
# link. While it is not, it is text: `check` passes a target that does not
# exist, and `rename` leaves one that moved.
# [parser]
# extensions = [".md"]
# wikilink_enabled = false

# A citation in the project's own syntax: one capture group, and the relation a
# match becomes. `code_spans` also reads an inline code span the pattern matches
# as a whole, so that `adr-001` in backticks can be a reference.
# [[parser.link_patterns]]
# pattern = '''@ref:([\w-]+)'''
# relation = "references"
# code_spans = false

[detection]
# Days after its `reviewed:` date a document is due for review. One without the
# date is never reported.
stale_days = 180
# Days after `created:` a document may stand with nothing pointing at it. Above
# 0, a commit that adds one passes and an unrelated later run reports it.
orphan_grace_days = 0
# Kinds nothing is expected to point at. `orphan_ok: true` in its frontmatter
# exempts one document.
# orphan_ok_kinds = ["readme"]
# Kinds that cite superseded documents on purpose, such as an index of decisions.
# superseded_reference_ok_kinds = ["readme"]
# Report a document when more commits than this changed what it points at since
# its `reviewed` date. Needs a git work tree.
# git_drift_threshold = 5
# git_drift_relations = ["references", "implements", "covers"]

# How much an unresolved reference matters. The first matching row decides, so
# put a narrow row before a broad one; `rules.severity.unresolved_reference`
# holds for what no row matches. Declaring a row drops the default one, shown
# last. A row needs `name`, `cause` and `severity`; the rest narrow it.
#   cause            missing, id_not_found, target_unparsed, decomposed,
#                    excluded_from_scope, escapes_source, absolute
#   severity         "error" fails `check`, "warning" is listed by it, and "info"
#                    only by `query issues --info`
#   relations        the relation of the reference, `superseded_by` included
#   glob             the id, or the path from the project root, it looks for
#   source_kinds     the kind of the document that holds the reference
#   source_statuses  its status
#   history          "recorded" for a target that was a document in some commit,
#                    "unrecorded" for any other, a removed code file included; for
#                    `missing` and `id_not_found`
#   rename           "keep" has `nodex rename` leave the reference as written,
#                    for a record that keeps the path of its day; for `missing`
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
# Where `graph.json`, `GRAPH.md` and the caches go. nodex has git ignore the
# directory it makes; for one already there, that is yours to do.
dir = "_index"

# `nodex report`
[report]
title = "Document Graph"
god_node_display_limit = 10
orphan_display_limit = 20
stale_display_limit = 20

# `nodex query similar`: how much a shared title word, tag or neighbour counts,
# and the title words that count for nothing.
# [similarity]
# default_limit = 10
# weights = { title = 0.4, tags = 0.2, linked = 0.2 }
# title_stop_words = ["the","a","an","and","or","of","to","for","in","on","with","is","are","be","by","as","at","from"]

# `nodex query search`: a document's score is the sum over the fields that hold
# a word asked for, each by the share of the words it holds.
# [search]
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
