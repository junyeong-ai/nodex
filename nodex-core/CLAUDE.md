# nodex-core

Library crate; graph, config and rule logic live here. Use the `nodex_core::*`
facade in `src/lib.rs` for tests and embeds, reaching into modules only for items
it does not export. This file records architectural boundaries; read the named
source/rustdoc for implementation details. Project-wide rules remain authoritative
in `.claude/rules/` rather than being copied here.

## Paths and guarded writes

- `path_guard::forward_str` normalizes authored paths: `\` separates components on
  every host. `forward_string` renders filesystem paths using host separators
  only; a Unix filename containing a literal backslash must remain reversible.
  Never combine these helpers.
- `normalize_doc_path` is the single write-path normalization for `scaffold
  --path`, both `rename` paths and `check --content`: fold separators, collapse
  `.`, refuse traversal/absolute paths and filesystem spelling aliases. Use its
  result for scope, identity inference, planning and writing. Case/Unicode aliases
  on insensitive volumes must not bypass exact graph comparisons.
  `filesystem_spelling` checks existing components individually, permits new
  components and does not resolve correctly spelled symlinks. Read lookup uses
  `normalize_for_lookup`, which also permits absolute paths under the root.
- Every content write uses `path_guard::stage_in_root` or its stage/commit wrapper
  `write_atomic_in_root`: documents and graph.json, GRAPH.md, cache.json,
  history.json, recorded.json, init's nodex.toml. The seam refuses final-component symlinks and
  checks root containment through ancestors; direct `std::fs::write` in a mutation
  path is a defect. Reading follows symlinks; document rewriting skips them.
- Batch rewrites use `mutate::plan_file` → `narrow` → `stage_plan` / `write_plan`.
  Planning canonicalizes both input and transformed output at `transform`, so CRLF
  cannot change how parts are split or compared. Verdicts precede writes.
  Staging prepares temporary content beside each target without replacing it;
  each commit checks the expected source revision and replaces one file atomically.
  Staging every plan prevents preparation failures from leaving earlier document
  edits, but commits can still fail: batches are not filesystem transactions.
  Preserve successful writes and report per-file failures with partial completion.
  `migrate --apply` commits each independent migration and continues after skips.
  Primitive guarantees: `src/path_guard.rs` and `src/mutate.rs` rustdoc; the CLI
  rename sequencing built on them: `nodex-cli/CLAUDE.md`.

## Git binding

`git::Repository::discover` binds repository, work tree and project prefix once
per measuring consumer, then passes that binding explicitly. Preflight may
resolve independently because it has no result channel; never rediscover per
node. `tracked_path` maps project paths to git and `locate` maps checkouts back to
the project, including projects nested inside larger repositories.

`git::bare` alone names the executable; every invocation but the probe that
lists what to clear (`overriding_variables`) goes through `scoped`
(`git::command`, `Repository::command`, `checkout_command`). These clear environment
variables that redirect/reinterpret git while retaining discovery bounds
(GIT_CEILING_DIRECTORIES / GIT_DISCOVERY_ACROSS_FILESYSTEM); clippy disallows other
process spawns except individually justified ones. Location answers use separate
single-question invocations and OS paths, never a multi-answer String split.
Bindings are validated against the project. `ref_state` requires a tree at its
prefix, not a resolving file/gitlink; document baselines come from checking out
and graphing that tree, not per-document ref reads. Variable groups and invocation
safety: `src/git.rs` rustdoc.

`Repository::file_events` (files each commit `HEAD` reaches added or removed,
`--full-history`), `held_files` (a tree's files and blobs) and `removed_since`
(what the work tree and index dropped from `HEAD`, asked of plumbing so the
operator's index is never written) are the facts history readers share. Each
admits a path by `ScopeSpelling` (the scope's patterns, since no tree is walked at
a past path) and parses a revision under the current config, the one lens `diff`
uses. Both readers read one ledger, `recorded.json`, kept per `(path, id)`:
`ProjectHistory` binds every revision added, removed or held at `HEAD` (a path to
the id recorded there last), which an `unresolved_policy` row's `history` resolves
against with `resolve_target`, and `find_history` names each `(path, id)` the
project no longer holds, so every id the bindings record and the project no
longer holds is one it names when asked; its listing keeps what was removed. A reshaped clone is refused: an absence there is not
evidence.

## Mutation verdicts and baselines

- `mutate::BaselineBinding::resolve` binds `rules.immutable_baseline` once per
  command, as `--baseline` named it for the run where it did
  (`Config::set_invocation_baseline`; `BaselineNamedBy` words and codes the
  refusal); `snapshot` pairs it with the baseline graph and is the only way to
  obtain `BaselineProbe`. The CLI's `baseline_graph` builds that graph under the
  judged project's config; both read-plane diffs and write-plane locks use it.
  An unreadable baseline is an error, not an inert lock. No work tree or no
  project at the ref is inert and disclosed on both planes, including the
  baseline build's own warnings. Activation/wiring: `src/mutate.rs` rustdoc and
  `nodex-cli/src/commands/git_checkout.rs`.
- `BaselineProbe::refusals` overlays plans and asks applicable prior-state rules:
  diff-aware locks against the baseline, step rules about the step a write would
  commit. Locks (`Rule::is_lock`) refuse absolute drift, even if it predates the
  write; other rules refuse only introduced Error-severity findings. Do not
  re-derive lock rules in a command. `Refusal::error` is how a writing command refuses
  a rule's finding, from the probe or `Introduced::refusal`: `LOCKED` where a lock
  decides, `CONTENT_VIOLATIONS` for any other rule, worded by `Refusal::explain`
  (a drift to revert, a change the lock forbids, another rule's finding). A write
  over or destroying a frozen record, which no rule reads, is `LOCKED` too
  (`Refusal::replacing_frozen`, `Refusals::destroyed`). `narrow`'s `HeldBack`
  carries the refusal. `ViolationDetails::part` identifies a
  `DocumentPart`; `narrow` holds that part and re-gates the surviving bytes.
  Document-wide findings and composed plans (`Planned::composed`, a move's
  destination) cannot be narrowed and are held whole. Run only the rules that
  feed this verdict, not a registry whose other answers are discarded.
- `frozen_at` / `frozen_record_lost` protect recreation of a frozen record that
  disappears from the project. Identity travels by id: a record moved elsewhere
  no longer occupies the old path, so a free old path is not itself frozen.
- `mutate::introduced` runs every registered rule whose configured severity is
  Error (`gate_rules`) before and after a proposal and takes a count-aware
  multiset delta (`rules::introduced_violations`). Unrelated standing violations do not block
  a write; duplicated findings still introduce another violation. Without a
  configured baseline, authored bytes compare against the working tree.
  Configured locks use the baseline probe for authored content and transformations.
  Default-only scaffold advises on findings owned by its new node; supplying
  body/fields is strict. Findings owned by other nodes or no node always refuse
  (`Introduced::owned_by_others`), irrespective of a finding's display path.
- `mutate::evicted` discloses documents a content change drops through
  `scope.conditional_exclude`. Membership is measured from the scan, over nodes
  ∪ parse failures, not inferred from missing nodes. Explicitly proposed paths
  are excluded from the advisory. Eviction itself advises rather than refuses;
  an error-classified dangling reference it introduces still refuses normally.
  Every gated write surfaces `Introduced::advisories`; `check --content`, which
  runs `rules::introduced_violations` directly, appends `mutate::evicted` itself
  (`nodex-cli/src/commands/check.rs`), so an advisory added to one goes to both.
- `migrate` asks the introduced gate over its whole batch. Injected defaults
  preserve the fields each bare document already inferred, so nodex's own rules
  find nothing it introduces; a refusal comes from a rule that reads bytes, an
  external one. The conditional-exclude parent probe must use the same
  frontmatter parser and `parser::Completion` as builds; a separate YAML/default
  interpretation could change scope during migration.
- Seam-specific guards remain only when they are a strict subset of the rule
  gate and provide a remedy it cannot express. Do not duplicate naming/schema
  rules. `model::validate_explicit_id` protects scaffold/retarget ids against
  trim instability and reference metacharacters; custom reference replacements
  additionally require a parser round trip.

## Rule population, findings and history

- Rules use `RuleContext { graph, config, files, history, since, steps, today,
  external }`. Filesystem probes go through `ProjectFiles`, which includes overlay
  proposals; joining the working-tree root directly judges different bytes.
  `run_rules` asks each external rule's program before any rule runs
  (`ExternalAnswers::ask`), the one reading of a pass that can fail: a program
  that cannot answer refuses the command. It hands over the bytes `files` reads
  and runs in `ProjectFiles::work_tree`, the operator's tree even for a checkout.
  Environment preflight and measurements are distinct: git/stat-backed rules are
  not graph-only computations. Diff-aware rules declare non-applicability via
  `is_applicable`; the runner records `skipped_rules`.
- `FileProbe` shares exact directory names and terminal types within one
  evaluation. Issue queries, standalone unresolved classification, rule
  evaluation and the rule runner bind its lifetime; before/after proposals and
  later invocations get fresh observations. Overlay declarations answer before
  disk observations.
- `RuleRun::subjects` and `unjudged` state reach for every evaluated rule;
  `rule_coverage` and `skipped_rules` partition the registry. Reach is measured
  before any `--since` report narrowing. Counting conventions and new-rule
  procedure: `.claude/rules/adding-a-validation-rule.md`.
- `rules::Since::Baseline` arms locks without narrowing. `Since::Narrowed` asks
  each rule's `touched_by` per finding, by default `GraphDiff::touched_ids`;
  which rules widen it and why: `.claude/rules/adding-a-validation-rule.md`
  step 4.
- Step rules (`Rule::judges_steps`) read `ancestry::Step`, never endpoint diffs.
  Every plain check, issues query and write gate judges the uncommitted change
  against HEAD and all MERGE_HEADs; staged check substitutes the committed index.
  An explicit `--since` also judges each added commit against its parents; all
  step findings survive report narrowing. A baseline neither bounds nor arms
  non-diff-aware step rules. Proposals use the step their overlay would commit.
- Merge priors come from changes since all merge bases, in the asking rule's
  sight (`Step::priors`). An untouched line claims no move, and a line moving a
  record outside the rule's scope must not displace its visible prior. Missing
  common ancestry, disagreeing bases, ambiguous records or unreadable required
  snapshots make `Priors::known` false: count unjudged, never fabricate arrival.
  A readable parent alone does not establish all priors.
- History graphs each commit under one judged config. Unparseable documents
  recover the previous record at their path (`Repository::before_change`);
  shallow cuts leave it unknown. Git-ignored documents take no committed step.
  Write guards use the document's current status as prior only outside a work
  tree or at ignored paths, and `BaselineProbe::undeclared_move` judges the step
  the write would commit. Unknown priors refuse nothing, matching the rules.
  History semantics: `src/ancestry.rs`, `src/git.rs` and CLI checkout rustdoc.
- `rules::finding_identity` compares rule, severity, node id and typed details.
  `rules::detail::Evidence<T>` compares equal regardless of value while serde and
  schema expose the underlying value. Use it only for location/rendering data,
  not subjects. Node-less subjects belong in `details`, not the display `path`.
  Parse failures keep path + digest as identity (rendered reason is evidence);
  a move of an unparseable document thus introduces a finding and is gate-refused.
  Duplicate-number conflicts retain member ids while paths are evidence.
  Field-by-field decisions: `src/rules/detail.rs`.

## Parsing, scope and cache

- `Config` owns vocabulary. Tool writers consume merged views (`required_for`,
  `types_for`, `enums_for`, `cross_field_for`, `forbidden_for`,
  `declared_fields_for`), not raw overrides.
  Read identity/status with `parser::parse_document`, never the frontmatter line
  editor. Default rendering reparses the real node after each cross-field change
  to a fixpoint; a synthetic node is not an equivalent schema reading.
- `parser::Completion::resolve_identity` completes kind before id/status.
  Fallback kind is `generic` (required in allowed vocabulary), id is
  `{kind}-{path_slug}`, status is `Config::initial_status_for(kind)` (governing flow's
  initial, global initial, then first allowed status). The parser, scope's bare-
  parent probe and lifecycle share this chain. Inferred built-ins cannot be
  meaningfully required by presence; load rejects them in required/cross-field
  require and offers `schema.require_explicit` for authored declarations.
- Declared ID relations live in `Node::frontmatter_relations` keyed by source
  field, outside `attrs`. Schema presence, locks, projections and diff must read
  that field; graph filters read its declared relation. Retarget policy and
  superseded-target exemptions are independent of resolution.
- Parser-owned field type errors become `FieldParseIssue`, read as absent and never
  enter attrs. Invalid YAML, non-mapping blocks, non-string keys and unclosed
  fences drop the node into `Graph::parse_failures`. Always-registered
  `field_parse` and `parse_failure` make both states Error findings. Readers
  degrade; writers refuse or per-file skip malformed input. Lifecycle can
  overwrite a field-level issue but cannot edit a dropped document or a document
  without frontmatter; `migrate` supplies a missing block. Exact states:
  `src/parser/frontmatter.rs` rustdoc.
- Parser entries canonicalize BOM and CRLF/CR to LF; body scans share the fence-
  aware `parser::body::iter_body_lines`. Body-derived data is extracted once at
  build time; rules do not re-read body bytes.
- Extractors count body lines; `parse_document` shifts them to file lines by
  `Node::body_start_line - 1`, the one numbering reported or accepted. Code that
  indexes the body itself (diff's annotation keys, `--body-lines`) subtracts the
  same offset.
- Config kind filters with empty = unrestricted use `model::kind_allowed` /
  `Node::matches_kinds`; overrides use membership and cannot have empty kinds.
  Lock membership is `rules::lock_holds`, which applies a block's kind filter and
  `Config::lock_arms`.
- `builder::build`, `build_with_overlay`, `build_of_ref` couple content source to
  persistence via private `BuildMode`. Only WorkingTree persists cache.json;
  Overlay is read-only and substitutes proposed bytes; Ref reads/writes no disk
  parse cache and confines its scan to the checkout. A Ref build's `RefRead`
  decides a duplicate id: `Project` and `Prior` refuse it; `PriorOf(judged)`
  graphs the claimant the judged project continues (same path, else same
  bytes; the path-lesser where it holds the id nowhere, none where it holds it
  elsewhere with other bytes), binds the other claimants' paths to it and names
  them in `BuildOutcome::duplicate_ids`. A prior read (`Prior`, `PriorOf`)
  states its reach and leaves `scope_coverage`'s declaration and
  classification warnings to the judged build.
  Session reuse keys on the read and the judged project. All modes share the
  private scanner authority, so proposals and real post-write builds agree on
  membership.
  With directory links enabled, proposals resolve by filesystem entry even when
  only one spelling is admitted: a proposal can name it through an excluded
  subtree. Scope, conditional exclusion and parsing must read the same bytes.
- `BuildSession` reuses parsing and prepared patterns within one invocation.
  Overlay loads the disk parse cache once, checks actual-byte hashes and never
  persists proposals. Complete-outcome reuse is Ref-only, conditional on actual
  scoped bytes, paths, config/version and scan disclosures matching; git content
  conversions precede those reads. See `src/builder/mod.rs`.
- `parser::ParseConfig::cache_key` is SHA-256 of parsing inputs + binary version:
  identity, initial-status inputs, parser, annotations and body-line inputs.
  Order-critical reordering invalidates; whitespace/check-only tuning does not.
  Cache-shape mismatch (`CACHE_SCHEMA_VERSION`, `builder/cache.rs`) discards it
  for a cold rebuild, never an error. `graph_config_hash` adds `ScanConfig`
  (scope, output dir, and conditional-exclusion status/completion inputs) and
  becomes `GraphMeta::config_hash`. Parse cache and snapshot provenance are
  different projections. `ScopeMembership` / `IdentityParse` destructure fields
  exhaustively so additions require an explicit projection decision.
  Source: `src/parser/mod.rs`, `src/builder/scanner.rs`, `src/builder/mod.rs`.
- Static admission and descent share `WalkPolicy`. Skip a directory only when
  no descendant can be admitted: include literal prefixes bound reachability,
  and compiled exclude regexes must prove the prefix covers every descendant.
  A prefix compiled in isolation can change recursive wildcard semantics.
  File-only exclusions do not prune directories. Diagnostics describe reached
  entries, not skipped subtrees. See `builder/scanner.rs` and
  `directory_pruning_bounds_the_walk_without_changing_documents`.
- Hidden admission (`hidden_admitted`) asks each matching include glob whether
  replacing a segment's leading dot loses the match. Walk hints
  (`IncludeLead::may_hold_hidden`, `could_reach`) may walk wider, never narrower:
  every ancestor of an admitted path must be reachable. Read compiled glob
  behavior, not textual wildcard guesses; `include_leads` is shared by pruning
  and diagnostics. See scanner rustdoc and
  `the_walk_never_stops_short_of_what_admission_would_take`.
- Every corpus reader surfaces its scan's coverage/boundary warnings. Graph
  readers forward `BuildOutcome::warnings`; scan-only readers use
  `scanner::coverage_warning` / `boundary_warning`; snapshot readers forward
  `DivergenceOutcome` reach. Do not reconstruct subsets. An error has no warnings
  channel: `Error::MissingNode` carries `error::Corpus` into the NOT_FOUND message.

## Detection and rankings

- Similarity ranks positive title-token, tag and graph-neighbour overlap, never
  correctness or semantic duplication. Kind, status and directory filters precede
  ranking and do not change the target or historical evidence. Normalize over
  target-side signals only; a candidate lacking one measures zero. A target with
  no weighted signal ranks nothing and reports the unscored population. Source:
  `src/query/similar.rs`.
- Init's visible config sets startup choices, not serde defaults that erase a
  threshold's "disabled" (omitted `stale_days` / `git_drift_threshold`).
- Terminal status narrows maintenance subjects, never evidence edges. Stale,
  drift, orphan and superseded-reference exempt retired subjects; backlinks,
  unresolved-reference and cycles still read their edges. A live record cited
  only by a terminal one remains referenced.
- `rules::reference_protection` shares source-lock evidence between unresolved and superseded reference judgments. Edge `references` retain authored locations independently of logical relation deduplication; protection reads baseline and uncommitted-step priors, never historical target existence.
- Shared detectors (`find_stale_past`, `find_orphans`, `find_unresolved_edges`)
  supply both listings and rule reach. `find_stale` returns None for an undeclared
  horizon: stale query warns `threshold_undeclared`, report says untracked, and
  stale rule is absent. Missing review dates count as unjudged when the horizon
  is declared. `IssueReport` counts each gated finding through its
  violation once, including warning and error unresolved references. Info rows
  stay outside total under their policy names. Coverage assertion:
  `every_listed_finding_is_counted_once_through_its_rule`.
- `git_drift::drift_targets` resolves measured edges within the project.
  Unmeasurable targets remain explicit; `commits_since: None` is not zero.
- `ProjectHistory` is a command's one reading of git, shared across passes on
  `RuleContext::history`. Its `DriftHistory` lazily shares one indexed revision
  walk: it counts commits introducing path changes (`--full-history`, combined
  merge diffs), and applies review-date bounds to indexed dates, independent of
  time of day. Its recorded bindings are read at construction, so a failure refuses
  the command instead of moving a verdict. Both keep a `KeptFile` (history.json
  keys HEAD, binary and project prefix; recorded.json also the graph config hash)
  and extend a reachable kept reading only by new commits. A clone that cannot
  answer for its whole history (`history::incomplete_history`, the one question
  every reader asks) is refused for recorded bindings and left uncounted for
  drift (`DriftHistory::incomplete`: its documents unjudged, one node-less
  finding at the rule's severity), since drift has a typed unknown and a policy
  row has none.
  recorded.json is the one ledger of what history recorded: `find_history`
  lists from it too. Only working-tree/index check refreshes and reports cache
  IO, and `nodex history` for recorded.json; proposal gates and other readers consult without writing.
  `ProjectHistory::at` reads both at a named commit, for a judgment of the
  project that commit carried. Source: `src/history.rs`,
  `src/rules/git_drift.rs` and `src/git.rs` rustdoc.

## References and cycles

- Body extraction (`parser::body`, pulldown-cmark destinations, wikilinks/custom
  patterns, optional whole-code-span citations) is shared with rewriting.
  `ReferenceSyntax` selects the resolution contract: Markdown paths are always
  source-relative; wikilinks and configured patterns use the graph lookup ladder
  (root/relative paths, configured extensions, then bare ids). `./` forces the
  document-relative frame for graph syntax. Edges preserve the source syntax,
  decoded target and location; unresolved listings expose sought lookup names.
  `resolver::frame_and_path` refuses root anchoring before collapsing empty/`.`
  segments; `..` remains an operation in its frame. `covers` is path-only;
  built-in and declared frontmatter relations are id-only. Config prevents body
  patterns from sharing those relation names. `resolver::sought_names` / typed
  `Sought` distinguish lookup names from raw authored targets and disk-probe paths.
- `parser::destination::LocalDestination` separates path from query/fragment before
  percent-decoding the path once; external schemes and network-path references
  are outside the local graph. Extraction and rewriting share this interpretation.
  `body::Destination` pairs the decoded path and suffix with a source span after
  Markdown entity/escape parsing. Never edit using decoded offsets.
- `reference_rewrite::apply_proposals` round-trips each proposal with its own
  `ReferenceForm` in the evolving document, preserving the frontmatter boundary.
  It then verifies all original references, including untouched ones. Dependent
  captures and overlapping edits cannot silently erase another edge: a reference
  lost by a trial names the culprit and rejects that rewrite; iterations are
  bounded by newly named references. A replacement may take only a reference it
  entirely encloses and removes in its own output. Partial overlap is severed
  (`Landing::Severed`) and refused, even if similar text appears elsewhere.
- `rewrite_for_move` handles changed target path and changed referring frame in
  one pass over authored content; two sequential repoint/rebase passes would
  read generated output as original input. Bind against graph nodes, not merely
  scanned filenames. `Rewritten::rebound` examines standing references in the
  finished document and names those now bound elsewhere; a valid graph alone
  cannot reveal this change. CLI warns once per reference. `covers`, the one
  frontmatter field naming documents by path, is moved by the same answers
  (`move_covers`) on its own path-only ladder; a value naming no document is
  left, as a body link to one is.
- Destinations try original, escaped, pointy, then URI-encoded and Markdown-escaped
  spellings while retaining the query/fragment suffix; forms try their
  original frame then an explicit frame (`./` for destinations, root naming for
  captures). An un-round-trippable proposal is left visible with an advisory;
  the write gate refuses when its resulting unresolved edge is configured Error.
  Exact grammar and retention rules: `src/reference_rewrite.rs` and
  `src/parser/body.rs` rustdoc.
- `CycleDetectionRule` reads strongly connected components for configured
  acyclic relations (non-empty known vocabulary; default implements).
  Supersedes has a separate hard build error (`validate_supersedes_dag`); covers
  cannot cycle. One node-less violation per document newly caught in a cycle,
  identity = `details.member`; `region` and `via` are grouping/cut evidence, not
  a route. Ring/region identity is traversal-dependent or turns repairs into
  introduced cycles. Source/property tests: `src/rules/graph_invariants.rs` and
  `ViolationDetails::Cycle` in `src/rules/detail.rs`.

## Snapshot and output contracts

`Graph` serialization reconstructs derived adjacency via `Graph::new`. Bump
`SCHEMA_VERSION` in `src/model/graph.rs` on an on-disk shape change.
Snapshot readers validate `SnapshotHeader` before decoding graph data, independent
of JSON field order or the foreign payload's shape. Schema mismatch is typed
`GraphSchemaMismatch` (`GRAPH_OUTDATED`); invalid JSON or malformed current-schema data
remains `PARSE_ERROR`.

`src/status.rs` owns graph.json reads. `load_graph` advises on membership/config
drift; `load_current_graph` requires config, membership and exact content.
Missing = GRAPH_MISSING; drift = GRAPH_OUTDATED; failed read = its own IO_ERROR.
Neither rebuilds. Coverage is nodes ∪ parse failures; covered-but-unbuildable is
not stale. `compute_divergence` Membership does not read document bytes; Content
hashes them. `Snapshot::read_info` carries probe scope and coverage separately
from successful parsing. `Snapshot::require` escalates only a missed lookup to
Content before claiming NOT_FOUND; drift/read failure keeps its distinct remedy.
`Snapshot::body` owns revision-checked canonical reads.

Queries never mutate documents but may measure filesystem and history through detectors.
Naming: `find_*` traversal/filter, `compute_*` values, `search` text scoring;
`*Filter` pure narrowing, `*Options` ranking/selection/output-retention controls.
Listings return full core results for CLI presentation caps.
`*Outcome` carries in-process result + metadata, not a wire type; `*Result`,
`*Report`, `*Manifest`, `*Ref`, `*Entry` / `*Group` describe serialized roles.
Keep one concept stem across function/options/components/CLI args. Rule types end
in `Rule`; configured ids are `<family>/<name>`, built-ins keep the family name.
Payload authority is emitted types and `export::per_command_schemas`; output rules
live in `.claude/rules/json-output.md`. New rule procedure:
`.claude/rules/adding-a-validation-rule.md`.
