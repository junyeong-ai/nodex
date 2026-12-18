# nodex-cli

Thin wrapper around core: arguments, orchestration and JSON output. `rename`,
`migrate` and `retarget` compose core primitives in their command modules; guards,
planning and content writes remain in core (`plan_file` / `narrow` / `stage_plan` /
`write_plan`, `path_guard`, `reference_rewrite`). Rename's actual path move is
`std::fs::rename` between guarded paths. Its preparation stages the final
destination content (identity anchor and rebased references) and never edits the
source; that content commits after the move and before inbound references. A
failed destination commit reports a partial move (`id_stability: anchor_failed`
when the previous id could not be kept) and stops reference commits; nothing is
rolled back.

## Command and output boundaries

- `main.rs` owns the top-level Command, clap parsing and one-line dispatch.
  `commands/<name>.rs` or its submodules own every command clap type and handler.
  Global `--jobs` configures the CLI pool; embeds choose their own Rayon policy.
- `envelope.rs` is the shared encoder for nodex and contract-gate (path inclusion).
  `format.rs` owns Envelope / ItemsEnvelope and typed error classification; which
  emitter a command uses: `.claude/rules/json-output.md` (Adding Output).
  Batch writes use `emit_batch_write` and return their exit status to main so
  actual write failures keep their result and normal resource cleanup.
- Node detail uses `NodeMetadata`, with bounded body reads
  through `--body-lines`. `retarget --supersede` composes lifecycle and resolved
  reference edits before the shared mutation gate. Policy-retained relation
  fields emit `reference_kept`; locks and failed writes retain their own advisories.
- Project reads use `nodex_core::load_project` (config validation + preflight).
  Writes also require binary compatibility (`load_project_for_mutation`, or an
  explicit check where dry runs stay readable). Validate prerequisites and locate
  the write lock before acquiring it; `writes_documents` covers the first read
  through final write of mutating invocations.
- Every command that resolves a baseline flattens `commands::baseline::BaselineArg`
  and applies it wherever it loads the config it judges with, the staged index's
  included; a writing command's arm of `writes_documents` hands it to
  `ProjectLock`, which resolves the baseline before the handler does.
- `init` and export envelope-schema/commands/diagnostics load no project. Staged
  check uses the index config, and diff/impact the after ref's (Git checkouts
  below). These load `Config` from checkouts, not `load_project`: preflight is
  about the real working tree, so staged check asks it there.
- Command errors are `anyhow::Result` preserving the typed core cause through
  context wrapping; main classifies by downcast, never message text. Contracts:
  `.claude/rules/json-output.md`; new-command procedure:
  `.claude/rules/adding-a-cli-command.md`.

## Git checkouts and judgment inputs

`commands/git_checkout.rs` owns `Checkout`, `Prior`, `Current`, baseline/history
reads and their rustdoc. Keep these invariants when extending that substrate:

- A Checkout persists at the common git dir's `nodex/checkout/<n>` with a separate
  index and exclusive lock. `read-tree --reset -u` writes only tree differences.
  A git writer holds the lock through stdin (`Checkout::writer`); on Unix, a child
  surviving a killed parent retains it. Concurrent readers never share a slot.
- Checkouts are not registered worktrees; hooks do not run. Preserve operator
  conversion while disabling settings reaching outside checkout/index (sparse,
  fsmonitor, split index, submodule recursion via `Repository::checkout_command`).
  Converted files (filters, ident, encoding) depend on current config, so dropping
  a Checkout removes them. The `<n>.converted` marker recovers cleanup after a
  stopped run; staged check drops its checkout before an encoder can exit.
- Every invocation uses one `Repository` (`ensure_repository` supplies typed
  GIT_ERROR). Graph at `Repository::locate(checkout)` so nested projects stay
  scoped. Ask git whether a tree carries the project before checkout
  (`carries_project`; `ResolvedRef` for a named ref, resolved once where it
  enters, so its tree, the `--since` range and git drift's `since..HEAD` are
  asked of one commit); disk stats cannot distinguish an absent project from
  a gitlink's empty directory.
- Every ref build names its `RefRead`. A tree read as a project of its own (the
  staged index, a diff's after side, a history step) refuses a duplicate id as
  a working tree does; a step's refusal is `history_unread`. A prior state (the
  baseline, the `--introduced` ref, a diff's before side) is read against the
  judged project's graph (`Judged`; a write seam reads it as `Prior` and builds
  the working tree only when the baseline needs it), states its reach but not
  the config's fit, which is the judged build's to report, and
  `baseline_inert` names what it leaves without a node.
- `baseline_graph` builds the baseline under the judged config and retains its
  warnings. `diff_against_ref` / `baseline_diff` use that graph for reads;
  `write_baseline` passes it into `BaselineBinding::snapshot` for locks. Preserve
  typed baseline build errors; synthesize GIT_ERROR only for untyped causes.
  Diff/impact have no baseline: the after config lenses both `build_of_ref` calls.
- `BaselineResolution` is NotApplicable, Inert { warning }, or Resolved(diff plus
  ref-tagged build warnings). Every consumer handles all three. Activation and
  wording come from core `BaselineBinding`, not a second CLI derivation.
- With step rules, baseline_graph also reads history. Without an applicable
  baseline, `history` / `uncommitted_history` still feeds non-diff-aware step rules
  (status flows), while diff-aware locks skip. Snapshot locks read no steps.
  Explicit `--since` alone reads `Steps::Range`; plain check, issues and write
  gates read HEAD/MERGE_HEAD through `Steps::Uncommitted`. Read judgment receives Prior plus Current (graph + files).
- `check --since --introduced` subtracts `violations_at`: the ref graphed in a
  checkout under the checked config, judged with `ProjectHistory::at` its
  commit and, where the checked project has a baseline, against itself (an
  empty diff), without steps — the frame a check of that commit with nothing
  uncommitted judges in, so finding identity agrees. HEAD's history would
  hide a drift the range made; no diff would read every citation a lock
  protects at the ref as of unknown protection and move it to another policy
  row. A finding about the clone (`ViolationDetails::about_the_clone`) is never
  carried: the ref, judged in the same clone, meets it too.
- `check --staged` holds the index tree's checkout through judgment; baseline and
  history use a second checkout. `staged_tree` alone reads GIT_INDEX_FILE.
  `Checkout::tree_of_index` copies the operator's index before `write-tree`, which
  can lock/write its input; never mutate git commit's or the operator's index.

`commands/content_source.rs` is the single SOURCE grammar for check --content and
scaffold --body: `-` reads stdin, other paths resolve against invoking directory.
