---
name: nodex
description: >-
  Queries, validates and edits Markdown documents governed by nodex.toml:
  finds documents and what links to them, reads deleted ones back from git,
  checks proposed frontmatter and body content before writing, scaffolds,
  renames, supersedes and retargets documents, and gates commits and CI
  ranges. Use when the project holds a nodex.toml or the user mentions nodex,
  document frontmatter validation, ADR supersession or broken document links.
allowed-tools: Bash(nodex *)
metadata:
  version: 0.79.2
---

# nodex

`nodex export commands` lists every command, `nodex <command> --help` explains its flags,
and each error says what to change; this file holds only what they do not say. Payload
shapes: `nodex export envelope-schema`. The project's kinds, statuses and rules:
`nodex export config`, `enums`, `rules`. Writing or debugging a `nodex.toml`:
`nodex init` writes one that loads and explains the common keys in it;
[reference/config.md](reference/config.md) holds the rest.

## Before running it in a repository you do not trust

`check`, `query issues` and every write, dry runs included, execute the programs
`[[rules.external]]` names. Read `nodex export rules` first; it runs nothing.

## What cannot be undone

- `scaffold --force` replaces the whole file and keeps only `id`: body, status, dates and
  tags are gone. After `ALREADY_EXISTS`, edit the file instead.
- Move a document with `nodex rename`, never `mv` or `git mv` unless its refusal says to. A
  path-derived id changes with the path, so citations break and a lock lets go: an edited
  frozen record moved this way passes `check`. Where one was and no link has been added or
  repaired since, move it back, undoing the commit that moved it, and rename it. Otherwise
  repair the rest by hand: `rename` rebases every link in the document from the place it is
  moved back to.
- After `rename`, `git add` both paths and each file in `references_updated`, which may be
  code. `git commit -am` records the deletion and leaves the new file out, as it does the
  one `scaffold` wrote.
- On `LOCKED`, undo the change the message names; for a changed decision, write a
  successor and supersede. `--baseline`, a `nodex.toml` edit and a move each make the
  refusal go away and hide the change. Undo a committed one after `git reset --soft
  <commit>^`: an amend is judged against the commit it replaces.
- No lock refuses a deletion. Before one, run `nodex check --remove <path>` with a
  `--content` pair for each citation you repair, and read `violations`: what a deletion
  breaks is a warning by default, which leaves the exit code at 0. It is silent on a
  reference an `info` policy row claims and on a path a document writes as text;
  `nodex query backlinks <id>` lists both.
- No command leaves a terminal status. `lifecycle` has no `--dry-run`: preview the new
  content with `check --content`, and undo by hand before committing.
- `orphan` and `stale_review` are not reasons to archive, and `lifecycle review` records
  that someone read the document.
- `migrate --apply` without a path writes frontmatter into every bare `.md` in scope,
  README.md included under the default scope. Name the documents, or read the plan
  `nodex migrate` prints first.

## Editing

- By hand: `nodex check --content <path>=- < new.md`, and save only on exit 0 with
  `in_scope: true`. The verdict and `violations` are for what the proposal introduces; what
  the document carried already is in `standing` alone. Read `violations` too: a new broken
  link is only a warning by default.
- A draft without `kind:` is judged as the kind its path infers, and the rules of the kind
  you meant stay silent. `nodex classify <path>` shows the inference.
- `scaffold`, `rename`, `retarget`: run `--dry-run` first and read `warnings`.
- `scaffold` and `migrate` leave out a required field they do not know, and `check` reports
  it missing. Ask for the value; a made-up one passes.
- Supersede: read `outgoing` in `nodex query node <old>` first. A specification the
  decision `implements` goes on stating the old one, and no command reports it. Create the
  successor without `supersedes`, set the status it holds once accepted, then `nodex
  retarget <old> <new> --supersede`, which records the succession on the old document.
  Retiring `<old>` first leaves nothing in force until the successor is accepted, and no
  command reports it. `lifecycle supersede` leaves every citation on the old document.

## A batch that stopped halfway

Exit 2 with `ok: true` is half applied: `failures` did not land, the rest did. Rerun only
`migrate`. Finish `retarget --supersede` with `nodex retarget <old> <new>`, and a `rename`
by editing the links `failures` names. With exit 0, `completion: partial` means some
citations still name the old path or id, and `warnings` says where. `retarget` edits
documents alone: code that names the old one is yours to read and repoint.

## Answers that are not proof

- Exit 0 from `check` is not "valid" until you have read `warnings`, `skipped_rules`, and
  the `rule_coverage` rows with `subjects: 0` or `unjudged` above 0.
  Where `baseline.changed` is 0, a lock compared each record with itself.
- `check --since` covers only what the range touched, and exits 0 beside older errors. Gate
  with `check`; `query issues` exits 0 whatever it lists.
- `NOT_FOUND` also covers a document out of scope, which `nodex classify <path>` tells.
- A listing shows a `status` nobody wrote like any other, and `query nodes --missing
  status` says which those are. After `migrate` that is every document it wrote, so one
  replaced long ago stands where its kind starts until the succession is recorded.
- `query search` matches id, title and tags; body text is `query nodes --body-contains`.
- An empty `query similar` means no shared title word, tag or neighbour, not "no duplicate".
- `query backlinks` lists every link, and under `citations` the code that names the
  document and the documents that write its path as text. Without that key `[citations]` is
  not set and no code was read, by `rename` and `check --remove` neither: `grep` for the id
  and the path. `query dependents` lists each linking document once and no citation.
- A lineage can fork: the current documents in `query chain` are those with a non-terminal
  `status`, not the last one.

## CI

- The `nodex` crate on crates.io is another project. Install with `curl -fsSL
  https://raw.githubusercontent.com/junyeong-ai/nodex/main/scripts/install.sh | bash -s --
  --version <version> --skill none --yes`, which writes to `~/.local/bin`.
- Check out with `fetch-depth: 0` and gate twice against the commit the event is measured
  from ([which one](reference/config.md#naming-the-baseline-for-one-run)): `nodex check
  --baseline <base>` for the project as it stands, and with `--since <base>` added for the
  status moves its commits made.
- A `--staged` pre-commit hook misses status moves made by `git commit --amend` and by
  merges; only the `--since` run catches them.
