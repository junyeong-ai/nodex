use jiff::civil::Date;
use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write;

use crate::config::Config;
use crate::hash;
use crate::model::Graph;
use crate::warning::{Warning, WarningCode};

/// Collapse any interpolated field to a single line for safe insertion
/// into the report: any whitespace run — crucially a newline — becomes
/// one space, so a multi-line value cannot inject a heading or list item
/// and break the report's structure. EVERY interpolated value goes
/// through this — titles, ids, kinds, paths, and the status/kind tally
/// keys alike — because nothing constrains a hand-authored frontmatter
/// scalar (a double-quoted `id`/`status`/`kind` carrying `\n`) to a
/// single line, and the report renders straight from the graph (before
/// any `check`), so it must be robust to whatever the graph holds.
fn inline(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Render a deterministic GRAPH.md report. `warnings` are the build's: what it
/// could not read is absent from everything below.
pub fn render_markdown(
    graph: &Graph,
    config: &Config,
    warnings: &[Warning],
    today: Date,
) -> String {
    let mut out = String::new();

    // Title
    writeln!(out, "# {}", inline(&config.report.title)).unwrap();
    writeln!(out).unwrap();

    // Summary
    render_summary(&mut out, graph);
    render_coverage(&mut out, warnings);

    render_god_nodes(&mut out, graph, config);

    render_succession(&mut out, graph, config);

    // Orphans
    render_orphans(&mut out, graph, config, today);

    // Stale
    render_stale(&mut out, graph, config, today);

    // Generation hash
    let hash = compute_generation_hash(&out);
    writeln!(out, "---").unwrap();
    writeln!(out, "generation_id: {hash}").unwrap();

    out
}

fn render_summary(out: &mut String, graph: &Graph) {
    writeln!(out, "## Summary").unwrap();
    writeln!(out).unwrap();
    let leaving = (graph.edges().iter())
        .filter(|edge| edge.target.id().is_none())
        .count();
    let leaving = match leaving {
        0 => String::new(),
        edges => format!(", {edges} of them leading to no document of the graph"),
    };
    writeln!(
        out,
        "**{} nodes** · **{} edges**{leaving}",
        graph.node_count(),
        graph.edge_count()
    )
    .unwrap();
    writeln!(out).unwrap();

    // Per-status and per-kind distributions, omitted entirely when the
    // tally is empty so an empty-graph report doesn't print bare keys.
    let status_counts = tally(graph, |n| n.status.as_str());
    if !status_counts.is_empty() {
        writeln!(out, "Status: {}", format_tally(&status_counts)).unwrap();
    }
    let kind_counts = tally(graph, |n| n.kind.as_str());
    if !kind_counts.is_empty() {
        writeln!(out, "Kind: {}", format_tally(&kind_counts)).unwrap();
    }
    writeln!(out).unwrap();
}

/// What the build says it could not read or was not told to, where it says so.
fn render_coverage(out: &mut String, warnings: &[Warning]) {
    let unread: Vec<&Warning> = (warnings.iter())
        .filter(|warning| warning.code == WarningCode::ScopeCoverage)
        .collect();
    if unread.is_empty() {
        return;
    }
    writeln!(out, "## Not Covered").unwrap();
    writeln!(out).unwrap();
    for warning in unread {
        writeln!(out, "- {}", inline(&warning.message)).unwrap();
    }
    writeln!(out).unwrap();
}

/// How many of the live documents a section judged, and why not the rest.
fn render_reach(out: &mut String, graph: &Graph, config: &Config, judged: usize, rest: &str) {
    let live = (graph.nodes().values())
        .filter(|node| !config.is_terminal(node.status.as_str()))
        .count();
    let rest = match live > judged {
        true => format!(": {rest}"),
        false => String::new(),
    };
    writeln!(out).unwrap();
    writeln!(out, "Judged {judged} of {live} live documents{rest}.").unwrap();
}

/// Count nodes by the category returned from `key`.
fn tally<'a, F>(graph: &'a Graph, key: F) -> BTreeMap<&'a str, usize>
where
    F: Fn(&'a crate::model::Node) -> &'a str,
{
    let mut counts: BTreeMap<&str, usize> = BTreeMap::new();
    for node in graph.nodes().values() {
        *counts.entry(key(node)).or_default() += 1;
    }
    counts
}

fn format_tally(counts: &BTreeMap<&str, usize>) -> String {
    counts
        .iter()
        // The key is a status/kind value — `inline` it like every other
        // interpolated field, so a newline-bearing hand-authored status
        // (`status: "active\n## heading"`) can't inject structure into the
        // Summary tally.
        .map(|(k, v)| format!("{}={v}", inline(k)))
        .collect::<Vec<_>>()
        .join(" · ")
}

fn render_god_nodes(out: &mut String, graph: &Graph, config: &Config) {
    writeln!(
        out,
        "## Most Referenced Live Documents (top-{} by backlinks)",
        config.report.god_node_display_limit
    )
    .unwrap();
    writeln!(out).unwrap();

    let mut backlink_counts: Vec<(&str, usize)> = graph
        .nodes()
        .keys()
        .filter(|id| {
            graph
                .node(id)
                .map(|n| !config.is_terminal(n.status.as_str()))
                .unwrap_or(false)
        })
        .map(|id| (id.as_str(), graph.mentions_of(id).len()))
        .filter(|(_, count)| *count > 0)
        .collect();

    backlink_counts.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(b.0)));

    for (id, count) in backlink_counts
        .iter()
        .take(config.report.god_node_display_limit)
    {
        let title = graph
            .node(id)
            .map(|n| inline(&n.title))
            .unwrap_or_else(|| inline(id));
        writeln!(out, "- **{}** ({count} backlinks) — {title}", inline(id)).unwrap();
    }

    if backlink_counts.is_empty() {
        writeln!(out, "_None_").unwrap();
    }
    writeln!(out).unwrap();
}

fn render_succession(out: &mut String, graph: &Graph, config: &Config) {
    writeln!(out, "## Supersession Links").unwrap();
    writeln!(out).unwrap();
    let links: BTreeSet<_> = graph
        .edges()
        .iter()
        .filter(|edge| edge.relation == "supersedes")
        .filter_map(|edge| {
            edge.target
                .id()
                .map(|predecessor| (predecessor, edge.source.as_str()))
        })
        .collect();
    let label = |id: &str| {
        if graph
            .node(id)
            .is_some_and(|node| config.is_terminal(node.status.as_str()))
        {
            format!("~~{}~~", inline(id))
        } else {
            format!("**{}**", inline(id))
        }
    };
    for (predecessor, successor) in &links {
        writeln!(out, "- {} → {}", label(predecessor), label(successor)).unwrap();
    }
    if links.is_empty() {
        writeln!(out, "_None_").unwrap();
    }
    writeln!(out).unwrap();
}

fn render_orphans(out: &mut String, graph: &Graph, config: &Config, today: Date) {
    writeln!(out, "## Orphans").unwrap();
    writeln!(out).unwrap();

    let outcome = crate::query::detect::find_orphans(graph, config, today);
    let orphans = outcome.entries;

    if orphans.is_empty() {
        writeln!(out, "_None_").unwrap();
    } else {
        for orphan in orphans.iter().take(config.report.orphan_display_limit) {
            writeln!(
                out,
                "- {} ({}) — {}",
                inline(&orphan.node.id),
                inline(orphan.node.kind.as_str()),
                inline(&orphan.node.path)
            )
            .unwrap();
        }
        if orphans.len() > config.report.orphan_display_limit {
            writeln!(
                out,
                "- _...and {} more_",
                orphans.len() - config.report.orphan_display_limit
            )
            .unwrap();
        }
    }
    let rest = "`orphan_ok`, `orphan_ok_kinds` or `orphan_grace_days` exempts the rest";
    render_reach(out, graph, config, outcome.subjects, rest);
    writeln!(out).unwrap();
}

fn render_stale(out: &mut String, graph: &Graph, config: &Config, today: Date) {
    writeln!(out, "## Stale").unwrap();
    writeln!(out).unwrap();

    let Some(outcome) = crate::query::detect::find_stale(graph, config, today) else {
        writeln!(out, "_Not tracked — `[detection].stale_days` is not set_").unwrap();
        writeln!(out).unwrap();
        return;
    };
    let stale = outcome.entries;

    if stale.is_empty() {
        writeln!(out, "_None_").unwrap();
    } else {
        for entry in stale.iter().take(config.report.stale_display_limit) {
            writeln!(
                out,
                "- {} — reviewed {} ({} days ago)",
                inline(&entry.node.id),
                entry.reviewed,
                entry.days_since
            )
            .unwrap();
        }
        if stale.len() > config.report.stale_display_limit {
            writeln!(
                out,
                "- _...and {} more_",
                stale.len() - config.report.stale_display_limit
            )
            .unwrap();
        }
    }
    let rest = "the rest have no `reviewed` date";
    render_reach(out, graph, config, outcome.subjects, rest);
    writeln!(out).unwrap();
}

fn compute_generation_hash(content: &str) -> String {
    hash::sha256_hex(content)[..16].to_string()
}

#[cfg(test)]
mod tests {
    use super::{inline, render_succession};
    use crate::config::Config;
    use crate::model::{Edge, Graph, GraphMeta, Kind, Node, ResolvedTarget, Status};
    use indexmap::IndexMap;
    use std::collections::BTreeMap;
    use std::path::PathBuf;

    #[test]
    fn inline_collapses_newlines_so_a_title_cannot_inject_structure() {
        // A multi-line title must not break the report — a newline-borne
        // `## heading` is flattened onto the entry line instead of
        // starting a real heading.
        assert_eq!(inline("a\n## Heading"), "a ## Heading");
        assert_eq!(inline("  spaced   out \n line "), "spaced out line");
        assert_eq!(inline("plain title"), "plain title");
        assert_eq!(inline(""), "");
    }

    fn node(id: &str, superseded_by: Option<&str>) -> Node {
        Node {
            id: id.into(),
            path: PathBuf::from(format!("{id}.md")),
            title: id.into(),
            kind: Kind::new("generic"),
            status: Status::new("active"),
            created: None,
            updated: None,
            reviewed: None,
            owner: None,
            supersedes: vec![],
            superseded_by: superseded_by.map(String::from),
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

    fn supersedes_edge(newer: &str, older: &str) -> Edge {
        Edge::authored(
            newer,
            ResolvedTarget::resolved(older),
            "supersedes",
            "frontmatter:supersedes",
        )
    }

    fn graph(nodes: Vec<Node>, edges: Vec<Edge>) -> Graph {
        let mut map = IndexMap::new();
        for n in nodes {
            map.insert(n.id.clone(), n);
        }
        Graph::new(map, edges, Vec::new(), GraphMeta::default())
    }

    /// The bullet lines of a rendered "Supersession Links" section.
    fn succession_lines(out: &str) -> Vec<&str> {
        out.lines().filter(|l| l.starts_with("- ")).collect()
    }

    #[test]
    fn succession_renders_only_real_links_and_keeps_branches() {
        let g = graph(
            vec![
                node("a", None),
                node("b", None),
                node("x", None),
                node("y", None),
            ],
            vec![
                supersedes_edge("x", "a"),
                supersedes_edge("x", "b"),
                supersedes_edge("y", "x"),
            ],
        );
        let mut out = String::new();
        render_succession(&mut out, &g, &Config::default());
        assert_eq!(
            succession_lines(&out),
            ["- **a** → **x**", "- **b** → **x**", "- **x** → **y**"]
        );
    }

    #[test]
    fn succession_deduplicates_the_same_link() {
        let g = graph(
            vec![node("a", Some("x")), node("x", None)],
            vec![supersedes_edge("x", "a"), supersedes_edge("x", "a")],
        );
        let mut out = String::new();
        render_succession(&mut out, &g, &Config::default());
        assert_eq!(succession_lines(&out), ["- **a** → **x**"]);
    }

    #[test]
    fn succession_renders_none_without_links() {
        let g = graph(vec![node("solo", None)], vec![]);
        let mut out = String::new();
        render_succession(&mut out, &g, &Config::default());
        assert!(out.contains("_None_"), "no chains → _None_: {out}");
        assert!(succession_lines(&out).is_empty());
    }
}
