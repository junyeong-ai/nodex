//! Documented examples behave as documented: the READMEs, configuration
//! examples and the init template.

use crate::support::{
    adr, flow_project, git_runner, judged, nodex, run_envelope, run_json, scratch, write_doc,
};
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

/// Each README's example configuration loads as written and with each
/// commented example enabled.
#[test]
fn every_readme_configuration_loads_as_written_and_uncommented() {
    for (readme, heading) in [
        ("README.md", "## Configuration"),
        ("README.ko.md", "## 설정"),
    ] {
        let text = repository_text(readme);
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
        let tmp = scratch();
        assert_each_commented_family_loads(tmp.path(), &format!("{cfg}\n"), readme);
    }
}

/// The command beside each question a README opens with answers it: it runs as
/// written, each placeholder filled in, and finds what it asks about.
#[test]
fn every_question_a_readme_opens_with_is_answered() {
    let tmp = scratch();
    let root = tmp.path();
    write_doc(
        root,
        "nodex.toml",
        "[scope]\ninclude = [\"docs/**/*.md\"]\n",
    );
    write_doc(root, "docs/old.md", "---\nid: old\n---\n# Old\n");
    write_doc(root, "docs/gone.md", "---\nid: gone\n---\n# Gone\n");
    let git = git_runner(root);
    git(&["init", "-q", "-b", "main"]);
    git(&["add", "-A"]);
    git(&["commit", "-qm", "main"]);
    git(&["switch", "-qc", "branch"]);
    write_doc(
        root,
        "docs/new.md",
        "---\nid: new\nsupersedes: old\n---\n[old](old.md)\n",
    );
    fs::remove_file(root.join("docs/gone.md")).unwrap();
    git(&["add", "-A"]);
    git(&["commit", "-qm", "branch"]);

    for readme in ["README.md", "README.ko.md"] {
        let text = repository_text(readme);
        let table = (text.lines())
            .skip_while(|line| !line.starts_with("|---"))
            .skip(1)
            .take_while(|line| line.starts_with('|'));
        let mut asked = 0;
        for row in table {
            let command = row
                .split('`')
                .nth(1)
                .expect("a command in the second column");
            let id = if command.contains("history") {
                "gone"
            } else {
                "old"
            };
            let filled = command
                .replace("<id>", id)
                .replace("<old>", "docs/old.md")
                .replace("<new>", "docs/moved.md");
            let env = run_envelope(
                nodex(root)
                    .args(filled.split_whitespace().skip(1))
                    .write_stdin("# A draft\n"),
            );
            assert_eq!(env["ok"], true, "{readme}: {filled}: {env}");
            assert!(
                !env.to_string().contains("unmatched_term"),
                "{readme}: {filled}: {env}"
            );
            asked += 1;
        }
        assert!(asked >= 6, "{readme} opens with its questions");
    }
}

/// The commit the skill has CI name for each event refuses a commit that edits
/// a locked body or makes a move the flow does not declare, and accuses a
/// branch of nothing `main` did meanwhile. The rows are read from the table, so
/// one added there fails until the event it names is staged here.
#[test]
fn the_baseline_named_for_each_ci_event_refuses_what_the_event_brings_in() {
    let config_page = repository_text(".claude/skills/nodex/reference/config.md");
    let rows: Vec<(&str, &str)> = config_page
        .split_once("### Naming the baseline for one run\n")
        .expect("the section the skill and the READMEs link to")
        .1
        .split("\n## ")
        .next()
        .unwrap()
        .lines()
        .filter(|line| line.starts_with("| `"))
        .map(|row| {
            let mut cells = row.trim_matches('|').split(" | ");
            let event = cells.next().unwrap().trim();
            let base = cells.next().and_then(|cell| cell.split('`').nth(1));
            (event, base.expect("a base in the second column"))
        })
        .collect();
    assert!(rows.len() >= 4, "{rows:?}");

    let tmp = scratch();
    let root = tmp.path();
    flow_project(
        root,
        "[rules]\nimmutable_baseline = \"HEAD\"\n\
         [[rules.body_immutable]]\nname = \"body\"\nmode = \"frozen\"\n\
         trigger = \"status\"\nstatuses = [\"active\", \"superseded\"]\n",
    );
    let git = git_runner(root);
    let commit = |message: &str| {
        git(&["add", "-A"]);
        git(&["commit", "-qm", message]);
        let head = git(&["rev-parse", "HEAD"]).stdout;
        String::from_utf8(head).unwrap().trim().to_string()
    };
    git(&["init", "-q", "-b", "main"]);
    adr(root, "locked", "active", "as decided");
    adr(root, "draft", "proposed", "as drafted");
    adr(root, "accepted-later", "proposed", "as drafted");
    commit("where the branch leaves main");
    git(&["switch", "-qc", "topic"]);
    adr(root, "added", "proposed", "new");
    let before = commit("an earlier push");
    adr(root, "added", "proposed", "new and longer");
    let innocent = commit("nothing a rule refuses");
    adr(root, "locked", "active", "as rewritten");
    adr(root, "draft", "superseded", "as drafted");
    let tampered = commit("a locked body, and a move the flow does not declare");
    git(&["switch", "-q", "main"]);
    adr(root, "accepted-later", "active", "as decided");
    let main = commit("main locks a body the branch holds the draft of");
    git(&["update-ref", "refs/remotes/origin/main", &main]);

    for (event, base) in rows {
        let named = base
            .replace("${{ github.event.merge_group.base_sha }}", &main)
            .replace("${{ github.event.before }}", &before)
            .replace("${{ github.event.repository.default_branch }}", "main");
        for (pushed, standing, in_range) in [
            (&innocent, "", ""),
            (
                &tampered,
                "body_immutable/body locked",
                "body_immutable/body locked, status_transition draft",
            ),
        ] {
            match event.split('(').next().unwrap().trim() {
                "`pull_request`" | "`merge_group`" => {
                    git(&["switch", "-q", "--detach", "main"]);
                    git(&["merge", "-q", "--no-edit", pushed]);
                }
                "`push` to the default branch" | "`push` to another branch" => {
                    git(&["switch", "-q", "--detach", pushed]);
                }
                unknown => panic!("stage the event {unknown} here"),
            }
            let named = match named.strip_prefix("$(git ") {
                Some(rest) => {
                    let args: Vec<&str> = rest.trim_end_matches(')').split(' ').collect();
                    String::from_utf8(git(&args).stdout)
                        .unwrap()
                        .trim()
                        .to_string()
                }
                None => named.clone(),
            };
            let refused = |args: &[&str]| {
                let report = judged(nodex(root).arg("check").args(args));
                let errors = report["violations"].as_array().unwrap().iter();
                let mut errors: Vec<String> = errors
                    .filter(|v| v["severity"] == "error")
                    .map(|v| format!("{} {}", v["rule_id"], v["node_id"]).replace('"', ""))
                    .collect();
                errors.sort();
                errors.dedup();
                errors.join(", ")
            };
            assert_eq!(
                refused(&["--baseline", &named]),
                standing,
                "{event}: {named}"
            );
            assert_eq!(
                refused(&["--baseline", &named, "--since", &named]),
                in_range,
                "{event}: {named}"
            );
        }
    }
}

/// A file of this repository. Its line endings belong to the checkout rather
/// than to the document: a Windows checkout carries CRLF.
fn repository_text(path: &str) -> String {
    let text = fs::read_to_string(
        std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("..")
            .join(path),
    )
    .unwrap();
    nodex_core::parser::frontmatter::canonicalize(&text).into_owned()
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
        items(&backlinks, &["id", "relation", "locations"]),
        [
            json!([
                "adr-0001-rest-api",
                "superseded_by",
                ["frontmatter:superseded_by"]
            ]),
            json!(["guide-docs-guides-api-setup", "references", ["L7"]])
        ]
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
