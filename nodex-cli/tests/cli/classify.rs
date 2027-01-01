use super::support::*;
use serde_json::json;
use std::fs;

/// Each path is read from the configuration alone: the scope's verdict, and
/// for an admitted path the kind, id and status a document declaring none
/// would take, a flow's entry status included. A document's own frontmatter
/// is not read, and no graph is built or required.
#[test]
fn classify_reads_each_path_from_the_configuration_without_a_graph() {
    let tmp = scratch();
    let root = tmp.path();
    fs::write(
        root.join("nodex.toml"),
        "[scope]\ninclude = [\"docs/**/*.md\"]\nexclude = [\"docs/drafts/**\"]\n\
         [kinds]\nallowed = [\"generic\", \"adr\"]\n\
         [statuses]\nallowed = [\"proposed\", \"active\", \"superseded\"]\n\
         terminal = [\"superseded\"]\ninitial = \"active\"\n\
         [[statuses.flow]]\nkinds = [\"adr\"]\ninitial = \"proposed\"\n\
         transitions = { proposed = [\"active\"], active = [\"superseded\"] }\n\
         [[identity.kind_rules]]\nglob = \"docs/decisions/**\"\nkind = \"adr\"\n\
         [[identity.id_rules]]\nkind = \"adr\"\ntemplate = \"adr-{stem}\"\n",
    )
    .unwrap();
    write_doc(
        root,
        "docs/decisions/0001-kept.md",
        "---\nid: declared\nkind: adr\nstatus: active\n---\n# Kept\n",
    );

    let absolute = root.join("docs/decisions/0001-kept.md");
    let data = run_json(nodex(root).args([
        "classify",
        absolute.to_str().unwrap(),
        "./docs/decisions/0002-new.md",
        "docs/guide.md",
        "docs/drafts/wip.md",
        "src/main.rs",
    ]));

    assert_eq!(
        data,
        json!({
            "items": [
                {
                    "path": "docs/decisions/0001-kept.md",
                    "in_scope": true,
                    "inferred": {"kind": "adr", "id": "adr-0001-kept", "status": "proposed"}
                },
                {
                    "path": "docs/decisions/0002-new.md",
                    "in_scope": true,
                    "inferred": {"kind": "adr", "id": "adr-0002-new", "status": "proposed"}
                },
                {
                    "path": "docs/guide.md",
                    "in_scope": true,
                    "inferred": {"kind": "generic", "id": "generic-docs-guide", "status": "active"}
                },
                {"path": "docs/drafts/wip.md", "in_scope": false},
                {"path": "src/main.rs", "in_scope": false}
            ],
            "total": 5
        })
    );
    assert!(!root.join("_index").exists(), "classify wrote output");
}
