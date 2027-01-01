use schemars::JsonSchema;
use serde::Serialize;

use crate::config::SearchWeights;
use crate::model::Graph;

use super::NodeRef;

/// One keyword hit with the matched fields' contributions to its additive score.
#[derive(Debug, serde::Serialize, JsonSchema)]
pub struct SearchEntry {
    #[serde(flatten)]
    pub node: NodeRef,
    pub score: f64,
    pub components: SearchComponents,
}

/// A field is omitted when it holds no word of the search. At least one field
/// contributes to every returned entry.
#[derive(Debug, Clone, Serialize, JsonSchema)]
pub struct SearchComponents {
    /// Weight contributed by the id match — `id_exact` when the id
    /// equals the search, else `id_partial` for the share of its words the id
    /// holds.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub id: Option<f64>,
    /// Weight contributed by the title match — `title_exact` for an
    /// equal title, else `title_partial` for the share of its words the title
    /// holds.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub title: Option<f64>,
    /// `tag` weight for the share of its words some tag holds.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tags: Option<f64>,
}

/// Search id, title and tags by the words of `text`, each a literal
/// case-insensitive substring that some field has to hold: the words may stand
/// in different fields, and a document missing one is no match. Scores add the
/// configured weights of the fields, each in the share of the words it holds,
/// so a title holding them all outranks one that holds half.
///
/// A `text` of no word matches nothing.
pub fn search(
    graph: &Graph,
    weights: &SearchWeights,
    text: &str,
    statuses: Option<&[String]>,
) -> Vec<SearchEntry> {
    let text = text.trim().to_lowercase();
    let words: Vec<&str> = text.split_whitespace().collect();
    let mut results: Vec<SearchEntry> = graph
        .nodes()
        .values()
        .filter(|node| {
            if let Some(statuses) = statuses
                && !statuses.is_empty()
                && !statuses.iter().any(|s| s == node.status.as_str())
            {
                return false;
            }
            true
        })
        .filter_map(|node| {
            let id = node.id.to_lowercase();
            let title = node.title.to_lowercase();
            let tags: Vec<String> = node.tags.iter().map(|tag| tag.to_lowercase()).collect();
            let in_tags = |word: &str| tags.iter().any(|tag| tag.contains(word));
            let held = |word: &&str| id.contains(*word) || title.contains(*word) || in_tags(word);
            if words.is_empty() || !words.iter().all(held) {
                return None;
            }

            let share = |weight: f64, holds: &dyn Fn(&str) -> bool| {
                let count = words.iter().filter(|word| holds(word)).count();
                (count > 0).then_some(weight * count as f64 / words.len() as f64)
            };
            let named = |field: &str, exact: f64, partial: f64| match field == text {
                true => Some(exact),
                false => share(partial, &|word| field.contains(word)),
            };
            let id = named(&id, weights.id_exact, weights.id_partial);
            let title = named(&title, weights.title_exact, weights.title_partial);
            let tags = share(weights.tag, &in_tags);
            let score = id.unwrap_or(0.0) + title.unwrap_or(0.0) + tags.unwrap_or(0.0);

            Some(SearchEntry {
                node: NodeRef::from_node(node),
                score,
                components: SearchComponents { id, title, tags },
            })
        })
        .collect();

    results.sort_by(|a, b| {
        b.score
            .partial_cmp(&a.score)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then_with(|| a.node.id.cmp(&b.node.id))
    });

    results
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{Graph, GraphMeta, Kind, Node, Status};
    use indexmap::IndexMap;
    use std::collections::BTreeMap;
    use std::path::PathBuf;

    fn node(id: &str, title: &str, tags: &[&str]) -> Node {
        Node {
            id: id.to_string(),
            path: PathBuf::from(format!("{id}.md")),
            title: title.to_string(),
            kind: Kind::new("generic"),
            status: Status::new("active"),
            created: None,
            updated: None,
            reviewed: None,
            owner: None,
            tags: tags.iter().map(|t| t.to_string()).collect(),
            superseded_by: None,
            supersedes: vec![],
            implements: vec![],
            related: vec![],
            covers: vec![],
            orphan_ok: false,
            attrs: BTreeMap::new(),
            frontmatter_relations: Default::default(),
            parse_issues: vec![],
            inferred_fields: vec![],
            body_hash: String::new(),
            content_hash: String::new(),
            body_lines_hash: vec![],
            body_start_line: 1,
        }
    }

    fn graph(nodes: Vec<Node>) -> Graph {
        let mut map = IndexMap::new();
        for n in nodes {
            map.insert(n.id.clone(), n);
        }
        Graph::new(map, vec![], Vec::new(), GraphMeta::default())
    }

    #[test]
    fn score_is_the_additive_sum_of_matched_field_weights() {
        let w = SearchWeights::default();
        // id partial (1.5) + title partial (1.0) + tag (0.5) = 3.0.
        let g = graph(vec![node("auth-guide", "Auth Guide", &["auth"])]);
        let hits = search(&g, &w, "auth", None);
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].score, w.id_partial + w.title_partial + w.tag);
        assert_eq!(hits[0].components.id, Some(w.id_partial));
        assert_eq!(hits[0].components.title, Some(w.title_partial));
        assert_eq!(hits[0].components.tags, Some(w.tag));
    }

    #[test]
    fn every_word_has_to_stand_in_some_field() {
        let w = SearchWeights::default();
        let g = graph(vec![
            node("both", "Auth session", &[]),
            node("parted", "Session store", &["auth"]),
            node("half", "Session", &[]),
            node("exact", "Session auth", &[]),
        ]);
        let found: Vec<(String, f64)> = search(&g, &w, " session  auth ", None)
            .into_iter()
            .map(|hit| (hit.node.id, hit.score))
            .collect();
        assert_eq!(
            found,
            [
                ("both".to_string(), w.title_partial),
                ("exact".to_string(), w.title_partial),
                ("parted".to_string(), (w.title_partial + w.tag) / 2.0),
            ]
        );
        assert_eq!(search(&g, &w, "session auth", None)[0].node.id, "exact");
        assert!(search(&g, &w, " ", None).is_empty());
    }

    #[test]
    fn exact_tier_outranks_partial_for_the_same_field() {
        let w = SearchWeights::default();
        let g = graph(vec![node("auth", "x", &[]), node("auth-extra", "y", &[])]);
        let hits = search(&g, &w, "auth", None);
        // Exact id ("auth") scores id_exact; the substring id scores
        // id_partial — exact ranks first.
        assert_eq!(hits[0].node.id, "auth");
        assert_eq!(hits[0].components.id, Some(w.id_exact));
        assert_eq!(hits[1].components.id, Some(w.id_partial));
    }

    #[test]
    fn non_matching_fields_are_absent_not_zero() {
        let w = SearchWeights::default();
        // Keyword in the title only — id and tags must be `None`, the
        // honest-absence discipline (never a fabricated 0.0).
        let g = graph(vec![node("doc-1", "Authentication", &["unrelated"])]);
        let hits = search(&g, &w, "auth", None);
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].components.id, None);
        assert_eq!(hits[0].components.title, Some(w.title_partial));
        assert_eq!(hits[0].components.tags, None);
    }

    #[test]
    fn a_match_on_a_zero_weight_field_is_still_returned() {
        // Presence, not score magnitude, gates inclusion: a config that
        // zeroes `tag` (legal as long as the weight set sums positive)
        // still surfaces a tag-only match — at score 0.0 — rather than
        // silently dropping it. Gating on `score > 0.0` would lose it.
        let w = SearchWeights {
            tag: 0.0,
            ..SearchWeights::default()
        };
        let g = graph(vec![node("doc-1", "unrelated", &["auth"])]);
        let hits = search(&g, &w, "auth", None);
        assert_eq!(
            hits.len(),
            1,
            "tag-only match must survive a 0.0 tag weight"
        );
        assert_eq!(hits[0].score, 0.0);
        assert_eq!(hits[0].components.tags, Some(0.0));
    }

    #[test]
    fn a_node_matching_nothing_is_excluded() {
        let w = SearchWeights::default();
        let g = graph(vec![node("doc-1", "unrelated", &["misc"])]);
        assert!(search(&g, &w, "auth", None).is_empty());
    }
}
