# nodex — `nodex.toml` reference

`nodex init` documents the common keys in place, and load refuses an invalid config naming the fix. This file holds the rest: the blocks the template does not show, and configs that load and do not do what they look like.

## Scope and identity

- Dot-prefixed paths and `prune_dirs` names are skipped without a warning. `nodex classify <path>` says whether a document there is read.
- The first matching id rule wins. Load refuses only a rule that can never match, so a `kind = "*"` rule with a `glob` silently takes the documents it shares with a narrower rule below it.

## Citations from code

- `[citations]` finds a name only where it is written out whole. An id that is an ordinary word (`release`) is cited by every file using the word: narrow `include`, or give the document a longer id.
- A name touching a letter, `_`, `-` or `/` is part of a longer word: `//docs/a.md`, `$DIR/../docs/a.md` and `_docs/a.md_` cite nothing. Write the path clear of them.
- To keep pointing at a removed document, pin the path to a commit: `0123abc:docs/a.md`, as `git show` takes it, cites nothing. A branch or a tag in its place does not pin it.
- Links are followed here whatever `scope.follow_symlinks` says, but not to a directory outside the project, which a warning names; `exclude` it to settle the warning.
- A binary file cites nothing, by git's test: a NUL byte near its start, which UTF-16 text holds too.
- `removed_citation` judges a change, not the project: a plain `check` without a baseline or `--since` skips it. `nodex history` lists what still cites every document ever removed.
- `rename` rewrites the moved document's path in these files, but not in `nodex.toml`, in text that is not UTF-8, or where the new path brings in a space or a character that may need escaping. Under `rules.severity.removed_citation = "error"` it is refused while one of those is left: write the new path there first, then rename.

## Links and relations

- `check` judges a link, an HTML `href` or `src` included, only when its path ends in a `parser.extensions` entry. Links to code, images or a bare id, and `#heading` fragments, are never checked.
- A Markdown link is read from the directory its document is in, or from the project root where it opens with `/`. A wikilink or a declared pattern is read from the project root first, and never opens with `/`.
- An unresolved reference is a warning, so `check` exits 0 on a broken link, until `rules.severity.unresolved_reference = "error"`.
- A document's path written as text or in a code span is no reference there: where `[citations]` reads the document, `query backlinks` lists it under `citations` and `rename` names it without editing it, but no rule reports it when it breaks. Declared as below, it is an edge like a link.
- A `covers:` path is read from the project root; a leading `./` makes it relative to the document.
- A reference to an existing file the scope leaves out is `info`: `query issues --info` lists it, `check` does not. A `[[detection.unresolved_policy]]` row of yours drops that default, so repeat it (`cause = "excluded_from_scope"`). A file above the project's directory is another cause, `escapes_source`, and as severe as any broken link.

```toml
[[parser.link_patterns]]     # `docs/guides/a.md` and `docs/guides/a.md § Setup`
pattern = '^(docs/[^\s`]+\.md)(?: § .+)?$'
relation = "references"
code_spans = true            # the whole span has to match

[[parser.frontmatter_relations]]
field = "sources"            # values are node ids, never paths
relation = "derived_from"    # omitted = the field name
retarget = "keep"            # or "repoint": whether `nodex retarget` rewrites it
```

A `keep` relation that cites superseded records on purpose also needs `detection.superseded_reference_ok_relations`; the finding itself only says to cite the successor.

A policy row can tell a citation of a removed document from a typo. The first matching row wins:

```toml
[[detection.unresolved_policy]]
name = "record-cites-removed"
cause = "missing"
source_kinds = ["adr"]       # a decision may cite what stood on its day
history = "recorded"         # a commit held that document; "unrecorded" = none did
rename = "keep"              # leave it when the target moves; default "repoint"
severity = "info"
```

History is read for documents alone, so a `covers` path to removed code is `unrecorded`, like a typo: name the row's `relations` to leave `covers` out. A `history` row needs `fetch-depth: 0`: in a shallow clone `check`, `query issues`, `impact` and every write stop with `CONFIG_ERROR`.

## Detection thresholds

`stale_review` and `git_drift` judge only documents that author `reviewed`. One without it adds to `unjudged`, under `git_drift` only where it has a link to count, so put `reviewed` in `schema.required`.

## Diff-aware rules

A lock compares each record with a baseline commit.

- No baseline: `check` lists the lock in `skipped_rules` and exits 0, and the writing commands say nothing.
- `"HEAD"`, what `nodex init` writes, holds only until the commit: a committed violation passes every later plain `check`. CI must [name an older commit](#naming-the-baseline-for-one-run).
- `"origin/main"` compares with that branch as it is now, so a branch behind it fails for changes it never made; `merge_base` compares with the fork point.

```toml
[rules]
immutable_baseline = "origin/main"
immutable_baseline_mode = "merge_base"   # default "ref"
immutable_history = "steps"              # default; or "snapshot"

[[rules.frontmatter_immutable]]
name = "record"
fields = ["*"]                           # every field but these, undeclared ones included
except = ["status", "superseded_by", "updated", "reviewed"]   # what `lifecycle` writes
trigger = "creation"
```

Before adding such a lock, merge what `required` asks of the documents already there, in a pull request of its own: the lock refuses a field added later.

`snapshot` leaves a record created or accepted on the branch editable until it is merged. `steps` holds it, but only `check --since <ref>` reads the commits.

A violation that reached the baseline is what the lock holds from then on: the pull request that restores the record is refused as well, and someone who may bypass the gate has to compare its text with the commit before the violation and merge it.

None of these is reported as a lock violation:

- The record's id changed: `git mv` of a document whose id comes from its path. Give records an explicit `id`, or move them with `nodex rename`.
- The record was deleted, or left the scope (`exclude`).
- The same change edits `nodex.toml`: the baseline is read under the new config, so removing a lock or reclassifying a kind passes. `check --since` warns `config_changed` then, and a `check` with `--baseline` alone does not.
- `trigger` was omitted: it defaults to `terminal`, so a live record stays editable.
- The edit that moves a record into an armed status also rewrites what the lock covers.
- A trigger of `terminal` or `status` on a kind no `[[statuses.flow]]` governs: one commit edits `status` and disarms the lock, a later one rewrites the record.
- An earlier commit changed the record's `kind`: the lock, the flow and the kind's schema no longer govern it, and that commit passes too. Lock `kind` with `trigger = "creation"`.

### Naming the baseline for one run

| GitHub Actions event | `--baseline` |
|---|---|
| `pull_request` (merge-ref checkout) | `HEAD^1` |
| `merge_group` | `${{ github.event.merge_group.base_sha }}` |
| `push` to the default branch | `${{ github.event.before }}` |
| `push` to another branch | `$(git merge-base origin/${{ github.event.repository.default_branch }} HEAD)` |

- A long-lived branch beside the default one, such as `develop`, takes `before` too, and a branch cut from it names `origin/develop`. Measured from the default branch, it answers for everything `develop` gained.
- `before` is all zeros on the first push of a branch: use the last row there.
- After a force push, `git fetch origin <before>` first.

## Status flow

```toml
[[statuses.flow]]
kinds = ["adr"]              # omitted = every kind
initial = "proposed"         # omitted = statuses.initial
transitions = { proposed = ["active", "archived"], active = ["superseded", "archived"] }
```

- `check` judges only the uncommitted status change. A committed one is judged by `check --since <ref>` alone, so CI needs it.
- A squash merge enters a record at its final status, which `check --since` then refuses on the target branch: where PRs are squashed, accept in a later PR.

## External rules

The program gets one request on stdin and prints one answer:

```json
{"protocol": 1, "rule": "external/adr-outline", "tree": "/abs/project",
 "documents": [{"id": "adr-0001", "path": "docs/adr/0001.md", "kind": "adr",
                "status": "active", "title": "…", "content": "…",
                "frontmatter": {"tags": ["x"]},
                "references": [{"relation": "references", "target": "0002.md", "id": "adr-0002",
                                "location": {"type": "body", "start_line": 12, "end_line": 12}}],
                "change": "changed",
                "before": {"path": "docs/adr/0001.md", "kind": "adr", "status": "proposed",
                           "title": "…", "content": "…", "frontmatter": {}}}],
 "removed": [{"id": "adr-0003", "path": "docs/adr/0003.md", "kind": "adr", "status": "active",
              "title": "…", "content": "…", "frontmatter": {}}]}
```

```json
{"protocol": 1, "unjudged": 0,
 "findings": [{"id": "adr-0001", "message": "no Decision section", "line": 12,
               "data": {"section": "Decision"}}]}
```

- Judge `content`, not the file on disk: a proposal is not written yet, and `tree` does not hold it.
- `frontmatter` is what nodex read (`tags: x` arrives as a list), without empty values and the fields the document already carries beside it. A reference that resolved has `id`; one that did not has `cause`.
- `change` is `added`, `changed` or `unchanged` against what the locks compare with: `immutable_baseline`, or without one the `--since` ref or, for a proposal, the working tree. `before` comes with `changed` alone.
- `removed` holds the documents that project had and this one does not, as they last read. They are no part of `documents`: a check of what a document says would fail one that is leaving.
- A run with nothing to compare with sends no `change` and no `removed`. A program that judges changes counts those documents in `unjudged`, or an unarmed check reads as a pass.
- Put what the finding is about in `data`, never its line or path. Gates match old and new findings by rule, document and `data`: without `data`, a write that swaps one problem for another passes; with a location in it, an unrelated edit is refused.
