//! Documented examples behave as documented: the READMEs, configuration
//! examples and the init template.

use crate::support::{init_project, nodex, run_json, scratch, write_doc};
use serde_json::Value;
use std::fs;

#[test]
fn every_commented_init_template_example_loads_when_enabled() {
    // The tool's own documented config can never be one its own loader
    // rejects. Enumerating the families from the template itself means an
    // example added later is covered by construction rather than by someone
    // remembering to widen this test.
    let tmp = scratch();
    let root = tmp.path();
    nodex(root).arg("init").assert().success();
    let cfg = fs::read_to_string(root.join("nodex.toml")).unwrap();
    let families = commented_families(&cfg);
    assert!(
        families.contains("rules.frontmatter_immutable")
            && families.contains("rules.body_immutable")
            && families.len() >= 8,
        "the template must document the families this test exists to prove: {families:?}"
    );
    assert_each_commented_family_loads(root, &cfg, "nodex init");
}

/// Every configuration the repository documents for readers to copy — each
/// README's example and the skill's minimal config — loads as written and
/// with each commented example enabled.
#[test]
fn every_documented_configuration_loads_as_written_and_uncommented() {
    // Line endings belong to the checkout rather than to the document: a
    // Windows checkout carries CRLF, which no heading or fence below spells.
    let read = |path: &str| {
        let text = fs::read_to_string(
            std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("..")
                .join(path),
        )
        .unwrap();
        nodex_core::parser::frontmatter::canonicalize(&text).into_owned()
    };
    let mut configs = vec![(
        ".claude/skills/nodex/reference/minimal-config.toml",
        read(".claude/skills/nodex/reference/minimal-config.toml"),
    )];
    for (readme, heading) in [
        ("README.md", "## Configuration"),
        ("README.ko.md", "## 설정"),
    ] {
        let text = read(readme);
        let section = text
            .split_once(&format!("\n{heading}\n"))
            .unwrap_or_else(|| panic!("{readme} has a {heading} section"))
            .1;
        let cfg = section
            .split_once("```toml\n")
            .and_then(|(_, rest)| rest.split_once("\n```"))
            .unwrap_or_else(|| panic!("{readme}'s {heading} opens with a toml block"))
            .0;
        assert!(
            !commented_families(cfg).is_empty(),
            "{readme}: the example documents commented families"
        );
        configs.push((readme, format!("{cfg}\n")));
    }
    for (source, cfg) in configs {
        let tmp = scratch();
        assert_each_commented_family_loads(tmp.path(), &cfg, source);
    }
}

/// Every `[[family]]` a config documents only as a commented example.
fn commented_families(cfg: &str) -> std::collections::BTreeSet<&str> {
    cfg.lines()
        .filter_map(|line| line.strip_prefix("# [["))
        .filter_map(|rest| rest.strip_suffix("]]"))
        .collect()
}

/// `cfg` loads as written, and again with each commented family enabled on
/// its own — one at a time rather than all at once, so a failure names the
/// example that caused it.
fn assert_each_commented_family_loads(root: &std::path::Path, cfg: &str, source: &str) {
    let loads = |text: &str, what: &str| {
        fs::write(root.join("nodex.toml"), text).unwrap();
        let output = nodex(root).arg("build").output().expect("ran");
        let envelope: Value =
            serde_json::from_str(String::from_utf8_lossy(&output.stdout).trim()).expect("json");
        assert_eq!(
            envelope["ok"],
            true,
            "{source}: {what} must load: {}",
            envelope
                .pointer("/error/message")
                .and_then(Value::as_str)
                .unwrap_or_default()
        );
    };
    loads(cfg, "the example as written");
    for family in commented_families(cfg) {
        let opening = format!("[[{family}]]");
        let mut enabled = String::new();
        let mut inside = false;
        for line in cfg.lines() {
            let bare = line.strip_prefix("# ").unwrap_or(line);
            if bare.starts_with(&opening) {
                inside = true;
            } else if !bare.starts_with(|c: char| c.is_ascii_lowercase()) {
                inside = false;
            }
            enabled.push_str(if inside { bare } else { line });
            enabled.push('\n');
        }
        assert_ne!(enabled, cfg, "{source} {family}: nothing was enabled");
        loads(&enabled, &format!("the documented {family} example"));
    }
}

/// The READMEs' *Example*: its files, and every answer the two READMEs print
/// for them. The READMEs are not parsed, so what they print is mirrored here by
/// hand; a failure is the binary no longer answering what they print, and both
/// need the new answer.
#[test]
fn the_readme_example_answers_as_the_readmes_show() {
    use serde_json::json;
    const CONFIG: &str = r#"[scope]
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
"#;
    /// The named fields of each item a query lists.
    fn items(data: &Value, fields: &[&str]) -> Vec<Value> {
        data["items"]
            .as_array()
            .expect("a list")
            .iter()
            .map(|item| fields.iter().map(|k| item[*k].clone()).collect())
            .collect()
    }

    let tmp = scratch();
    let root = tmp.path();
    write_doc(root, "nodex.toml", CONFIG);
    write_doc(
        root,
        "docs/decisions/0001-rest-api.md",
        "---\ntitle: REST API\nstatus: superseded\nsuperseded_by: adr-0002-graphql-api\n\
         created: 2025-01-10\n---\n# REST API\n",
    );
    write_doc(
        root,
        "docs/decisions/0002-graphql-api.md",
        "---\ntitle: GraphQL API\nstatus: active\ncreated: 2025-01-20\n---\n# GraphQL API\n",
    );
    write_doc(
        root,
        "docs/guides/api-setup.md",
        "---\ntitle: API Setup\nstatus: active\ncreated: 2025-02-01\n---\n# API Setup\n\
         Start from the [GraphQL API decision](../decisions/0002-graphql-api.md).\n",
    );

    let built = run_json(nodex(root).arg("build"));
    assert_eq!(json!([built["nodes"], built["edges"]]), json!([3, 2]));

    let chain = run_json(nodex(root).args(["query", "chain", "adr-0001-rest-api"]));
    assert_eq!(
        items(&chain, &["id", "status"]),
        [
            json!(["adr-0001-rest-api", "superseded"]),
            json!(["adr-0002-graphql-api", "active"])
        ]
    );

    let backlinks = run_json(nodex(root).args(["query", "backlinks", "adr-0002-graphql-api"]));
    assert_eq!(
        items(&backlinks, &["id", "relation", "location"]),
        [json!(["guide-docs-guides-api-setup", "references", "L7"])]
    );

    write_doc(
        root,
        "draft.md",
        "---\ntitle: gRPC API\nstatus: active\n---\n# gRPC API\n",
    );
    let output = nodex(root)
        .current_dir(root)
        .args([
            "check",
            "--content",
            "docs/decisions/0003-grpc-api.md=draft.md",
        ])
        .output()
        .expect("command ran");
    assert_eq!(output.status.code(), Some(1));
    assert!(!root.join("docs/decisions/0003-grpc-api.md").exists());
    let gate: Value = serde_json::from_slice(&output.stdout).expect("stdout is JSON");
    let violations = gate["data"]["violations"].as_array().expect("a list");
    assert!(
        violations.contains(&json!({
            "rule_id": "required_field",
            "severity": "error",
            "node_id": "adr-0003-grpc-api",
            "path": "docs/decisions/0003-grpc-api.md",
            "message": "missing required field: created",
            "details": { "type": "required_field", "field": "created" }
        })),
        "{gate}"
    );

    nodex(root)
        .args([
            "rename",
            "docs/decisions/0002-graphql-api.md",
            "docs/decisions/0002-graphql.md",
        ])
        .assert()
        .success();
    let moved = fs::read_to_string(root.join("docs/decisions/0002-graphql.md")).unwrap();
    assert!(moved.contains("id: \"adr-0002-graphql-api\""), "{moved}");
    let guide = fs::read_to_string(root.join("docs/guides/api-setup.md")).unwrap();
    assert!(guide.contains("(../decisions/0002-graphql.md)"), "{guide}");
}

/// The marker the `nodex init` template documents, enabled as written: a
/// comment opening its line declares the superseded document a runbook cites
/// as history, and only its body citation of it. The syntax shown as inline
/// code, as escaped text or inside a code block declares nothing, because
/// annotations read inline code and the template's pattern is what keeps an
/// example from being read.
#[test]
fn the_documented_marker_declares_a_body_citation_history() {
    let tmp = scratch();
    let root = tmp.path();
    init_project(root);
    let template = fs::read_to_string(root.join("nodex.toml")).unwrap();
    let mut config = String::new();
    let mut in_block = false;
    let mut enabled = 0;
    let lines: Vec<&str> = template.lines().collect();
    for (i, line) in lines.iter().enumerate() {
        if *line == "# [[annotations]]" && lines.get(i + 1) == Some(&"# name = \"superseded-ok\"") {
            in_block = true;
        } else if !line.starts_with("# ") || line.starts_with("# [") {
            in_block = false;
        }
        let bare = line.strip_prefix("# ");
        match bare {
            Some(bare)
                if in_block || bare == "superseded_reference_ok_annotation = \"superseded-ok\"" =>
            {
                enabled += 1;
                config.push_str(bare);
            }
            _ => config.push_str(line),
        }
        config.push('\n');
    }
    assert_eq!(enabled, 5, "the template's marker block and key:\n{config}");
    fs::write(root.join("nodex.toml"), config).unwrap();

    for (id, successor) in [("old", "new"), ("older", "newer")] {
        write_doc(
            root,
            &format!("docs/{id}.md"),
            &format!(
                "---\nid: {id}\ntitle: {id}\nkind: generic\nstatus: superseded\n\
                 superseded_by: {successor}\n---\n# {id}\n"
            ),
        );
        write_doc(
            root,
            &format!("docs/{successor}.md"),
            &format!(
                "---\nid: {successor}\ntitle: {successor}\nkind: generic\nstatus: active\n\
                 ---\n# {successor}\n"
            ),
        );
    }
    write_doc(
        root,
        "docs/runbook.md",
        "---\nid: runbook\ntitle: Runbook\nkind: generic\nstatus: active\nrelated: [old]\n\
         ---\n# Runbook\n\n\
         <!-- superseded-ok: old the figures are its own -->\n\
         Measured in [the old decision](old.md).\n\
         Replaced by [the older decision](older.md).\n\n\
         `<!-- superseded-ok: older how a marker reads -->` declares one.\n\
         \\<!-- superseded-ok: older how a marker reads --> is escaped.\n\n\
         ```html\n<!-- superseded-ok: older how a marker reads -->\n```\n",
    );

    let data = run_json(nodex(root).arg("check"));
    let stale: Vec<(&str, &str, &str)> = data["violations"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|v| v["rule_id"] == "superseded_reference")
        .map(|v| {
            (
                v["node_id"].as_str().unwrap(),
                v["details"]["relation"].as_str().unwrap(),
                v["details"]["target"].as_str().unwrap(),
            )
        })
        .collect();
    assert_eq!(
        stale,
        [
            ("runbook", "references", "older"),
            ("runbook", "related", "old")
        ],
        "{data}"
    );
}
