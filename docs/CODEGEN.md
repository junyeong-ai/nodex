# Generating typed clients

`nodex export envelope-schema` emits the draft 2020-12 JSON Schema of every answer nodex
prints: `data.envelope` is the envelope, and `data.per_command["<command>"]` the `data`
payload of one command, with the `$defs` it uses. `nodex export commands` lists the
commands by the same names.

Every release publishes both as `nodex-envelope-schema-v<version>.json` and
`nodex-commands-v<version>.json`. A release that changes either raises at least the minor
version, and its CI fails otherwise. So pin the version a client was generated from
(`nodex --check-version ">=0.75, <0.76" …`), and generate it again when you move the pin.

Give a generator the schema of one command, never the whole file.

## Python

```bash
nodex export envelope-schema | jq '.data.per_command["query.nodes"]' > query_nodes.schema.json
uvx --from datamodel-code-generator datamodel-codegen \
    --input query_nodes.schema.json --input-file-type jsonschema \
    --class-name QueryNodesData --output-model-type pydantic_v2.BaseModel \
    --output query_nodes.py
```

Name the root class yourself: the listings share one schema title.

## TypeScript

Zod reads the schema as it stands, so there is nothing to generate:

```ts
import { readFileSync } from "node:fs";
import { z } from "zod";

const { data } = JSON.parse(readFileSync("nodex-envelope-schema.json", "utf8"));
const QueryNodes = z.fromJSONSchema(data.per_command["query.nodes"]);
```

It checks a payload and infers no static type; `json-schema-to-typescript` generates one
from the same schema.

## What a client has to handle

- **Read stdout whatever the exit code.** `check` exits 1 with `ok: true` when it found an
  error, and a batch write that landed in part exits 2 with `ok: true` and a non-empty
  `failures`.
- **Not every payload is a list.** `query node`, `query issues`, `query neighborhood` and
  `query dependents` answer an object without `items` and `total`.
- **A list can be cut.** `total` counts every match, and `returned` is there only when fewer
  came back. `query recent` and `query similar` cut without a `--limit`; pass one of at least
  `total` for the rest.
- **Your own frontmatter fields** are in `attrs`, which the schema leaves open.
- **Dispatch on `code` and on `details.type`**, never on `message`.
