//! Recency query — surface what has changed lately.
//!
//! AI agents use this to bootstrap "what happened since I was last
//! here" without scraping git log: nodes are filtered by their
//! frontmatter `created` / `updated` / `reviewed` dates and returned
//! newest-first.

use jiff::civil::Date;
use schemars::JsonSchema;
use serde::Serialize;

use crate::model::{Graph, Node};

use super::{DetectionOutcome, NodeRef};

/// Cut-off for "recent". The two constructors are mutually exclusive
/// at the type level so callers cannot pass both an absolute date and
/// a relative window.
#[derive(Debug, Clone, Copy)]
pub enum RecentSince {
    /// Last `N` days, anchored to today (inclusive).
    Days(u32),
    /// Absolute cut-off date (inclusive).
    Date(Date),
}

/// Which date field is consulted to decide whether a node is recent.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum RecentField {
    Created,
    Updated,
    Reviewed,
    /// Use whichever of `created` / `updated` / `reviewed` is newest.
    /// The default — agents typically want "what changed" rather than
    /// a specific lifecycle event.
    #[default]
    Any,
}

/// Default lookback when no explicit window is supplied. Centralised
/// here so the CLI flag's `default_value_t` and
/// [`RecentFilter::default`] cannot drift apart.
pub const DEFAULT_SINCE_DAYS: u32 = 7;

#[derive(Debug, Clone)]
pub struct RecentFilter {
    pub since: RecentSince,
    pub kind: Option<String>,
    pub field: RecentField,
}

impl Default for RecentFilter {
    fn default() -> Self {
        Self {
            since: RecentSince::Days(DEFAULT_SINCE_DAYS),
            kind: None,
            field: RecentField::default(),
        }
    }
}

#[derive(Debug, Serialize, JsonSchema)]
pub struct RecentEntry {
    #[serde(flatten)]
    pub node: NodeRef,
    /// Which date field actually matched the cut-off.
    pub field: RecentField,
    #[schemars(with = "crate::calendar::DaySchema")]
    pub date: Date,
    /// Whole days between `date` and today. Future-dated documents
    /// (clock skew, deliberate post-dating) clamp to 0 rather than
    /// surfacing a negative age callers would have to defensively
    /// handle.
    pub days_ago: u32,
}

/// Every node whose configured date field is on/after the cut-off,
/// with a relative window measured from `today`. Sorted newest-first
/// with id as a stable tie-break. A document without the date is placed in no
/// window, so it is counted `unjudged`.
pub fn find_recent(
    graph: &Graph,
    filter: &RecentFilter,
    today: Date,
) -> DetectionOutcome<RecentEntry> {
    let cutoff = match filter.since {
        RecentSince::Date(d) => Some(d),
        // `None`: the window opens before the calendar does, so every
        // date is inside it.
        RecentSince::Days(n) => crate::calendar::days_before(today, n),
    };

    let mut subjects = 0;
    let mut unjudged = 0;
    let mut entries: Vec<RecentEntry> = graph
        .nodes()
        .values()
        .filter(|node| match_kind(node, filter.kind.as_deref()))
        .filter_map(|node| {
            let Some((field, date)) = pick_field(node, filter.field) else {
                unjudged += 1;
                return None;
            };
            subjects += 1;
            cutoff
                .is_none_or(|cutoff| date >= cutoff)
                .then(|| RecentEntry {
                    node: NodeRef::from_node(node),
                    field,
                    date,
                    days_ago: super::days_between_clamped(today, date),
                })
        })
        .collect();
    entries.sort_by(|a, b| b.date.cmp(&a.date).then_with(|| a.node.id.cmp(&b.node.id)));
    DetectionOutcome {
        entries,
        subjects,
        unjudged,
    }
}

fn match_kind(node: &Node, kind: Option<&str>) -> bool {
    kind.is_none_or(|k| node.kind.as_str() == k)
}

fn pick_field(node: &Node, field: RecentField) -> Option<(RecentField, Date)> {
    match field {
        RecentField::Created => node.created.map(|d| (RecentField::Created, d)),
        RecentField::Updated => node.updated.map(|d| (RecentField::Updated, d)),
        RecentField::Reviewed => node.reviewed.map(|d| (RecentField::Reviewed, d)),
        RecentField::Any => newest_of(node),
    }
}

fn newest_of(node: &Node) -> Option<(RecentField, Date)> {
    [
        (RecentField::Updated, node.updated),
        (RecentField::Reviewed, node.reviewed),
        (RecentField::Created, node.created),
    ]
    .into_iter()
    .filter_map(|(f, d)| d.map(|d| (f, d)))
    .max_by_key(|(_, d)| *d)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{Kind, Status};
    use indexmap::IndexMap;
    use jiff::ToSpan;
    use std::collections::BTreeMap;
    use std::path::PathBuf;

    fn make_node(
        id: &str,
        kind: &str,
        created: Option<Date>,
        updated: Option<Date>,
        reviewed: Option<Date>,
    ) -> Node {
        Node {
            id: id.to_string(),
            path: PathBuf::from(format!("docs/{id}.md")),
            title: id.to_string(),
            kind: Kind::new(kind),
            status: Status::new("active"),
            created,
            updated,
            reviewed,
            owner: None,
            supersedes: vec![],
            superseded_by: None,
            implements: vec![],
            related: vec![],
            tags: vec![],
            covers: vec![],
            orphan_ok: false,
            attrs: BTreeMap::new(),
            frontmatter_relations: Default::default(),
            body_hash: String::new(),
            body_lines_hash: Vec::new(),
            body_start_line: 1,
            content_hash: String::new(),
            parse_issues: vec![],
            inferred_fields: vec![],
        }
    }

    fn graph_with(nodes: Vec<Node>) -> Graph {
        let mut map = IndexMap::new();
        for n in nodes {
            map.insert(n.id.clone(), n);
        }
        Graph::new(map, vec![], vec![], crate::model::GraphMeta::default())
    }

    #[test]
    fn cutoff_excludes_older_dates() {
        let today = crate::test_today();
        let recent = today - 2.days();
        let stale = today - 30.days();
        let g = graph_with(vec![
            make_node("recent", "adr", None, Some(recent), None),
            make_node("stale", "adr", None, Some(stale), None),
        ]);
        let filter = RecentFilter {
            since: RecentSince::Days(7),
            field: RecentField::Updated,
            ..Default::default()
        };
        let entries = find_recent(&g, &filter, today).entries;
        let ids: Vec<&str> = entries.iter().map(|e| e.node.id.as_str()).collect();
        assert_eq!(ids, vec!["recent"]);
    }

    #[test]
    fn any_field_picks_newest_date_per_node() {
        let today = crate::test_today();
        let n = make_node(
            "x",
            "adr",
            Some(today - 5.days()),
            Some(today - 1.days()), // newest
            Some(today - 3.days()),
        );
        let g = graph_with(vec![n]);
        let entries = find_recent(
            &g,
            &RecentFilter {
                since: RecentSince::Days(7),
                field: RecentField::Any,
                ..Default::default()
            },
            today,
        )
        .entries;
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].field, RecentField::Updated);
    }

    #[test]
    fn kind_filter_isolates_one_kind() {
        let today = crate::test_today();
        let g = graph_with(vec![
            make_node("a", "adr", None, Some(today), None),
            make_node("g", "guide", None, Some(today), None),
        ]);
        let entries = find_recent(
            &g,
            &RecentFilter {
                since: RecentSince::Days(7),
                kind: Some("adr".into()),
                field: RecentField::Updated,
            },
            today,
        )
        .entries;
        let ids: Vec<&str> = entries.iter().map(|e| e.node.id.as_str()).collect();
        assert_eq!(ids, vec!["a"]);
    }

    #[test]
    fn newest_first_with_id_tie_break() {
        let today = crate::test_today();
        let g = graph_with(vec![
            make_node("zzz", "adr", None, Some(today - 2.days()), None),
            make_node("aaa", "adr", None, Some(today - 1.days()), None),
            make_node("mmm", "adr", None, Some(today - 2.days()), None),
        ]);
        let entries = find_recent(
            &g,
            &RecentFilter {
                since: RecentSince::Days(7),
                field: RecentField::Updated,
                ..Default::default()
            },
            today,
        )
        .entries;
        let ids: Vec<&str> = entries.iter().map(|e| e.node.id.as_str()).collect();
        assert_eq!(ids, vec!["aaa", "mmm", "zzz"]);
    }

    #[test]
    fn a_document_without_the_date_is_counted_unjudged() {
        let g = graph_with(vec![make_node("dateless", "adr", None, None, None)]);
        let outcome = find_recent(
            &g,
            &RecentFilter {
                since: RecentSince::Days(7),
                field: RecentField::Updated,
                ..Default::default()
            },
            crate::test_today(),
        );
        assert_eq!((outcome.subjects, outcome.unjudged), (0, 1));
    }

    #[test]
    fn future_date_clamps_days_ago_to_zero() {
        // A document dated tomorrow (clock skew or post-dating) must
        // surface with `days_ago = 0`, never a negative count.
        let today = crate::test_today();
        let g = graph_with(vec![make_node(
            "future",
            "adr",
            None,
            Some(today + 2.days()),
            None,
        )]);
        let entries = find_recent(
            &g,
            &RecentFilter {
                since: RecentSince::Days(7),
                field: RecentField::Updated,
                ..Default::default()
            },
            today,
        )
        .entries;
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].days_ago, 0);
    }

    #[test]
    fn absolute_date_cutoff() {
        let cutoff = jiff::civil::date(2026, 1, 1);
        let g = graph_with(vec![
            make_node("before", "adr", None, Some(cutoff - 1.days()), None),
            make_node("on", "adr", None, Some(cutoff), None),
            make_node("after", "adr", None, Some(cutoff + 1.days()), None),
        ]);
        let entries = find_recent(
            &g,
            &RecentFilter {
                since: RecentSince::Date(cutoff),
                field: RecentField::Updated,
                ..Default::default()
            },
            crate::test_today(),
        )
        .entries;
        let ids: Vec<&str> = entries.iter().map(|e| e.node.id.as_str()).collect();
        // Inclusive of cutoff date, sorted desc.
        assert_eq!(ids, vec!["after", "on"]);
    }
}
