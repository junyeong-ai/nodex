# nodex — `nodex.toml` reference

Read this when authoring or debugging a config. `nodex init` writes an annotated starter, which documents `[similarity]` and `[search]` key by key and lists `[report]`'s defaults; [minimal-config.toml](minimal-config.toml), beside this file, is a worked minimal example. `nodex export config` and `nodex export rules` show what the project actually resolved to.

## Contents

- [Load-time rejections](#load-time-rejections)
- [Identity](#identity) and [scope](#scope)
- [Frontmatter relations](#frontmatter-relations) and [body links](#body-links)
- [Schema rules](#schema-rules), [built-in rules](#built-in-rule-ids), [vocabulary](#vocabulary-rules) and [external rules](#external-rules)
- [Diff-aware rules and locks](#diff-aware-rules): [triggers](#triggers), [naming the baseline for one run](#naming-the-baseline-for-one-run) and [identity scoping](#locks-are-identity-scoped)
- [Status flow](#status-flow)
- [Rule severity](#rule-severity) and [unresolved references](#unresolved-reference-policy)
- [Detection thresholds](#detection-thresholds) and [git measurement](#git-measurement)
- [Creation paths](#creation-paths)

## Load-time rejections

Each of these is a real `CONFIG_ERROR` at load, not a silent no-op:

- `schema.types` values are `string | integer | bool | date` only, and only project keys take one — every built-in field (`reviewed`, `owner`, `tags`, `related`, …) is typed by the parser and refused.
- `identity.id_rules` templates take `{kind}`, `{stem}`, `{parent}` and `{path_slug}`; any other placeholder is refused.
- `schema.required` takes authored fields only — `id` / `title` / `kind` / `status` / `orphan_ok` are parser-resolved and refused.
- `schema.enums` values are string arrays; a bare TOML integer is rejected. Quote numeric vocabulary: `["1", "2"]`.
- `default_limit` sits under `[similarity]`, not `[similarity.weights]`.
- `parser.extensions` entries carry the leading dot.
- `[[annotations]]` patterns need a named capture matching `key`.
- Narrowing `statuses.allowed` means declaring `statuses.terminal` too — every terminal status must stay allowed.
- `[[statuses.flow]]`, when declared, answers for the statuses it **names** — its entry point, its keys, its targets: no way out of a terminal one, a way out of every other unless its transitions are declared empty, all reachable from the entry point, and each admitted by every kind the flow governs. Separately, a status no flow names and no ungoverned kind may hold is refused as vocabulary nothing could carry.
- A `kinds` entry on any per-block rule must be in `kinds.allowed`, so a typo can never become a silent never-fire.
- A `[[rules.external]]` block needs a unique `name` and a program as `command`'s first entry; `rules.severity` cannot name an external rule, whose block owns its severity.
- `kinds.allowed` must include `generic`, the kind of a document that neither authors `kind:` nor matches an `identity.kind_rules` glob.
- `rules.acyclic_relations` must name known relations and cannot be empty; `[[annotations]]` names must be unique; two `parser.link_patterns` blocks with the same `pattern` and `relation` are refused.
- `statuses.initial` must be one of `statuses.allowed`; `meta.nodex_version` must parse as a SemVer requirement.
- `scope.prune_dirs` entries are plain directory basenames: no empty entry, no path separator, no glob.
- `similarity.weights` and `search.weights` must be finite and non-negative, with at least one positive component; `similarity.default_limit` and the `[report]` display limits must be at least 1.
- `schema.require_explicit` refuses `orphan_ok`: a boolean is always present, so authored and inferred cannot differ.

With `parser.wikilink_enabled = true`, a `[[...]]`-shaped annotation marker is **also** parsed as a wikilink and surfaces as an unresolved edge in `query issues`. Use a non-bracket marker syntax if you want annotations only.

An annotation pattern reads every line outside a code block, inline code included, so a corpus may write its markers as code (`` `[PROMOTES: x]` ``). To keep an example of its own syntax from declaring a marker, anchor the pattern where examples do not stand: the `superseded-ok` block in the `nodex init` template reads a marker only on a line starting with `<!--`, so the syntax shown in inline code declares nothing.

## Identity

An authored `kind:` or `id:` takes precedence; otherwise `identity.kind_rules` and `identity.id_rules` are tried in declaration order and the first match wins, so declare the narrow globs before the broad ones. Each `id_rules` entry names the `kind` it applies to, `"*"` for any kind, so a `"*"` rule declared before a narrower one takes its documents first. A document no kind rule classifies is `generic`, and one no id rule names takes the inferred id `{kind}-{path_slug}`. An inferred id changes when its path or the template changes, so give a record whose identity must survive a move an explicit `id:`, or move it with `nodex rename`, which anchors it.

A kind or id rule whose every path earlier rules select, for every kind it applies to, could never apply and is **refused at load**, naming the rules that cover it. Covering compares the paths the globs select, not their spelling: `docs/**` covers `docs/adr/*.md`, two earlier globs can cover one between them, and `docs/adr/0*.md` covers nothing beyond the paths it matches, however the documents are named today.

## Scope

`scope.include` / `scope.exclude` are glob lists over document paths, each entry written bare or as a table:

```toml
[scope]
include = ["docs/**/*.md", { glob = "specs/**/*.md", may_be_empty = true }]
```

An `include` that matches no file, and an `exclude` that keeps out nothing the includes select, are reported (`scope_coverage`).

`may_be_empty` — also accepted on `scope.exclude` entries, `[[identity.kind_rules]]`, `[[identity.id_rules]]` and `[[scope.conditional_exclude]]` — says that selecting nothing is expected, so a declared area that is idle between milestones stops emitting a `scope_coverage` warning on every command. It is read by the disclosure only, never by the walk. It silences that declaration's own report and nothing else — not a sibling's, not the unclassified-document report, not an undescended symlink, and not a scan that read *nothing at all*, which is a fact about the project rather than about a pattern.

`scope.prune_dirs` names directory basenames pruned at any depth (default `["node_modules", "__pycache__", "target", ".git", ".venv"]`; an empty list disables basename pruning).

The walk skips directories outside every include's literal prefix and uses recursive `/**` exclusions to skip subtrees only when globset's compiled pattern proves every descendant is excluded. Thus `exclude = ["_*/**"]` skips matching root subtrees. `exclude = ["docs/private"]` matches only the directory's own path, so it excludes no document beneath it, and a leading `!` is a literal rather than a negation; write `docs/private/**`, which both excludes and prunes the subtree. Scan diagnostics describe entries reached by this walk; they do not inventory skipped subtrees.

Dot-prefixed paths (`.draft.md`, `.archive/`, `.claude/`) are skipped unless an include pattern **requires** the dot at that position. `.claude/**/*.md` opts `.claude` in, as do the spellings globset treats as the same literal (`\.claude`, `[.]claude`) and a pattern that can only match a hidden entry (`.*/**/*.md`). A wildcard that merely *matches* one (`**/*.md`, `?claude/**`) does not. Dot-prefixed trees stay caught by the hidden-path guard regardless of `prune_dirs`.

A directory reached through a **symlink** is not descended unless `scope.follow_symlinks = true`. The default matches `git` / `ripgrep` / `fd` / `find` and keeps the path space a tree, so every path-keyed rule (`include`, `exclude`, a `conditional_exclude` `parent_glob`, an `identity` glob) has exactly one path to key on. Each undescended link the walk reaches is named in the build's `unfollowed_paths`.

Turn it on for a project whose documents live behind a link — a vendored tree linked into `docs/`. The scan then admits every name a document is reachable under, keeps one document per directory entry, and reports it under the smallest admitted name, at a traversal cost that grows with nested links. Each unused name appears in `aliased_paths` paired with the name in use, and a writing command naming an unused one is refused with the path to use instead. A symlink to a *file* is read wherever it points either way.

`[[scope.conditional_exclude]]` drops the sub-artifacts a terminal parent governs: `parent_glob` selects the parent, `child_glob` selects which paths are derivative, `condition = "status_terminal"`. Only `child_glob` matches are excluded. The dropped paths are reported on the build result, and both the write that makes the parent terminal and the `check --content` gate that previews it name them as `document_evicted`, a document that never parsed included: dropping it takes its `parse_failure` along, so the write can turn a red `check` green. The advisory never refuses the write. A reference into a dropped document becomes `excluded_from_scope`, `info` under the default policy; a project whose `[[detection.unresolved_policy]]` makes that cause an error has the write refused (`CONTENT_VIOLATIONS`).

The unit is the parent's **directory subtree**, not the individual record. Nothing pairs a child with one parent by name, so in a flat directory of records — `parent_glob = "docs/adr/*.md"`, `child_glob = "docs/adr/*.notes.md"` — superseding one ADR drops the other ADRs' notes too, live ones included.

Note what that `parent_glob` also says: `docs/adr/*.md` matches `0001.notes.md` as readily as `0001.md`, so every notes file is a record this rule may read a status from. A notes file that is *itself* terminal is therefore one of the parents, and parents are kept — superseding an ADR together with its notes leaves those notes graphed while the live ADRs' notes leave. The build names both halves: the departures under `conditionally_excluded`, and the spared ones under `conditionally_kept`. The rule has no other way to tell a record from a derivative, and a `child_glob = "**/*"` project depends on the parent being kept.

`parent_glob` cannot tell a record from its derivatives by name. A wildcard reaches through a dot (`docs/adr/[0-9]*.md` still matches `0001.notes.md`); the forms that do separate them — a fixed width, an alternation over the widths in use, a negated class such as `*[!s].md` — each rest on a naming accident the next document can break; and a leading `!` is a literal, so `!docs/adr/*.notes.md` selects nothing (the build reports it). Give each record its own directory when you need per-record eviction: there the subtree is the record and the rule is exact.

Several rules compose as a union, and the order they are declared in does not change the result: each contributes the paths it drops, and each keeps only the parents *it* read a status from. A document some other rule calls a parent is an ordinary candidate here.

`document_evicted` reports a **delta** — what this write removes from the project — so in that flat directory the *first* archive names every ADR's notes at once, and every later archive says nothing, because there is nothing left to remove. That is the same warning going quiet, not a missing one: the standing answer to "what is on disk but outside the project" is the build's `conditionally_excluded`.

## Frontmatter relations

```toml
[[parser.frontmatter_relations]]
field = "sources"
relation = "derived_from" # optional; defaults to field
retarget = "keep"        # required: keep | repoint
```

A string or list of strings authors directed edges to exact node IDs. There is no path lookup or extension fallback. Declare one direction: `query backlinks` and `query dependents` answer the reverse without a second authored field. Malformed values produce `field_parse`; declared fields leave `attrs` and appear as normalized lists under the node's `frontmatter_relations`, keyed by field. `query nodes --fields sources` and annotation frontmatter projections expose the authored field name.

Fields use ASCII letters, digits, `_` and `-` and must round-trip as plain YAML string keys; numeric/boolean keys and built-in or structural names are refused. Relation names must be unique, trim-stable, non-empty and contain no control characters or comma. Built-in relation names and names produced by body patterns are reserved. Multiple declarations cannot share a field or relation.

Declared fields participate in `required`, `forbidden`, strict mode, collection presence predicates and frontmatter locks. Their types are parser-owned: do not redeclare them in `schema.types` or scalar enums, or compare them with scalar `equals` / `in` predicates. Use `exists` / `not_exists` in schema predicates and `query nodes --missing <field>` for missing values. CLI `--where` scalar equality also rejects relation collections; use relation-filtered graph queries to find linked documents. Cycle, drift, unresolved-policy and query relation filters accept their relation names. Source field and graph relation may differ.

`keep` leaves the field's target unchanged during retarget and emits `reference_kept`; `repoint` uses the normal guarded rewrite. Retarget policy applies only to that field, independently of body links, locks and `superseded_reference`. Declare `detection.superseded_reference_ok_relations` for relations that intentionally name superseded records; unresolved targets remain checked. No relation changes lifecycle or implies transitivity.

## Body links

Standard markdown (`[text](path.md)`) by default. Wikilinks (`[[id]]`) opt in via `parser.wikilink_enabled = true`.

`parser.link_patterns` declares arbitrary syntaxes. Each block needs a `pattern` with **exactly one** capture group and a `relation`. Any relation name is legal except the built-ins with code-fixed resolution, which are rejected at load: `covers` (path-only) and `supersedes` / `superseded_by` / `implements` / `related` (id-resolved) are declared through their frontmatter fields only. `references` stays legal. A pattern cannot share a relation name with a declared frontmatter relation.

A block may set `code_spans = true`: an inline code span whose **entire content** the pattern matches is then a citation on both the extraction and the rewriting side, so a corpus writing ids as `` `adr-001` `` is reachable as edges and `retarget` repoints them. A span is matched as its own text, so `^` / `$` mean the span and the backticks are never part of what the pattern sees; what the match leaves over is what keeps a span code (`` `just adr-tool` `` cites nothing). Code *blocks* stay opaque unconditionally. The field defaults off.

Markdown destinations are source-relative, including bare filenames; they do not fall through to root paths or node ids. Wikilinks and configured patterns use the root-path / source-relative / id lookup ladder with configured extension candidates. For graph syntax, `./` selects the source-relative frame. Empty and `.` segments normalize away, `..` resolves in the selected frame, and a leading `/` is refused with `cause: absolute`.

A Markdown destination is split into path, query and fragment before its path is decoded: a percent-encoded local filename resolves, an external scheme or a network-path reference (`//host/…`) is not a local edge, and `rename` keeps the query and fragment of a link it rewrites. Whether a fragment names an existing heading is not checked.

## Schema rules

`[schema].mode = "strict"` rejects any frontmatter key that is neither built-in nor declared by `parser.frontmatter_relations` or in `types` / `enums` / `required` / `cross_field` or a per-kind `forbidden` — this is what catches `relatd:`. Default is `lenient`.

`[[schema.cross_field]]` predicates take four forms:

| `when` | meaning |
|---|---|
| `"field=value"` | equality |
| `"field in {v1,v2,v3}"` | membership |
| `"field exists"` | presence |
| `"field not_exists"` | absence |

Scalar predicates (`=`, `in`) are rejected on collection fields (`tags`, `covers`, …) at load; use `exists` / `not_exists` for collection presence.

`schema.require_explicit` names inferrable built-ins (`id` / `title` / `kind` / `status`) a document must author rather than inherit from a fallback. An inferred or empty named field reds `check` via `explicit_field`. This is what makes a `check --content` verdict certify those keys are spelled out.

`schema.overrides` applies per-kind required fields, type changes, enum changes and cross-field checks, and `forbidden` names fields documents of those kinds must not carry (`forbidden_field`). A field counts as carried when `required` would call it present, so `covers: []` reads as absent and passes. Load refuses a `forbidden` entry the same kind requires, one the parser resolves for every document (`id` / `title` / `kind` / `status` / `orphan_ok`), and one a `cross_field` of that kind requires — unless its predicate cannot hold on a document of the kind: it excludes the kind (`when = "kind=runbook"` for `learning`), asks for a field the kind forbids to be present (`exists`, `=`, `in`), or asks for a parser-resolved field to be absent. In the same override, a `types` / `enums` entry or a `cross_field` predicate that needs a forbidden field present is refused too: it could only apply to a document already red.

## Built-in rule ids

- `parse_failure` — node-less, one per dropped in-scope document.
- `field_parse` — one per wrong-typed parser-owned field on a present node.
- `required_field` · `field_type` · `field_enum` · `cross_field`.
- `forbidden_field` — registered only when an override declares `forbidden`.
- `unknown_field` — registered in strict mode only.
- `explicit_field` — registered only when `schema.require_explicit` is set.
- `stale_review` — registered only when `detection.stale_days` is set.
- `orphan` — always registered. A document's link to itself is no reference. Its [exemptions](#detection-thresholds) narrow the population, and a corpus they cover entirely reads `subjects: 0`.
- `superseded_reference` — always registered. Its population is the citations live documents make, less `supersedes` itself, relations in `detection.superseded_reference_ok_relations`, those of `detection.superseded_reference_ok_kinds`, body citations of a target the citing document names in a `detection.superseded_reference_ok_annotation` marker, and protected authoring sites. A citation from the target's own lineage — a document that supersedes it, directly or further down — is judged and passes. A logical edge stays judged if any non-exempt site is unprotected, or counts as `unjudged` if none is unprotected and a non-exempt site's protection is unknown. Newly appended citations, including links completed by appended definitions, do not inherit the prefix's protection.
- `git_drift` — registered only when `git_drift_threshold` is set.
- `status_transition` / `status_entry` — registered only when `[[statuses.flow]]` is declared.
- `filename_pattern` — registered only with a `[[rules.naming]]` block; `sequential_numbering` / `unique_numbering` only when a naming block sets `sequential` / `unique`.
- `unresolved_reference` — always registered: unmatched references, warning unless promoted.
- `acyclic_relation` — always on. The relation set is config-driven via `rules.acyclic_relations`, default `["implements"]`, and its reach counts those relations' edges; a `supersedes` cycle never reaches it, because `build` refuses one with `CYCLE_DETECTED`.

Config-driven ids: `body_line/<name>` · `body_immutable/<name>` · `frontmatter_immutable/<name>` · `unresolved_reference/<name>` · [`external/<name>`](#external-rules).

## Vocabulary rules

`[[rules.body_line]]` — per-line vocabulary conformance. Each block declares a regex with named captures; every match outside a code block must carry capture values from declared enums. One violation per failed (line, capture). Lines that do not match the pattern are ignored.

`[[rules.naming]]` — filename patterns, path-scoped: it carries `glob`, not `kinds`.

The content-scoped per-block families — `body_immutable`, `frontmatter_immutable`, `body_line`, `external` — and `[[annotations]]` accept an optional `kinds` list. Empty means no restriction; otherwise the rule fires only on nodes whose `kind` appears in it. `[[schema.overrides]]` `kinds` is different: it names the kinds the override applies to, so an empty list is refused at load.

## External rules

`[[rules.external]]` judges documents with a program the project declares. `name` makes the rule id `external/<name>`. `command` is the program and its arguments: a program named with a path separator resolves against the project root, a bare name is looked up on `PATH`. `kinds` selects the documents it judges (empty = every kind). `severity` is `error` unless the block says `warning`; the block owns it, so `rules.severity` cannot name the rule. `nodex export rules` lists each block's `command`, `kinds` and `protocol`.

`check` in every mode, `query issues` and, for an `error` block, every write gate (`migrate --apply` included) run the program; no other command does: `build`, `status`, `classify`, `diff`, `impact`, `history`, `report`, `export`, the other `query` leaves and plan-only `migrate` never run it. nodex runs whatever the block declares, so read `[[rules.external]]` before running nodex in a repository you do not trust. A pass runs the program once, in the project root even when the bytes it judges are the index's (`check --staged`), with one JSON request on stdin, and reads one JSON answer from stdout:

```json
{"protocol": 1, "rule": "external/adr-outline", "tree": "/abs/project",
 "documents": [{"id": "adr-0001", "path": "docs/adr/0001.md", "kind": "adr",
                "status": "active", "title": "…", "content": "…"}]}
```

```json
{"protocol": 1, "unjudged": 0,
 "findings": [{"id": "adr-0001", "message": "no Decision section", "line": 12,
               "data": {"section": "Decision"}}]}
```

`content` is the text the pass judges, a proposal's bytes under `check --content` and the write gates, so a program reads documents from the request rather than from disk. `tree` is where the documents a proposal leaves alone are read from: the index's checkout under `check --staged`, the ref's checkout in the pass `check --since <ref> --introduced` judges the ref with, and otherwise the project as it stands, which does not yet hold what a proposal changes. A document whose bytes no longer match the graph refuses with `GRAPH_OUTDATED`, as one does under `query issues --allow-stale` once the tree has moved past the snapshot. A finding names a document it was given by `id`, or omits `id` for a finding about the project; `line` is a one-based file line and needs an `id`. `data` is what a finding is: proposals and writes pair findings by rule, document and `data`, so the subject goes there, never its location, and `message` and `line` describe it and may move without the write introducing anything; a path in `data` would make every rename of the document a new finding. `subjects` in `rule_coverage` counts the documents the program judged, and `unjudged` the ones it was given and could not judge. A block whose kinds select no document is not run and reports `subjects: 0`. `check --since` keeps every finding an external rule reports, because nodex cannot tell which documents or files decided it.

A program that does not start, exits non-zero, or answers outside the protocol (an unknown key, another `protocol`, an `id` it was not given, an empty `message`, findings while it counts every document unjudged) refuses the command with `CONFIG_ERROR`, naming the rule and quoting the end of whatever it wrote to stderr. A write gate runs the program over the project before and after the proposal, so an `error` block's cost rides every write.

## Diff-aware rules

`frontmatter_immutable` and `body_immutable` need a before-state. `rules.immutable_baseline` selects it for checks, proposals, issues, and writes; [`--baseline`](#naming-the-baseline-for-one-run) names it for one run instead. Without a configured baseline, `--since <ref>` supplies it and authored proposals compare against the working tree. Without either, locks report `skipped_rules`. The `nodex init` template sets `immutable_baseline = "HEAD"`.

```toml
[rules]
immutable_baseline = "origin/main"
```

The configured baseline supplies lock comparisons without narrowing the report. An explicit `--since` scopes the report and step-history range without replacing that baseline.

`immutable_baseline_mode = "ref"` (default) selects the source commit itself. `"merge_base"` selects its unique best common ancestor with `HEAD`. Both resolve to a commit ID once per command. Merge-base selection refuses missing ancestry, insufficient shallow history, Git failures, and multiple best bases with `CONFIG_ERROR`, except that a ref `--baseline` named sharing no common ancestor or several best bases with `HEAD` is `INVALID_ARGUMENT`, since the argument is what changes; it never chooses a base arbitrarily or fetches implicitly. Several best bases arise when `HEAD` and the source took each other's commits along different paths: a branch holding commits of another branch that landed since, or a merge-queue run whose group was rebuilt after the source moved. The refusal names them; merging the source into `HEAD` leaves one.

`immutable_history = "steps"` (default) checks the baseline and each selected commit step. `"snapshot"` checks only the baseline against the evaluated working tree, index, or proposed overlay. Both nondefault settings require `immutable_baseline`. Snapshot evaluation and merge-base selection require a readable Git history.

```toml
[rules]
immutable_baseline = "origin/main"
immutable_baseline_mode = "merge_base"
immutable_history = "snapshot"
```

Snapshot locks arm from the baseline kind and status. A record absent or unarmed there remains editable, even if branch commits accepted it. Append-only preserves the baseline prefix; additions made only on the branch can still be revised. Merging the source advances the protected snapshot. When the source includes the evaluated commit, a clean check compares that commit with itself: a post-integration audit names the commit the push replaced with `--baseline`. Status-flow rules retain their step semantics under both lock policies.

Under the default ref/steps policy, no Git work tree or an unborn repository is inert; nondefault snapshot or merge-base policies refuse those states. A selected commit that carries no project is inert under either policy. When inert, the run proceeds with a `baseline_inert` warning and the rules land in `skipped_rules`. The same advisory rides every writing command, so a write whose locks were never enforced never reads as clean. A ref git cannot resolve at all is refused outright with `CONFIG_ERROR` (`INVALID_ARGUMENT` when `--baseline` named it) by reads and writes alike, `check --content` included, so an unreadable baseline cannot let the pre-write gate clear an edit the write would refuse. The default policy permits scaffolding before the first commit.

A CI checkout that lacks the ref — a shallow clone without `origin/main` — fails every baseline-resolving command this way; fetch the ref first.

The baseline is graphed under the config being judged, not the one the selected commit carries, so a config change reads as no change to the documents. Whether that config fits is asked of the project alone: the baseline's `scope_coverage` warnings name what it could not read — nothing in scope, a link not descended — never a declaration that selects nothing there or a document there no `kind_rules` glob classifies. That config can read one id from several of the baseline's documents: files a `scope.exclude` entry kept out, once a change removes the entry and the files while the baseline still holds them, or two records a merge gave the same number. No change can correct that commit, so the baseline is read against the project rather than refused. The document at the path where the project holds that id is its record, judged as any record is; where the project moved the record and changed nothing else, the document whose bytes it carries; where it holds the id nowhere, the path-lesser one. A reference to any of them reaches that record. The others have no baseline node, and neither has a record the project moved and edited in the same change, whose prior state no document there is known to be. What the project now holds there reads as authored since the baseline, the locks are inert for it, and `baseline_inert` names it, as it names a document the baseline holds but cannot parse.

```toml
[[rules.frontmatter_immutable]]
name = "identity"
fields = ["kind"]
trigger = "creation"     # settled by the commit that creates the record

[[rules.frontmatter_immutable]]
name = "supersession"
fields = ["superseded_by"]
# kinds = ["adr"]        # optional; empty = every kind
```

`fields = ["*"]` locks all semantic frontmatter fields except names in `except = ["status", "superseded_by", "covers"]`. It includes added and removed custom fields, including undeclared keys in lenient schemas. Nested values compare semantically; YAML key order and formatting do not matter. `*` must appear alone, exceptions require that selector and must name declared fields, and identity cannot be excepted. The same selection applies to status-flow validation and rules honoring locked citations.

Freezes declared fields once the block's `trigger` engages — gated on the diff's *before* status, so the write that first arms the lock is allowed and only later edits lock. `id` is rejected at load because every armed lock already protects identity; `status` is accepted and enforced via the status-transition stream. Names must be unique across blocks.

Reach for a trigger other than `terminal` when the field decides how the rest of the config reads the record. `kind` is the one every kind-scoped rule reads first — `statuses.flow`, the schema overrides, the locks' own `kinds` filters — and at `terminal` it is settled only once the record is finished with, which is after all of them have been asked. Locking it from `creation`, or at the statuses the project accepts a record at, settles it while the answer still matters. A write that takes a record out of a block's kinds is judged by the block that held it, because the `kinds` filter reads the before frame too.

```toml
[[rules.body_immutable]]
name = "adr-decisions"
mode = "frozen"          # any body edit → violation
trigger = "creation"     # locked from the first committed snapshot, status notwithstanding
kinds = ["adr"]

[[rules.body_immutable]]
name = "runbook-history"
mode = "append_only"     # the locked body must remain a prefix of the new body
kinds = ["runbook"]      # trigger omitted = "terminal"
```

`append_section = "## Corrections"` (with `mode = "append_only"` only) confines growth to the section that heading opens: every non-blank appended line must fall inside it, nothing may follow it at its heading level or above, and no appended line may belong to a link reference definition a committed reference resolves to — a record takes corrections while everything committed above them reads as it did. The correction's content is not judged; that stays a review decision. Headings match by level and text as the markdown parser reads them; one inside code, a quote or a list opens no section. A violation's `details.append_section` names the section and `details.refusal` what to undo: `rewritten` (a committed line changed — restore it), `outside_section` (something landed before the section, or a heading at its level closed it — move it inside), or `redefines_reference` (an appended `[label]: …` definition resolves a reference on a committed line — rename the label). Read the heading from `nodex export rules` (`params.append_section`) and gate the appended entry with `nodex check --content <path>=-` before writing it.

### Triggers

Both lock families read the same `trigger`, in the diff's before frame, so the single write that first arms a lock may set what that lock covers in the same edit.

| `trigger` | Arms at | `statuses` |
| --- | --- | --- |
| `terminal` (default) | every status in `statuses.terminal` | refused |
| `status` | the statuses the block names | required |
| `creation` | every status in the compared before snapshot | refused |

`creation` arms independently of status. Step evaluation protects subsequent committed revisions; snapshot evaluation protects records present in its selected baseline. A body-only lock leaves frontmatter, including `status`, editable for supersession.

`status` is for a record editable while it is a draft and fixed once the project adopts it:

```toml
[[rules.body_immutable]]
name = "adr-body"
mode = "frozen"
trigger = "status"
statuses = ["active", "superseded", "archived"]
kinds = ["adr"]
```

Reach for it rather than moving a status into `statuses.terminal`: that word is also read by `statuses.flow` validation, `conditional_exclude`, the `terminal` trigger, `lifecycle`, `git_drift`, orphan and stale detection, `superseded_reference`, and the `GRAPH.md` report, so arming a lock through it declares the record finished to every one of them. The first is not a behaviour change but a refusal — a flow declaring a move out of that status stops loading.

Declare `[[statuses.flow]]` over the same kinds and load proves two things about the arming, both `CONFIG_ERROR`s naming the pair. No declared transition may leave the arming, or a status edit would disarm the lock. And where the block locks `status` itself, no declared transition may move a document while it is armed, or the lock would refuse a move the flow calls legal and no document could satisfy both — which is why locking `status` fits `terminal`, where a terminal status declares no move, and not `creation`, which arms everywhere. For a kind no flow governs there is nothing to prove against: a status edit can disarm the lock, and the project has declared no lifecycle that would say otherwise.

### Naming the baseline for one run

`check`, `query issues` and every writing command take `--baseline <ref>`, which judges that run exactly as if `rules.immutable_baseline` named `<ref>`; `immutable_baseline_mode` and `immutable_history` still apply. CI passes the commit its event is measured from, so the verdict depends on the commits judged rather than on where a fetched branch stood: against `origin/main`, a merge group queued behind another reads a different baseline depending on whether the group ahead has landed yet.

| GitHub Actions event | `--baseline` |
|---|---|
| `pull_request` (merge-ref checkout) | `HEAD^1` |
| `merge_group` | `${{ github.event.merge_group.base_sha }}` |
| `push` | `${{ github.event.before }}` |

The clone must hold the named commit, which `actions/checkout`'s default `fetch-depth: 1` does not. A push that creates a branch or tag has no previous commit (`before` is all zeros): run it without `--baseline`. A force push's `before` is on no branch, so fetch it by id (`git fetch origin <sha>`) before naming it.

Local runs keep the configured ref. `--baseline` states what an event is measured from: never use it to clear a `LOCKED` refusal, since a later commit only hides the drift from that run, and a gate measuring from the event's base still refuses it.

### Locks are identity-scoped

With `immutable_history = "steps"`, locks judge every commit in an explicit `--since` range and its uncommitted step. Reverting an illegal edit does not erase its finding; `details.commit` names the offending commit. Merges compare protected state: unrelated edits and moves do not select a different locked revision. A frozen merge step permits either independently armed revision, while the result must also satisfy any armed baseline used for the endpoint comparison. Append-only locks preserve every applicable armed parent as a prefix. An unarmed parent cannot release an armed lock.

The baseline is paired with the working tree **by node id**, so a lock guards a body for as long as the document keeps its id, and `check` and the writing commands agree because they pair the same way. Replacing an armed record at the same path with a new id is refused on both planes when the old id has no counterpart. Removing one is not a replacement: deleting a locked document or excluding its path from scope is no lock finding, and what still cites it is judged by `detection.unresolved_policy`. A new record elsewhere has no baseline to compare against. What preserves a lock across a move is preserving the id:

- an explicit `id:` in frontmatter survives any move (`id_stability: already_anchored`);
- an id derived from `identity.id_rules` survives `nodex rename`, which writes the derived id in explicitly before moving the file (`anchored`) — but not `mv` / `git mv`, which change the path and therefore the id;
- a **bare-markdown** document cannot be anchored — `rename` will not invent a frontmatter block for a path operation — so its id does change and `id_stability: changed` says so.

So: move a locked document with `nodex rename`, and give it an id that is not derived from its path.

## Status flow

Each `[[statuses.flow]]` owns disjoint kinds; an empty kind list governs every kind and therefore must stand alone.

`[[statuses.flow]]` declares a lifecycle — which statuses follow which, over the kinds that have that lifecycle. Omit it and nothing is judged; declare it and two rules register:

```toml
[kinds]
allowed = ["generic", "adr"]

[statuses]
allowed = ["proposed", "active", "superseded", "archived"]
terminal = ["superseded", "archived"]
initial = "proposed"

[[statuses.flow]]
kinds = ["adr"]          # empty = every kind
initial = "proposed"     # where a governed kind starts; omitted = statuses.initial, whose own default is the first allowed status
transitions = { proposed = ["active", "archived"], active = ["superseded", "archived"] }
```

A status whose transitions are declared empty (`active = []`) is one a record keeps until the project removes the document. No move leaves it, as none leaves a terminal status, but it is no terminal status: `orphan`, `stale_review`, `git_drift` and `superseded_reference` keep asking about it. A project that retires a document by deleting it, and reads what it removed through `nodex history` and `history` policy rows, ends its flow there.

`status_transition` refuses a move the flow does not name, including any move out of a terminal status — the refusal `lifecycle` already gives, now reaching an edit that did not go through it. `status_entry` refuses a document authored into anything but the flow's entry status, which is the one way around a transition check: a record born accepted never transitioned. A flow judges whether a move is declared, not whether anyone approved it; acceptance stays a review decision.

`kinds` is what keeps a lifecycle from being invented for a kind that has none. An ADR is proposed and then accepted; a runbook is written and is live from that moment, and judging it against the ADR flow would demand a promotion step it has no event for. A kind outside the filter is judged by neither rule and keeps whatever status it is authored at. The guards follow the same scoping: a status only an ungoverned kind can hold needs no way out and need not be reachable, and a `trigger = "status"` lock is only held against a flow that governs a kind it locks.

`initial` is the flow's entry point, and it is what `scaffold`, `migrate` and the parse of a document declaring no status write **for the kinds it governs**. Every other kind keeps `statuses.initial`. That is what lets a project adopt a lifecycle for one kind without moving the status every other kind is created at. Omit it and the flow falls back to the global, which load then holds to the same reachability proof — a flow whose own statuses cannot reach the global initial is refused.

Both rules judge history **a step at a time**, against git rather than `rules.immutable_baseline`. Every `check`, `query issues` and writing command judges the uncommitted change — the staged one under `check --staged` — against `HEAD` — and every `MERGE_HEAD` while a merge is under way; `check --since <ref>` also judges each commit the heads reach and `<ref>` does not, against its parents. A range reports what a gate on each of its commits would under today's config, so authoring at `proposed` and accepting a commit later passes, and a detour through an undeclared status is reported at the commit that took it, even when the range ends where a declared move would.

A merge is judged like any other step, against what each line moved since the lines last agreed — a resolution in favour of one line is still where the other line's record moved. A line that did not touch the record makes no claim about it, so a branch forked before a move cannot carry the old status back.

Where a step cannot be read unambiguously — lines sharing no commit (an `--allow-unrelated-histories` merge), places they agreed that disagree about the record, a record read more than one way or governed only in part, a commit the build refuses, or history a shallow clone cut off — the record is counted in `unjudged` rather than judged. The last two also ride a `history_unread` warning naming what could not be read: a refused commit with the build's refusal (two documents whose ids resolve the same way while a merge holds both, say), which nothing short of rewriting that commit makes readable; history a shallow clone cut off with the fetch that restores it. The first three leave only the count. `details.commit` names the step; it is absent for the uncommitted change. A step finding is about a commit, so a plain `check` does not re-judge history — a past finding belongs to the `--since` range that holds it.

`lifecycle`, `retarget --supersede` and `scaffold --force` refuse a move the write would commit from `HEAD` as `INVALID_TRANSITION`, whatever the document carries uncommitted — including a write that changes no byte, since a status hand-written into the working tree and then confirmed with `lifecycle` commits the move `HEAD` records. Where the step's priors are among what the run counts rather than judges, the write refuses nothing either; the document's own status is the prior only where no commit can hold the record — outside a work tree, or at a path git ignores. `check --content` judges the step its proposed overlay would commit, like document writes. Both rules skip outside a Git work tree.

In each step a governed record the flow also governed on a parent is `status_transition`'s — its status must equal a parent's or be a declared move from one — and one it governed on no parent is `status_entry`'s. That second set is what **entering the flow** means, and a node is its id, so every way in reads the same: written here, moved under an id that follows its path, re-keyed, given a governed kind, or restored after a commit that deleted it. A branch with no commit yet enters every record its first commit carries. A record leaving the governed kinds is judged by neither rule. The finding names the remedies — author at the entry status and move in a later commit, or give a document that already existed its record back by anchoring `id` in frontmatter or moving it with `nodex rename`, which anchors it.

A document a commit could not parse holds the record it held before the change that broke it, read at the path it stands on, so one broken and repaired is judged as the record it was and one never readable before its repair enters there. A commit that both moves a document and leaves it unparseable takes the path's history with it, and the repair reads as an arrival — move it in a commit of its own. A document git ignores takes no step, since no commit can hold it, so both rules count it `unjudged`.

The history judged is the one the repository keeps: a squash merge enters a record authored and accepted on the branch at its accepted status, so a squash-merging repository accepts in a PR of its own; a `--since` range a shallow clone cuts is refused (`GIT_ERROR`) rather than read as every record arriving — fetch it (`fetch-depth: 0`); and an amended commit records its step from `HEAD^`, while a `check` run before `git commit --amend` judged it from `HEAD`.

## Rule severity

`[rules] severity = { orphan = "error", unresolved_reference = "error" }` places registered warning rules consistently across checks, exports and the write gate. Structural errors cannot be weakened, and unresolved-policy rows and external blocks own their severity. `init` makes unmatched unresolved references errors.

`[rules] default_severity = "error"` gives every warning rule `severity` does not name that severity, unmatched unresolved references included and policy rows and external blocks excepted. A rule a nodex upgrade adds then fails `check` until the project places it, and `severity = { orphan = "warning" }` keeps one advisory. Writes are gated on the same severities, so a write introducing such a finding is refused: `lifecycle supersede` of a record a live document cites, for one, where `retarget --supersede` repoints the citation in the same write. A `scaffold` from config defaults alone still writes, reporting its new document's own findings as `violations_introduced`. The default, `"warning"`, keeps each rule's own.

## Unresolved-reference policy

`[[detection.unresolved_policy]]` is an ordered, first-match-wins table of `(cause, relations?, glob?, source_protection?, source_kinds?, source_statuses?, history?) → severity` rows classifying unresolved references. `cause` is one of `missing`, `target_unparsed`, `excluded_from_scope`, `id_not_found`, `escapes_source` and `absolute`.

- `error` registers a check rule `unresolved_reference/<name>`; matching edges fail `nodex check` and count as `violation_unresolved_reference/<name>`.
- `warning` registers the same per-row rule at warning severity and counts once through its violation category. Unmatched edges use the built-in warning rule `unresolved_reference`.
- `info` edges are reported out of `total` under their row's name.

Further axes narrow a row, and only `cause` is required:

- `relations` — which relation the edge carries; omitted matches every one. This is the axis that separates a structural edge from a prose citation when both name the same dead id for the same reason, and it is where `superseded_by` is nameable: a resolved successor reference is materialised as a `supersedes` edge, so `superseded_by` exists only unresolved and is rejected everywhere a resolved edge is read (`git_drift_relations`, `acyclic_relations`, `--relations` on `query dependents` / `impact`).
- `glob` — the names the resolution *sought*: the node id for an id relation, the normalized root-relative resolution candidates for a document reference. Never the raw authored target, so `../docs/x.md` written from `designs/a.md` matches `docs/**`. Rejected at load on `escapes_source` / `absolute`, which are refused before anything is looked up.
- `source_kinds` — the kinds of the document holding the reference; omitted matches every kind, and each entry must be in `kinds.allowed`. This is the axis that separates a record citing what stood on its day from a living document citing what no longer stands: `source_kinds = ["adr"]` at `info` above an unfiltered `error` row keeps a decision record's dead citation as history and refuses the same citation in a guide.
- `source_statuses` — the statuses of the document holding the reference; omitted matches every status, and each entry must be in `statuses.allowed`. A document that has settled keeps a citation one still being written may not: `source_statuses = ["superseded", "archived"]` at `info` above an unfiltered `error` row. It reads the status alone; `source_protection` asks instead whether a lock still lets the citation be edited.
- `history` — `recorded` where the build's own lookup, run against every document a commit `HEAD` reaches held, would have bound the reference; `unrecorded` where it would not. A removed document, or one whose removal is only staged, is `recorded`; a typo or a word that only looks like an id is `unrecorded`. Each document is read as the current configuration reads it, at the commits that added and removed it and at `HEAD`, so an id it carried only between those revisions is not recorded. Legal only on `missing` and `id_not_found`, the causes whose target the project holds nowhere. A row declaring it requires a git work tree holding the whole history: in a shallow, grafted or replaced clone every command that classifies unresolved references — `check`, `query issues` and every write, `migrate --apply` included once it has a file to write — is refused with `CONFIG_ERROR` naming the row, since a document such a clone does not hold is one it cannot say was never there, while the rest run; in CI, check out with `fetch-depth: 0`. The reading is kept in `<output.dir>/recorded.json`, refreshed as `history.json` is and by `nodex history`, which lists from the same reading, so a command reads only the commits since the kept one. Once a row declares it, every unresolved edge and finding whose target the project holds nowhere carries `history`: `{"type": "recorded", "id": …}` names the document history records the reference bound to — at a path several documents held, the one recorded there last — which `nodex history <id>` lists, and `{"type": "unrecorded"}` a name none carried. A `scaffold` whose new document takes over such references reports each as `history_rebound`.

`source_protection` optionally matches `protected`, `unprotected` or `unknown` under the evaluated locks. An edge is protected only when every authored source is protected; one unprotected source keeps it unprotected. Missing baseline evidence stays unknown. Appended citations, including a link completed by an appended definition, do not inherit the prefix's protection. This is a modification constraint, not evidence of historical target validity. Omit the selector to preserve existing severity policy. `protected` and `unknown` require a configured lock covering at least one selected source: a body lock for body relations or a frontmatter lock selecting the authored relation field.

A row earlier rows already cover is **rejected at load**: first match wins, so it could never classify an edge, and an error row that never fires reports a clean gate over exactly what it was declared to catch. Rows cover one between them, relation by relation and by the targets their globs select, as identity rules do. Declare the narrow rows before the broad ones.

```toml
[[detection.unresolved_policy]]
name = "dead-successor"
cause = "id_not_found"
relations = ["superseded_by"]
severity = "error"

[[detection.unresolved_policy]]
name = "point-in-time"
cause = "missing"
severity = "info"
```

Declaring the table **replaces** the built-in default row `{name = "excluded_target", cause = "excluded_from_scope", severity = "info"}` — re-declare it to keep it.

## Detection thresholds

`detection.stale_days` and `detection.git_drift_threshold` are omitted to disable; `0` is rejected at load as ambiguous. A live document without `reviewed` counts as `unjudged` for `stale_review`; require the field to make its absence an error. Omitting `stale_days` leaves `stale_review` unregistered, and `query stale` then answers empty with a `threshold_undeclared` warning while `GRAPH.md`'s Stale section says it is not tracked; `query issues` carries no warning, since its `rule_coverage` already lacks the rule.

Setting `git_drift_threshold` requires `git` on PATH and a git work tree holding the project: without them every command that loads the config refuses with `CONFIG_ERROR`. `git_drift` counts, for each target — a linked document or a `covers` path, a file or a whole directory — the commits that introduced a change to it on a day after the document's `reviewed` date, and adds those counts over the document's targets, so a commit touching two targets counts for each. The document gets a warning when the sum is greater than `git_drift_threshold` (`details.total_commits`; `details.hottest` names the target with the most); a document none of whose targets could be measured reports `git_drift_unmeasurable` instead and counts as `unjudged`. A clone whose history git reshapes — shallow, as `actions/checkout`'s default `fetch-depth: 1` is, grafted or replaced — does not reach every commit, and a count it took would read an undercount as no drift: no document with a path to count is judged there, each counts as `unjudged`, and one `git_drift_history_incomplete` finding without a document says so at the rule's severity. Check out with `fetch-depth: 0`. `detection.git_drift_relations` selects which relations carry the measurement (default `["references", "implements", "covers"]`) and is validated at load — non-empty, no duplicates, every entry a known relation — whether or not the threshold is set.

The count is whole history rather than the simplified view `git log -- <path>` shows by default, and a merge counts only where it differs from every parent. The walk needs git 2.31 or newer; an older git refuses it and every target reports unmeasurable rather than mismeasured. A `check` of the working tree or the index keeps the walk in `<output.dir>/history.json` — a cache like `cache.json`, which every other command only reads — keyed by the commit it was taken at, so the next run walks only the commits since. The whole history is walked again where `HEAD` does not reach the kept commit, or where git can reshape history in place (a shallow clone, a graft, a replace ref).

`detection.orphan_grace_days` (default 14) is a plain duration, so `0` is valid and means "check immediately"; it exempts a document only when that document declares `created`, since an undated one has no age to place. `detection.orphan_ok_kinds` names kinds that are leaf-by-design. With the per-node `orphan_ok` flag and terminal status, those are the four exemptions that decide the `orphan` rule's population — the reach reports how much of the corpus is left.

`detection.superseded_reference_ok_kinds` names kinds that cite superseded documents by design — an ADR index, a decision log — which `superseded_reference` does not ask to repoint. `detection.superseded_reference_ok_annotation` names an `[[annotations]]` block (refused at load if none declares it) whose markers make the same statement one document and one target at a time: a marker keyed by a target's id, anywhere in the citing document's body, takes that document's body citations of that target out of the question, while a frontmatter relation to it (`implements`, `related`) is a structural claim the marker does not speak for and stays asked. It is keyed by target rather than by line because a document's citations of one target through one relation are one edge wherever they sit; a marker inside a code block is not read.

The detection plane reads terminal status one way throughout: `stale_review` does not review what the project retired, `git_drift` does not measure it against source, `orphan` does not ask it for references, `superseded_reference` does not ask it to repoint what it cites. Every remedy those surfaces name is a maintenance action.

## Git measurement

Every git-backed feature — `rules.immutable_baseline`, `git_drift`, the `statuses.flow` rules, `diff`, `impact`, `check --staged` — measures the project **at its own location** inside the repository that tracks it. A `nodex.toml` in a subdirectory of a larger repository is measured as itself, not as the repository around it, and no inherited git environment variable (`GIT_DIR`, `GIT_WORK_TREE`, a server-side hook's quarantine object directory, pathspec magic) can redirect it; the one read is `GIT_INDEX_FILE`, by `check --staged`, where git names the index a commit under way is made from. A repository designated only by the environment — the bare-repository dotfiles pattern — is therefore not seen: nodex reports no work tree rather than measuring the one it was pointed at. Variables that only bound discovery (`GIT_CEILING_DIRECTORIES`, `GIT_DISCOVERY_ACROSS_FILESYSTEM`) still apply.

A ref is read by checking it out into `.git/nodex/checkout/`, which nodex keeps and switches from tree to tree, writing only the files that differ. Each directory there is a copy of the repository's tracked files: one per process reading history, two for a `check --staged` that also reads a baseline or `HEAD`. A file git writes through a filter, `ident` or `working-tree-encoding` (a decrypted document, for one) is removed when the run that read it ends; a run that is killed leaves them until the next run takes its directory. Deleting the directory while no nodex runs is safe.

Document mutations serialise cooperating nodex writers through `<output.dir>/write.lock`. The file stays between runs, as `cache.json` does, so a project that ignores the output directory's files by name ignores it too. Edited files are checked against the exact bytes read during planning and again before replacement. `WRITE_CONFLICT` requires reading the current revision and replanning; nodex does not merge concurrent edits. External editors do not take this lock, so this is revision checking rather than a filesystem transaction over arbitrary writers.

## Creation paths

Classification and creation are separate. Declare `[scaffold.paths]` with kind keys
and project-relative path templates, or supply `scaffold --path`. A kind without a
template requires the flag; no glob is inverted to guess a destination.

```toml
[scaffold.paths]
adr = "docs/decisions/{stem}.md"
spec = "specs/{slug}/spec.md"
```

`{kind}` is the kind, `{slug}` the title slug, and `{stem}` the filename stem with
configured sequence numbering. `{stem}` must occur once as the complete filename
stem; use `{slug}` in directories. Templates cannot traverse parents and must use
a configured document extension. Scope, naming, identity and content gates still
apply to the generated path. `export config` includes the resolved templates.
