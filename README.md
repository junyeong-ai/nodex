# nodex

**English** | [한국어](README.ko.md)

[![Release](https://img.shields.io/github/v/release/junyeong-ai/nodex)](https://github.com/junyeong-ai/nodex/releases)
[![Rust](https://img.shields.io/badge/rust-1.101.0-orange?logo=rust)](https://www.rust-lang.org)
[![License](https://img.shields.io/badge/license-MIT-green)](LICENSE)

**Your Markdown documents as a graph you can query and validate — for agents, CI and people.**

| You ask | You run |
|---|---|
| What replaced this decision? | `nodex query chain <id>` |
| What cites this document? | `nodex query backlinks <id>` |
| Is my draft valid, before I save it? | `nodex check --content docs/x.md=-` |
| Which references does this branch break? | `nodex impact main HEAD` |
| Can I move this file without breaking links? | `nodex rename <old> <new> --dry-run` |
| What did that deleted document say? | `nodex history <id>` |

- **One local binary.** No server, no network.
- **JSON out.** Every command has a published schema.
- **Your rules.** Kinds, statuses, required fields and locks live in `nodex.toml`.

[Quick start](#quick-start) · [How it works](#how-it-works) · [Example](#example) · [Gate changes](#gate-changes) · [Commands](#commands) · [JSON contract](#json-contract) · [Configuration](#configuration) · [Install](#install) · [Upgrading](#upgrading)

## Quick start

```bash
curl -fsSL https://raw.githubusercontent.com/junyeong-ai/nodex/main/scripts/install.sh | bash

nodex init                  # write an annotated nodex.toml
nodex query search "auth"   # find a document
nodex check                 # run every rule; exit 1 on an error
```

Answers are JSON with an item to a line, so `head` and `rg` cut it by item. Add `--pretty` to
indent it, `--help` for the flags of any command.

## How it works

```mermaid
flowchart LR
  subgraph repo["Your repository"]
    direction TB
    md["Markdown<br/>frontmatter + links"]
    cfg["nodex.toml<br/>your rules"]
    git[("git history")]
    md ~~~ cfg ~~~ git
  end
  repo --> query["<b>query</b><br/>ask the graph"]
  repo --> check["<b>check</b><br/>judge a draft, a commit, a range"]
  repo --> write["<b>scaffold · rename · retarget · lifecycle</b><br/>write only what passes"]
  repo --> past["<b>diff · impact · history</b><br/>compare git refs"]
```

- **A document is a node.** Its `id`, `kind` and `status` come from frontmatter, or from its path.
- **A link is an edge**, from frontmatter (`supersedes`, `related`, …) or from the body. A broken one stays visible as an unresolved reference.
- **Every command reads the files as they are now.** There is no index to refresh. `nodex build` writes the graph to `graph.json` for other tools, and a cache that spares later commands parsing unchanged documents. Both go to `_index/`, which git ignores. Only `diff` and `impact` compare commits alone: what is not committed yet, `nodex check` judges.

## Example

Two decisions and a guide:

```mermaid
flowchart LR
  G["<b>guide-docs-guides-api-setup</b><br/>API Setup · active"]
  A2["<b>adr-0002-graphql-api</b><br/>GraphQL API · active"]
  A1["<b>adr-0001-rest-api</b><br/>REST API · superseded"]
  G -- references --> A2 -- supersedes --> A1
  classDef live fill:#e6f4ea,stroke:#34a853,color:#1e3a26
  classDef done fill:#eeeeee,stroke:#9e9e9e,color:#555555
  class G,A2 live
  class A1 done
```

<details>
<summary>The files behind it</summary>

`docs/decisions/0001-rest-api.md`

```markdown
---
title: REST API
status: superseded
superseded_by: adr-0002-graphql-api
created: 2025-01-10
---
# REST API
```

`docs/decisions/0002-graphql-api.md`

```markdown
---
title: GraphQL API
status: active
created: 2025-01-20
---
# GraphQL API
```

`docs/guides/api-setup.md`

```markdown
---
title: API Setup
status: active
created: 2025-02-01
---
# API Setup
Start from the [GraphQL API decision](../decisions/0002-graphql-api.md).
```

`nodex.toml`

```toml
[scope]
include = ["docs/**/*.md"]

[kinds]
allowed = ["generic", "adr", "guide"]

[statuses]
allowed = ["active", "superseded"]
terminal = ["superseded"]

[[identity.kind_rules]]
glob = "docs/decisions/**"
kind = "adr"
[[identity.kind_rules]]
glob = "docs/guides/**"
kind = "guide"
[[identity.id_rules]]
kind = "adr"
template = "adr-{stem}"

[schema]
required = ["created"]
```

</details>

| Run | Get |
|---|---|
| `nodex query chain adr-0001-rest-api` | `adr-0001-rest-api` (superseded), then `adr-0002-graphql-api` (active) |
| `nodex query backlinks adr-0002-graphql-api` | `adr-0001-rest-api`, whose `superseded_by` names it, and `guide-docs-guides-api-setup`, which links to it on line 7 |
| `nodex rename docs/decisions/0002-graphql-api.md docs/decisions/0002-graphql.md` | The file moves, its id stays, and the guide's link is rewritten |

An agent drafts a third decision and forgets `created`. Nothing is written, and the finding is typed, so it can fix the field without reading the message:

```jsonc
$ nodex check --content docs/decisions/0003-grpc-api.md=draft.md --pretty    // exit 1
{
  "rule_id": "required_field",
  "severity": "error",
  "node_id": "adr-0003-grpc-api",
  "path": "docs/decisions/0003-grpc-api.md",
  "message": "missing required field: created",
  "details": { "type": "required_field", "field": "created" }
}   // one entry of data.violations
```

## Gate changes

The same rules judge a change at every step:

```mermaid
flowchart LR
  draft["Draft"] -- "check --content" --> file["File"] -- "check --staged" --> commit["Commit"] -- "check --baseline" --> merge["Merge"]
```

| When | Run |
|---|---|
| Before saving an edit | `nodex check --content <path>=-` with the new text on stdin |
| Before deleting a file | `nodex check --remove <path>`, plus a `--content` for each document you fix with it |
| In a pre-commit hook | `nodex check --staged` |
| In CI | `nodex check --baseline <base>`, then again with `--since <base>` to judge each commit's status moves |

- **CI:** check out with `fetch-depth: 0`. `<base>` is [the commit your event is measured from](.claude/skills/nodex/reference/config.md#naming-the-baseline-for-one-run).
- **Adopting a stricter rule:** `--since <ref> --introduced` reports only what is new since `<ref>`.
- **Writing commands** ask the same question first and refuse a bad write. Only a document `scaffold` leaves with fields to fill in is written, with a warning. `scaffold`, `rename` and `retarget` take `--dry-run`.

## Commands

| Command | What it does |
|---|---|
| **Set up** | |
| `nodex init` | Write an annotated `nodex.toml` |
| `nodex build` | Write `graph.json` and the cache; `--full` ignores the old cache |
| `nodex status` | Does `graph.json` match the files? |
| `nodex classify <path>...` | The kind, id and status a path would get |
| `nodex migrate [<path>...]` | Plan frontmatter for bare files, all or those named; `--apply` writes it |
| **Find** | |
| `nodex query search <word>...` | Find documents whose id, title and tags hold every word |
| `nodex query nodes` | Filter by kind, status, tag, field or body text |
| `nodex query node <id>` | One document and its edges |
| `nodex query recent` | Documents dated within a window |
| `nodex query similar` | Documents like this one, or like a title |
| **Follow links** | |
| `nodex query backlinks <id>` | What points at it |
| `nodex query dependents <id>` | Every document that reaches it, `--depth` hops away at most (1 by default) |
| `nodex query chain <id>` | What it replaced and what replaced it |
| `nodex query neighborhood <id>` | Everything within N hops |
| `nodex query components` | Groups of connected documents |
| `nodex query covered-by <path>...` | Documents whose `covers` names this code |
| **Check health** | |
| `nodex check` | Run every rule |
| `nodex query issues` | Orphans, stale documents, broken references and rule findings in one list |
| `nodex query orphans` | Documents nothing references |
| `nodex query stale` | Documents overdue for review |
| `nodex report` | Write a readable `GRAPH.md` |
| **Compare over time** | |
| `nodex diff <a> <b>` | What changed between two git refs |
| `nodex impact <a> <b>` | What `<b>` changed since it left `<a>`, what depends on it, and every reference it broke |
| `nodex history [<id>]` | List deleted documents, or read one as it last stood; `--body` prints its text |
| **Change documents** | |
| `nodex scaffold` | Create a document with valid frontmatter |
| `nodex rename <old> <new>` | Move a file and fix the links to and from it, and its path in the code `[citations]` reads |
| `nodex retarget <old> <new>` | Point references at another document; `--supersede` also retires the old one |
| `nodex lifecycle supersede <id>` | Mark it replaced, `--to` its successor |
| `nodex lifecycle set <id>` | Change its `--status` |
| `nodex lifecycle review <id>` | Record today as its review date |

## JSON contract

```jsonc
{ "ok": true,  "data": { ... }, "warnings": [ { "code": "...", "message": "..." } ] }
{ "ok": false, "error": { "code": "...", "message": "..." } }
```

| Exit | Meaning |
|---|---|
| `0` | Success; `warnings` may still say what was not covered |
| `1` | `check` found an error |
| `2` | The command failed, or a batch write landed only in part |

Branch on `code` and `details`, not on `message`. `warnings` is absent when there are none. For typed clients, see [Generating typed clients](docs/CODEGEN.md).

<details>
<summary><b>Manifests for tools</b></summary>

| Command | Exports |
|---|---|
| `nodex export schema` | JSON Schema of your frontmatter |
| `nodex export enums` | Your kinds, statuses and field values |
| `nodex export rules` | The rules in force |
| `nodex export config` | Where documents are read, and how ids and kinds are inferred |
| `nodex export envelope-schema` | JSON Schema of every command's output |
| `nodex export commands` | Every command, flag, default and accepted value |
| `nodex export diagnostics` | Every error, warning and exit code |

</details>

<details>
<summary><b>Error codes</b></summary>

<!-- published:error-codes -->

| Code | Cause | Do |
|---|---|---|
| `ALREADY_EXISTS` | A file is already at the target path | Choose another path, or edit that file |
| `CONFIG_ERROR` | `nodex.toml` is missing or invalid, or asks for what this run cannot do: a baseline git cannot resolve, history a shallow clone lacks, an external rule that fails | Fix what the message names; in CI, set `fetch-depth: 0` |
| `CONTENT_VIOLATIONS` | The write would introduce errors | Fix the findings listed |
| `CYCLE_DETECTED` | Documents supersede each other in a circle | Remove one `supersedes` or `superseded_by` |
| `DUPLICATE_ID` | Two documents have one id | Give one its own `id` |
| `GIT_ERROR` | git failed: no repository, an unknown ref, an unmerged index, a shallow clone | Fix the repository state |
| `INTERNAL_ERROR` | A defect in nodex | Report it |
| `INVALID_ARGUMENT` | An argument is malformed, out of scope or not declared in the config, or is a `--baseline` git cannot resolve | Use what the message says is accepted |
| `INVALID_TRANSITION` | The document's status does not allow this `lifecycle` move | A terminal status is final; for another, check its kind's status flow |
| `IO_ERROR` | A file could not be read or written | Check the path and its permissions |
| `LOCKED` | The write changes what a lock holds, or an earlier change already did | Undo that change, in the commit `check --since <ref>` names where one made it, or supersede the document |
| `NOT_FOUND` | No document has this id or path, or `rename` was given a file that is not there | `nodex query search`; the message names files that did not parse |
| `PARSE_ERROR` | A document's frontmatter is missing or does not parse | Fix the frontmatter |
| `PATH_ESCAPES_ROOT` | The path leaves the project | Use a path inside it |
| `SYMLINK_TARGET` | The file to write is a symlink | Write to the real file |
| `VERSION_MISMATCH` | This nodex is outside `--check-version`, or outside `[meta] nodex_version` for a write | Install a version in the range |
| `WRITE_CONFLICT` | The document changed while the command ran | Run it again |

<!-- /published:error-codes -->

</details>

<details>
<summary><b>Warning codes</b></summary>

A warning says what the answer does not cover. The command still ran.

<!-- published:warning-codes -->

| Code | Meaning |
|---|---|
| `baseline_inert` | The baseline holds nothing to compare with, so a lock or one side of a diff did not apply |
| `binary_compat` | This nodex is outside `[meta] nodex_version`: reads run, writes refuse |
| `cache` | A cache could not be read or saved; the next run redoes the work |
| `change_start` | Where a branch left the ref it is compared with could not be established, or it holds nothing of its own |
| `config_changed` | `nodex.toml` differs between the two commits compared, and both were read under the later one |
| `file_replaced` | `scaffold --force` replaces the whole of a file already there |
| `file_skipped` | An edit was not made, or a moved link now points elsewhere or nowhere |
| `gate_suppression` | The list is filtered; `has_errors` and the exit code still count everything judged |
| `history_rebound` | A new document took over references that meant a deleted one |
| `history_unread` | Some commits could not be read, so their status moves are not judged |
| `id_changed` | A renamed document without frontmatter got a new id; references that use the old id broke |
| `kind_changed` | A renamed document got another kind from its new path; locks and rules for the old kind no longer hold it |
| `outside_range` | Errors stand that the `--since` range did not bring; they do not count in `has_errors` |
| `ranking_unscored` | Candidates without a score were left out of a ranking |
| `reference_kept` | A reference was left alone: by policy, because it records the past, or because it would point at itself |
| `scope_coverage` | A glob matched nothing, a file was not read or did not parse, or a document has no kind rule |
| `threshold_undeclared` | The listing needs a threshold the config does not set, so empty does not mean clean |
| `unmatched_term` | A path, tag, value or id in the question was not found where it was looked for |
| `violations_introduced` | `scaffold` wrote a document with fields still to fill in |

<!-- /published:warning-codes -->

</details>

## Configuration

`nodex init` writes every common key with a comment. A typical project:

```toml
[scope]
include = ["docs/**/*.md"]

[citations]                    # other files that name documents: a move repoints them
include = ["README.md", "src/**"]

[kinds]
allowed = ["generic", "guide", "adr"]

[statuses]
allowed = ["draft", "active", "superseded", "archived"]
terminal = ["superseded", "archived"]

[[identity.kind_rules]]        # the path decides the kind …
glob = "docs/decisions/**"
kind = "adr"

[[identity.id_rules]]          # … and the id: adr-0001-rest-api
kind = "adr"
template = "adr-{stem}"

[schema]
required = ["created"]
cross_field = [{ when = "status=superseded", require = "superseded_by" }]

[rules]
severity = { unresolved_reference = "error" }   # a document's broken link fails `check`
immutable_baseline = "HEAD"                     # what locks compare with

[[rules.body_immutable]]       # a decision's text is frozen once committed
name = "adr-decisions"
mode = "frozen"
trigger = "creation"
kinds = ["adr"]

[[statuses.flow]]              # and its status only moves forward
kinds = ["adr"]
initial = "draft"
transitions = { draft = ["active"], active = ["superseded", "archived"] }

# Your own program can judge documents too. nodex runs it:
# [[rules.external]]
# name = "adr-outline"
# command = ["python3", "tools/adr-outline.py"]
# kinds = ["adr"]
```

| Section | Decides |
|---|---|
| `[scope]` | Which files are documents |
| `[citations]` | Which other files (code, agent instructions) cite documents, and follow one that moves |
| `[kinds]` `[statuses]` | Allowed values, and how a status may move |
| `[identity]` `[scaffold.paths]` | The kind and id a path gives; where new documents go |
| `[parser]` | Extra relations, link patterns, wikilinks |
| `[schema]` | Required fields, types and allowed values, per kind |
| `[rules]` | Severities, locks, file naming, your own checks |
| `[detection]` | When a document is stale or orphaned, and how much a broken reference matters |
| `[output]` `[report]` `[similarity]` `[search]` | Output folder, report size, ranking |
| `[meta]` | `nodex_version`: which nodex may write here |

- **An invalid file never half-works:** every command that reads it stops with `CONFIG_ERROR`.
- **A valid file can still do less than you expect.** Read [locks](.claude/skills/nodex/reference/config.md#diff-aware-rules), [status flow](.claude/skills/nodex/reference/config.md#status-flow) and the rest of the [configuration reference](.claude/skills/nodex/reference/config.md) before relying on it.
- **Do not run nodex in a repository you do not trust** before reading its `[[rules.external]]`.

## Install

```bash
# macOS, Linux
curl -fsSL https://raw.githubusercontent.com/junyeong-ai/nodex/main/scripts/install.sh | bash
```

```powershell
# Windows
iwr -useb https://raw.githubusercontent.com/junyeong-ai/nodex/main/scripts/install.ps1 | iex
```

| | |
|---|---|
| **Installs** | The binary to `~/.local/bin`, and the Claude Code skill to `~/.claude/skills` |
| **Skill location** | `--skill user`, `project` or `none` (Windows: `-Skill`) |
| **Platforms** | macOS, Linux and Windows, each on x86_64 and arm64 |
| **From source** | `cargo install --path nodex-cli` |
| **Pin in CI** | `nodex --check-version ">=0.79, <0.80" build` |
| **Uninstall** | `scripts/uninstall.sh` (Windows: `uninstall.ps1`) |

## Upgrading

1. Read **Compatibility** in the [release notes](https://github.com/junyeong-ai/nodex/releases).
2. Run `nodex check` in each project. It names a config key that no longer exists.
3. Regenerate typed clients from `nodex export envelope-schema`.

## Contributing

Run `./scripts/check.sh` before pushing. `CLAUDE.md` holds the rules no check enforces.

[MIT](LICENSE)
