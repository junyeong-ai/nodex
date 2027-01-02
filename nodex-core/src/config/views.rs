//! Merged per-kind runtime views (`types_for`, `enums_for`, `required_for`,
//! …) and the initial-status resolver — the read API `check`, `scaffold`,
//! and the parser consume. Every accessor returns the same merged view a
//! validator checked at load, so runtime and load-time never disagree.

use std::collections::{BTreeMap, BTreeSet};

use serde::Serialize;

use super::predicate::parse_when;
use super::types::*;

impl Config {
    /// Merged view: return every field-type constraint that applies to
    /// a given kind (global + first matching override). Scaffold and
    /// rules use this so every declared constraint is honoured once.
    pub fn types_for(&self, kind: &str) -> BTreeMap<String, FieldType> {
        let mut out = self.schema.types.clone();
        if let Some(ov) = self.schema_override_for(kind) {
            for (k, v) in &ov.types {
                out.insert(k.clone(), *v);
            }
        }
        out
    }

    /// Merged view: every enum constraint a project *explicitly declares*
    /// for a given kind (global `[schema]` + first matching override).
    /// Does not include the implicit `kind` / `status` vocabularies — use
    /// [`Config::effective_enums_for`] for the view the runtime enforces.
    pub fn enums_for(&self, kind: &str) -> BTreeMap<String, Vec<String>> {
        let mut out = self.schema.enums.clone();
        if let Some(ov) = self.schema_override_for(kind) {
            for (k, v) in &ov.enums {
                out.insert(k.clone(), v.clone());
            }
        }
        out
    }

    /// The *effective* enum view the runtime enforces: the explicitly
    /// declared enums ([`Config::enums_for`]) plus the implicit `kind` /
    /// `status` vocabularies backfilled from `kinds.allowed` /
    /// `statuses.allowed` when no per-kind override narrows them.
    /// Declaring `kinds.allowed` means "these and only these kinds",
    /// even without an explicit `schema.enums.kind`.
    ///
    /// The single seam for that backfill: `FieldEnumRule` (runtime check),
    /// `validate_merged_cross_fields` (load-time predicate-value check),
    /// and [`Config::allowed_statuses_for`] all read it, so the value a
    /// field may hold is identical at load time and check time — the
    /// "load mirrors runtime" invariant is enforced by construction, not
    /// by three copies of the same backfill.
    pub fn effective_enums_for(&self, kind: &str) -> BTreeMap<String, Vec<String>> {
        let mut out = self.enums_for(kind);
        out.entry("kind".to_string())
            .or_insert_with(|| self.kinds.allowed.clone());
        out.entry("status".to_string())
            .or_insert_with(|| self.statuses.allowed.clone());
        out
    }

    /// The statuses a document of `kind` may carry: the narrowing
    /// `status` enum (global `[schema]` or a `[[schema.overrides]]`
    /// block) when one is declared, else the full `statuses.allowed`
    /// set. Derived from [`Config::effective_enums_for`] so `check`'s
    /// field-enum rule and a `lifecycle` write consult one source — a
    /// transition is refused at the write seam exactly when its target
    /// status would fail the same project's `check`.
    pub fn allowed_statuses_for(&self, kind: &str) -> Vec<String> {
        self.effective_enums_for(kind)
            .remove("status")
            .expect("effective_enums_for always backfills status")
    }

    /// Merged view: every cross-field constraint that applies to a
    /// given kind. Global and override entries accumulate; an override
    /// never silently drops a global rule.
    pub fn cross_field_for(&self, kind: &str) -> Vec<CrossFieldSpec> {
        let mut out = self.schema.cross_field.clone();
        if let Some(ov) = self.schema_override_for(kind) {
            out.extend_from_slice(&ov.cross_field);
        }
        out
    }

    /// Check whether a status string is terminal.
    pub fn is_terminal(&self, status: &str) -> bool {
        self.statuses.terminal.iter().any(|t| t == status)
    }

    /// Whether an immutability block arms over a document holding `status`.
    ///
    /// The one derivation of arming. Whatever decides whether a lock holds —
    /// the rules per record, the write seams guarding a record's destruction,
    /// the load guards proving the declared transitions — asks this, so no
    /// two of them can disagree about the same record. `statuses` is the
    /// block's own set, read only under [`ImmutableTrigger::Status`].
    pub fn lock_arms(&self, trigger: ImmutableTrigger, statuses: &[String], status: &str) -> bool {
        match trigger {
            ImmutableTrigger::Terminal => self.is_terminal(status),
            ImmutableTrigger::Creation => true,
            ImmutableTrigger::Status => statuses.iter().any(|s| s == status),
        }
    }

    /// The statuses, in `statuses.allowed` order, at which a block arms:
    /// [`Self::lock_arms`] asked of each. Published beside a block's own
    /// declaration so a reader holds a record against it without restating
    /// what the trigger means.
    pub(crate) fn arming_statuses(&self, lock: LockArming<'_>) -> Vec<&str> {
        self.statuses
            .allowed
            .iter()
            .map(String::as_str)
            .filter(|status| self.lock_arms(lock.trigger, lock.statuses, status))
            .collect()
    }

    /// Judge this run's locks against `reference` in place of
    /// `rules.immutable_baseline`, exactly as if `nodex.toml` named it there:
    /// `immutable_baseline_mode` still selects the commit from it, and
    /// `immutable_history` still says what is judged. A project that names no
    /// baseline takes the defaults, as it would by naming one.
    ///
    /// Run context rather than project behaviour: which commit an event is
    /// measured from is a fact about the run — a merge group's base, the
    /// commit a push replaced — that a ref in shared config cannot state for
    /// every place the config is read. What the project decides, the locks
    /// and how a ref selects their snapshot, stays in `nodex.toml`.
    pub fn set_invocation_baseline(&mut self, reference: String) {
        self.rules.immutable_baseline = Some(reference);
        self.rules.immutable_baseline_named_by = BaselineNamedBy::Invocation;
    }

    /// Who named `rules.immutable_baseline` for this run.
    pub fn baseline_named_by(&self) -> BaselineNamedBy {
        self.rules.immutable_baseline_named_by
    }

    /// Every declared lifecycle, with disjoint kind populations.
    pub fn status_flows(&self) -> &[StatusFlowConfig] {
        &self.statuses.flow
    }

    pub fn status_flow_for(&self, kind: &str) -> Option<&StatusFlowConfig> {
        self.status_flows()
            .iter()
            .find(|flow| crate::model::kind_allowed(&flow.kinds, kind))
    }

    /// The declarations that hold a document of kind `from` and not one of
    /// `to`, as a message names each.
    pub fn held_only_as(&self, from: &str, to: &str) -> Vec<String> {
        let only = |kinds: &[String]| {
            crate::model::kind_allowed(kinds, from) && !crate::model::kind_allowed(kinds, to)
        };
        let rules = &self.rules;
        let locks = (rules
            .body_immutable
            .iter()
            .map(|lock| (&lock.name, &lock.kinds)))
        .chain((rules.frontmatter_immutable.iter()).map(|lock| (&lock.name, &lock.kinds)))
        .filter(|(_, kinds)| only(kinds))
        .map(|(name, _)| format!("the lock {name:?}"));
        let programs = (rules.external.iter())
            .filter(|rule| only(&rule.kinds))
            .map(|rule| format!("the external rule {:?}", rule.name));
        let flow = (self.status_flows().iter().any(|flow| only(&flow.kinds)))
            .then(|| "its status flow".to_string());
        let schema = (self.schema.overrides.iter().any(|block| only(&block.kinds)))
            .then(|| "its schema override".to_string());
        locks.chain(flow).chain(schema).chain(programs).collect()
    }

    /// Whether nodes of the given kind are exempt from orphan detection.
    ///
    /// Driven by `detection.orphan_ok_kinds`. Pairs with the per-instance
    /// `node.orphan_ok` opt-out so callers can express both "this entire
    /// kind is leaf-by-design" and "this specific document is exceptional".
    /// Named to mirror the field and the per-node flag, paralleling
    /// `is_terminal` ↔ `statuses.terminal`.
    pub fn is_orphan_ok_kind(&self, kind: &str) -> bool {
        self.detection.orphan_ok_kinds.iter().any(|k| k == kind)
    }

    /// Whether documents of the given kind cite superseded documents by
    /// design. Driven by `detection.superseded_reference_ok_kinds`.
    pub fn is_superseded_reference_ok_kind(&self, kind: &str) -> bool {
        self.detection
            .superseded_reference_ok_kinds
            .iter()
            .any(|k| k == kind)
    }

    /// Merged view: every required field that applies to a given kind —
    /// the global `schema.required` unioned with the first matching
    /// override's `required` (deduplicated, globals first). An override
    /// *adds* per-kind required fields and never silently drops a global
    /// one, symmetric with `types_for` / `enums_for` / `cross_field_for`
    /// and the documented "overrides merge on top of the globals"
    /// contract (`RequiredFieldRule`'s "global plus per-kind override").
    pub fn required_for(&self, kind: &str) -> Vec<String> {
        let mut out = self.schema.required.clone();
        if let Some(ov) = self.schema_override_for(kind) {
            for field in &ov.required {
                if !out.contains(field) {
                    out.push(field.clone());
                }
            }
        }
        out
    }

    /// The fields a document of `kind` must not carry: its override's
    /// `forbidden` list. `[schema]` declares none, so there is nothing to merge.
    pub fn forbidden_for(&self, kind: &str) -> &[String] {
        self.schema_override_for(kind)
            .map_or(&[], |ov| ov.forbidden.as_slice())
    }

    /// Every frontmatter field name that is *declared* for a given
    /// kind — built-in fields, plus every key referenced by `required`,
    /// `types`, `enums`, `cross_field` or `forbidden` (global + first
    /// matching override). A forbidden field is declared so that strict
    /// mode reports it once, as forbidden, rather than also as unknown.
    /// For `cross_field` the set includes both the
    /// `require` target *and* the field named on the LHS of the
    /// `when` predicate, so a rule like
    /// `when = "priority=high" require = "owner"` implicitly declares
    /// `priority` — otherwise strict mode would reject the very
    /// documents the predicate is meant to fire on. Used by
    /// [`crate::rules::schema::UnknownFieldRule`].
    pub fn declared_fields_for(&self, kind: &str) -> std::collections::BTreeSet<String> {
        let mut out: std::collections::BTreeSet<String> = BUILTIN_FRONTMATTER_FIELDS
            .iter()
            .map(|s| (*s).to_string())
            .collect();
        out.extend(
            self.parser
                .frontmatter_relations
                .iter()
                .map(|entry| entry.field.clone()),
        );
        for f in self.required_for(kind) {
            out.insert(f.clone());
        }
        for f in self.types_for(kind).keys() {
            out.insert(f.clone());
        }
        for f in self.enums_for(kind).keys() {
            out.insert(f.clone());
        }
        for cf in self.cross_field_for(kind) {
            let pred = parse_when(&cf.when).expect("validated by Config::load");
            out.insert(pred.field().to_string());
            out.insert(cf.require);
        }
        out.extend(self.forbidden_for(kind).iter().cloned());
        out
    }

    /// Union of [`Self::declared_fields_for`] across every kind in
    /// `kinds.allowed` plus the global schema (independent of kind).
    /// Used by validators that need a project-wide "is this field name
    /// known to *any* part of the schema?" question — for example,
    /// [`crate::config::RulesConfig::frontmatter_immutable`] rejects
    /// lock entries whose name is nowhere declared.
    pub fn declared_fields_universe(&self) -> std::collections::BTreeSet<String> {
        let mut out: std::collections::BTreeSet<String> = BUILTIN_FRONTMATTER_FIELDS
            .iter()
            .map(|s| (*s).to_string())
            .collect();
        // Global schema, independent of kind.
        for f in &self.schema.required {
            out.insert(f.clone());
        }
        for f in self.schema.types.keys() {
            out.insert(f.clone());
        }
        for f in self.schema.enums.keys() {
            out.insert(f.clone());
        }
        for cf in &self.schema.cross_field {
            let pred = parse_when(&cf.when).expect("validated by Config::load");
            out.insert(pred.field().to_string());
            out.insert(cf.require.clone());
        }
        // Plus every per-kind override (in case an override declares
        // fields that no global ever references).
        for kind in &self.kinds.allowed {
            out.extend(self.declared_fields_for(kind));
        }
        out
    }

    /// The override block governing `kind`, if any: what the merged views
    /// above read. Private to the config because it holds only the per-kind
    /// half, and a reader that stopped here would enforce nothing a project
    /// declares in the global `[schema]`.
    pub(super) fn schema_override_for(&self, kind: &str) -> Option<&SchemaOverride> {
        self.schema
            .overrides
            .iter()
            .find(|ov| ov.kinds.iter().any(|k| k == kind))
    }

    /// Every relation an edge in this project can run along
    /// ([`crate::model::BUILTIN_EDGE_RELATIONS`] plus the relations the
    /// project declares): the vocabulary of a setting that reads edges,
    /// `detection.git_drift_relations` and `rules.acyclic_relations`.
    pub fn edge_relations(&self) -> std::collections::BTreeSet<String> {
        self.relations_over(crate::model::BUILTIN_EDGE_RELATIONS)
    }

    /// Every relation a document in this project can write down:
    /// [`edge_relations`](Self::edge_relations) plus `superseded_by`, whose
    /// edge runs as its successor's `supersedes` once it resolves. The
    /// vocabulary of what reads the text a document names another in:
    /// `--relations` and `[[detection.unresolved_policy]]`.
    pub fn authored_relations(&self) -> std::collections::BTreeSet<String> {
        self.relations_over(crate::model::edge::AUTHORED_RELATIONS)
    }

    fn relations_over(&self, builtin: &[&str]) -> std::collections::BTreeSet<String> {
        let mut out: std::collections::BTreeSet<String> =
            builtin.iter().map(|s| (*s).to_string()).collect();
        out.extend(
            self.parser
                .frontmatter_relations
                .iter()
                .map(|entry| entry.relation().to_string()),
        );
        for lp in &self.parser.link_patterns {
            out.insert(lp.relation.clone());
        }
        out
    }

    /// The global initial status: the explicit `statuses.initial` when
    /// declared, otherwise the first `statuses.allowed` value — never
    /// inferred from the order of a `status` enum, which is a set rather
    /// than a lifecycle. Where a document of some kind starts is
    /// [`Self::initial_status_for`], which answers this for every kind no
    /// `statuses.flow` governs. `Config::validate` guarantees the result
    /// satisfies every declared `status` enum.
    pub fn initial_status(&self) -> &str {
        match &self.statuses.initial {
            Some(initial) => initial.as_str(),
            None => self
                .statuses
                .allowed
                .first()
                .map(String::as_str)
                .expect("statuses.allowed non-empty — enforced by Config::validate"),
        }
    }

    /// Where a document of `kind` starts: the governing flow's own entry
    /// point when one declares it, else the global [`Self::initial_status`].
    ///
    /// The single seam for that question. `scaffold` and `status_entry` call
    /// it; the parser's fallback for a document declaring no
    /// status holds its inputs in `parser::Completion` and answers through the same
    /// `InitialStatusInputs::initial_for`, so this stays a pure delegation — an
    /// input it starts reading joins `initial_status_inputs`, where the build
    /// cache key sees it. A tool-written document therefore passes the same
    /// config's `check` by construction rather than by two agreeing derivations.
    pub fn initial_status_for(&self, kind: &str) -> &str {
        self.initial_status_inputs().initial_for(kind)
    }

    /// Where `flow` starts: its own `initial`, else the global
    /// [`Self::initial_status`]. Read by [`Self::initial_status_for`] for
    /// the kinds the flow governs, and by `Config::validate` for the moves
    /// the flow makes from there.
    pub fn flow_entry<'a>(&'a self, flow: &'a StatusFlowConfig) -> &'a str {
        flow.initial
            .as_deref()
            .unwrap_or_else(|| self.initial_status())
    }

    /// What decides every answer of [`Self::initial_status_for`], for a key
    /// that moves exactly when one of them does: the global initial and,
    /// only where a flow's entry point differs from it, that entry point and
    /// the set of kinds the flow governs (empty governs every kind). A flow's
    /// `transitions`, and a scope whose flow starts where the global does,
    /// move no answer. An input the seam starts reading joins this in the
    /// same change.
    pub(crate) fn initial_status_inputs(&self) -> InitialStatusInputs<'_> {
        let global = self.initial_status();
        let mut inputs = InitialStatusInputs {
            global,
            flows: self
                .status_flows()
                .iter()
                .filter_map(|flow| {
                    let initial = self.flow_entry(flow);
                    (initial != global).then_some(FlowEntry {
                        kinds: &flow.kinds,
                        initial,
                    })
                })
                .collect(),
        };
        inputs.flows.sort_by_cached_key(|flow| {
            (
                flow.kinds
                    .iter()
                    .map(String::as_str)
                    .collect::<BTreeSet<_>>(),
                flow.initial,
            )
        });
        inputs
    }
}

/// See [`Config::initial_status_inputs`].
#[derive(Clone, Serialize)]
pub(crate) struct InitialStatusInputs<'a> {
    global: &'a str,
    flows: Vec<FlowEntry<'a>>,
}

impl<'a> InitialStatusInputs<'a> {
    /// Where a document of `kind` starts — the one derivation behind
    /// [`Config::initial_status_for`].
    pub(crate) fn initial_for(&self, kind: &str) -> &'a str {
        self.flows
            .iter()
            .find(|flow| crate::model::kind_allowed(flow.kinds, kind))
            .map_or(self.global, |flow| flow.initial)
    }
}

#[derive(Clone, Copy, Serialize)]
struct FlowEntry<'a> {
    #[serde(serialize_with = "as_set")]
    kinds: &'a [String],
    initial: &'a str,
}

/// The kinds a flow governs are a set: their order moves no answer.
fn as_set<S: serde::Serializer>(
    kinds: &&[String],
    serializer: S,
) -> std::result::Result<S::Ok, S::Error> {
    kinds
        .iter()
        .map(String::as_str)
        .collect::<BTreeSet<_>>()
        .serialize(serializer)
}
