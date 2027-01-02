# nodex

[English](README.md) | **한국어**

[![Release](https://img.shields.io/github/v/release/junyeong-ai/nodex)](https://github.com/junyeong-ai/nodex/releases)
[![Rust](https://img.shields.io/badge/rust-1.101.0-orange?logo=rust)](https://www.rust-lang.org)
[![License](https://img.shields.io/badge/license-MIT-green)](LICENSE)

**Markdown 문서를 조회하고 검증할 수 있는 그래프로 만듭니다. 에이전트, CI, 사람이 함께 씁니다.**

| 궁금한 것 | 실행할 명령 |
|---|---|
| 이 결정을 무엇이 대체했나? | `nodex query chain <id>` |
| 이 문서를 어디서 인용하나? | `nodex query backlinks <id>` |
| 저장하기 전에, 이 초안은 유효한가? | `nodex check --content docs/x.md=-` |
| 이 브랜치가 어떤 참조를 깨뜨리나? | `nodex impact main HEAD` |
| 링크를 깨지 않고 이 파일을 옮길 수 있나? | `nodex rename <old> <new> --dry-run` |
| 지운 문서에 뭐라고 적혀 있었나? | `nodex history <id>` |

- **로컬 바이너리 하나.** 서버도 네트워크도 필요 없습니다.
- **JSON 출력.** 모든 명령의 스키마를 공개합니다.
- **규칙은 프로젝트가 정합니다.** 문서 종류(kind), 상태(status), 필수 필드, 잠금을 `nodex.toml`에 적습니다.

[빠른 시작](#빠른-시작) · [동작 방식](#동작-방식) · [예시](#예시) · [변경 검사](#변경-검사) · [명령](#명령) · [JSON 계약](#json-계약) · [설정](#설정) · [설치](#설치) · [업그레이드](#업그레이드)

## 빠른 시작

```bash
curl -fsSL https://raw.githubusercontent.com/junyeong-ai/nodex/main/scripts/install.sh | bash

nodex init                  # 주석이 달린 nodex.toml 생성
nodex query search "auth"   # 문서 찾기
nodex check                 # 모든 규칙 검사, 오류가 있으면 종료 코드 1
```

답은 항목마다 줄을 나눈 JSON이라 `head`와 `rg`로 항목 단위로 자를 수 있습니다. `--pretty`는 들여 쓰고, `--help`는 각 명령의 플래그를 보여 줍니다.

## 동작 방식

```mermaid
flowchart LR
  subgraph repo["내 저장소"]
    direction TB
    md["Markdown<br/>frontmatter + 링크"]
    cfg["nodex.toml<br/>프로젝트 규칙"]
    git[("git 이력")]
    md ~~~ cfg ~~~ git
  end
  repo --> query["<b>query</b><br/>그래프에 질문"]
  repo --> check["<b>check</b><br/>초안, 커밋, 범위 검사"]
  repo --> write["<b>scaffold · rename · retarget · lifecycle</b><br/>통과한 변경만 쓰기"]
  repo --> past["<b>diff · impact · history</b><br/>git 시점 비교"]
```

- **문서는 노드입니다.** `id`, `kind`, `status`는 frontmatter에서 읽고, 없으면 경로로 정합니다.
- **링크는 간선입니다.** frontmatter(`supersedes`, `related` 등)와 본문에서 읽습니다. 깨진 링크는 미해결 참조로 남아 눈에 보입니다.
- **모든 명령은 지금 있는 파일을 읽습니다.** 따로 갱신할 색인이 없습니다. `nodex build`는 다른 도구가 읽을 `graph.json`과, 바뀌지 않은 문서를 다시 해석하지 않게 하는 캐시를 씁니다. 둘 다 git이 무시하는 `_index/`에 들어갑니다. `diff`와 `impact`만 커밋끼리 비교합니다. 아직 커밋하지 않은 변경은 `nodex check`가 검사합니다.

## 예시

결정 두 개와 가이드 하나입니다.

```mermaid
flowchart LR
  G["<b>guide-docs-guides-api-setup</b><br/>API Setup · active"]
  A2["<b>adr-0002-graphql-api</b><br/>GraphQL API · active"]
  A1["<b>adr-0001-rest-api</b><br/>REST API · superseded"]
  G -- references --> A2 -- supersedes --> A1
  classDef live fill:#e6f4ea,stroke:#34a853,color:#1e3a26
  classDef done fill:#eeeeee,stroke:#9e9e9e,color:#555555
  class G,A2 live
  class A1 done
```

<details>
<summary>실제 파일 보기</summary>

`docs/decisions/0001-rest-api.md`

```markdown
---
title: REST API
status: superseded
superseded_by: adr-0002-graphql-api
created: 2025-01-10
---
# REST API
```

`docs/decisions/0002-graphql-api.md`

```markdown
---
title: GraphQL API
status: active
created: 2025-01-20
---
# GraphQL API
```

`docs/guides/api-setup.md`

```markdown
---
title: API Setup
status: active
created: 2025-02-01
---
# API Setup
Start from the [GraphQL API decision](../decisions/0002-graphql-api.md).
```

`nodex.toml`

```toml
[scope]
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
```

</details>

| 실행 | 결과 |
|---|---|
| `nodex query chain adr-0001-rest-api` | `adr-0001-rest-api`(superseded), 이어서 `adr-0002-graphql-api`(active) |
| `nodex query backlinks adr-0002-graphql-api` | `superseded_by`로 가리키는 `adr-0001-rest-api`와, 7행에서 링크하는 `guide-docs-guides-api-setup` |
| `nodex rename docs/decisions/0002-graphql-api.md docs/decisions/0002-graphql.md` | 파일을 옮기고, id는 유지하고, 가이드의 링크를 고침 |

에이전트가 세 번째 결정의 초안에서 `created`를 빠뜨렸습니다. 파일은 쓰이지 않고 결과가 타입으로 나오므로, 메시지를 해석하지 않고 빠진 필드를 채울 수 있습니다.

```jsonc
$ nodex check --content docs/decisions/0003-grpc-api.md=draft.md --pretty    // 종료 코드 1
{
  "rule_id": "required_field",
  "severity": "error",
  "node_id": "adr-0003-grpc-api",
  "path": "docs/decisions/0003-grpc-api.md",
  "message": "missing required field: created",
  "details": { "type": "required_field", "field": "created" }
}   // data.violations의 항목 하나
```

## 변경 검사

초안부터 병합까지 같은 규칙으로 검사합니다.

```mermaid
flowchart LR
  draft["초안"] -- "check --content" --> file["파일"] -- "check --staged" --> commit["커밋"] -- "check --baseline" --> merge["병합"]
```

| 시점 | 실행할 명령 |
|---|---|
| 편집을 저장하기 전 | `nodex check --content <path>=-`, 새 내용은 stdin으로 전달 |
| 파일을 지우기 전 | `nodex check --remove <path>`, 함께 고칠 문서마다 `--content` 추가 |
| pre-commit 훅 | `nodex check --staged` |
| CI | `nodex check --baseline <base>`, 이어서 `--since <base>`를 더해 커밋별 상태 변경까지 검사 |

- **CI:** `fetch-depth: 0`으로 체크아웃합니다. `<base>`에는 [이벤트의 기준 커밋](.claude/skills/nodex/reference/config.md#naming-the-baseline-for-one-run)을 넣습니다.
- **더 엄격한 규칙을 도입할 때:** `--since <ref> --introduced`는 `<ref>` 이후에 새로 생긴 문제만 보고합니다.
- **쓰기 명령**도 같은 검사를 먼저 하고, 문제가 있으면 쓰지 않습니다. 채울 필드가 남은 `scaffold` 문서만 경고와 함께 씁니다. `scaffold`, `rename`, `retarget`은 `--dry-run`을 지원합니다.

## 명령

| 명령 | 하는 일 |
|---|---|
| **준비** | |
| `nodex init` | 주석이 달린 `nodex.toml` 생성 |
| `nodex build` | `graph.json`과 캐시 쓰기, `--full`은 기존 캐시 무시 |
| `nodex status` | `graph.json`이 파일과 일치하는지 확인 |
| `nodex classify <path>...` | 경로가 받게 될 kind, id, status |
| `nodex migrate [<path>...]` | frontmatter 없는 파일(전체 또는 지정한 것)에 넣을 내용 계획, `--apply`로 쓰기 |
| **찾기** | |
| `nodex query search <word>...` | 모든 단어가 id, 제목, 태그에 들어 있는 문서 |
| `nodex query nodes` | kind, status, 태그, 필드, 본문으로 거르기 |
| `nodex query node <id>` | 문서 하나와 그 간선 |
| `nodex query recent` | 날짜가 기간 안에 드는 문서 |
| `nodex query similar` | 어떤 문서나 제목과 비슷한 문서 |
| **링크 따라가기** | |
| `nodex query backlinks <id>` | 이 문서를 가리키는 문서 |
| `nodex query dependents <id>` | `--depth` 단계(기본 1) 안에서 이 문서에 닿는 모든 문서 |
| `nodex query chain <id>` | 대체한 문서와 대체된 문서의 계보 |
| `nodex query neighborhood <id>` | N단계 안의 모든 문서 |
| `nodex query components` | 서로 연결된 문서 묶음 |
| `nodex query covered-by <path>...` | `covers`에 이 코드를 적은 문서 |
| **상태 점검** | |
| `nodex check` | 모든 규칙 검사 |
| `nodex query issues` | 고립 문서, 낡은 문서, 깨진 참조, 규칙 위반을 한 목록으로 |
| `nodex query orphans` | 아무 문서도 참조하지 않는 문서 |
| `nodex query stale` | 검토 기한이 지난 문서 |
| `nodex report` | 읽기 쉬운 `GRAPH.md` 작성 |
| **시점 비교** | |
| `nodex diff <a> <b>` | 두 git 시점 사이에 바뀐 것 |
| `nodex impact <a> <b>` | `<b>`가 `<a>`에서 갈라진 뒤 바꾼 것, 그것에 의존하는 문서, 깨뜨린 참조 전부 |
| `nodex history [<id>]` | 지운 문서 목록, 또는 한 문서의 마지막 내용. `--body`는 본문만 출력 |
| **문서 변경** | |
| `nodex scaffold` | 올바른 frontmatter를 갖춘 새 문서 생성 |
| `nodex rename <old> <new>` | 파일을 옮기고 그 파일로 가는 링크와 그 파일 안의 링크, `[citations]`가 읽는 코드에 적힌 경로를 수정 |
| `nodex retarget <old> <new>` | 참조를 다른 문서로 변경, `--supersede`는 옛 문서도 대체 처리 |
| `nodex lifecycle supersede <id>` | `--to`로 지정한 문서로 대체됐다고 표시 |
| `nodex lifecycle set <id>` | `--status`로 상태 변경 |
| `nodex lifecycle review <id>` | 오늘을 검토일로 기록 |

## JSON 계약

```jsonc
{ "ok": true,  "data": { ... }, "warnings": [ { "code": "...", "message": "..." } ] }
{ "ok": false, "error": { "code": "...", "message": "..." } }
```

| 종료 코드 | 의미 |
|---|---|
| `0` | 성공. 검사하지 못한 범위는 `warnings`에 나올 수 있음 |
| `1` | `check`가 오류를 찾음 |
| `2` | 명령이 실패했거나, 여러 파일 쓰기가 일부만 끝남 |

분기는 `message`가 아니라 `code`와 `details`로 합니다. 경고가 없으면 `warnings` 키도 없습니다. 타입이 있는 클라이언트를 만들려면 [타입 클라이언트 생성](docs/CODEGEN.md)을 참고합니다.

<details>
<summary><b>도구에 넘길 명세</b></summary>

| 명령 | 내보내는 것 |
|---|---|
| `nodex export schema` | 프로젝트 frontmatter의 JSON Schema |
| `nodex export enums` | kind, status, 필드의 허용 값 |
| `nodex export rules` | 적용 중인 규칙 |
| `nodex export config` | 문서를 읽는 위치와 id, kind를 정하는 방식 |
| `nodex export envelope-schema` | 모든 명령 출력의 JSON Schema |
| `nodex export commands` | 모든 명령과 플래그, 기본값, 허용 값 |
| `nodex export diagnostics` | 모든 오류, 경고, 종료 코드 |

</details>

<details>
<summary><b>오류 코드</b></summary>

<!-- published:error-codes -->

| 코드 | 원인 | 할 일 |
|---|---|---|
| `ALREADY_EXISTS` | 대상 경로에 이미 파일이 있음 | 다른 경로를 쓰거나 그 파일을 편집 |
| `CONFIG_ERROR` | `nodex.toml`이 없거나 잘못됐거나, 이번 실행으로는 할 수 없는 것을 요구함: git이 찾지 못하는 기준선, shallow clone에 없는 이력, 실패한 외부 규칙 | 메시지가 짚은 곳을 수정. CI에서는 `fetch-depth: 0` 설정 |
| `CONTENT_VIOLATIONS` | 쓰면 새 오류가 생김 | 나열된 문제를 수정 |
| `CYCLE_DETECTED` | 문서들이 서로를 돌아가며 대체함 | `supersedes`나 `superseded_by` 하나를 제거 |
| `DUPLICATE_ID` | 두 문서의 id가 같음 | 한쪽에 고유한 `id` 지정 |
| `GIT_ERROR` | git 실패: 저장소가 아님, 없는 ref, 충돌이 남은 index, shallow clone | 저장소 상태를 수정 |
| `INTERNAL_ERROR` | nodex의 결함 | 이슈로 신고 |
| `INVALID_ARGUMENT` | 인자의 형식이 틀렸거나, 범위 밖이거나, 설정에 선언되지 않았거나, git이 찾지 못하는 `--baseline`임 | 메시지가 알려 주는 허용 값을 사용 |
| `INVALID_TRANSITION` | 문서의 현재 상태에서 할 수 없는 `lifecycle` 변경 | 종료 상태는 바꿀 수 없음. 그 밖에는 그 kind의 상태 흐름을 확인 |
| `IO_ERROR` | 파일을 읽거나 쓰지 못함 | 경로와 권한을 확인 |
| `LOCKED` | 잠긴 부분을 바꾸는 쓰기이거나, 앞선 변경이 이미 바꿔 놓음 | 바꾼 내용을 되돌림. 커밋이 바꿨다면 `check --since <ref>`가 가리키는 커밋을 다시 작성. 바뀐 결정은 새 문서로 대체 |
| `NOT_FOUND` | 그 id나 경로의 문서가 없거나, `rename`으로 옮길 파일이 없음 | `nodex query search`로 찾기. 해석하지 못한 파일은 메시지가 알려 줌 |
| `PARSE_ERROR` | 문서의 frontmatter가 없거나 해석되지 않음 | frontmatter 수정 |
| `PATH_ESCAPES_ROOT` | 경로가 프로젝트를 벗어남 | 프로젝트 안의 경로를 사용 |
| `SYMLINK_TARGET` | 쓰려는 파일이 심볼릭 링크임 | 실제 파일에 쓰기 |
| `VERSION_MISMATCH` | nodex 버전이 `--check-version` 범위 밖이거나, 쓰기에서 `[meta] nodex_version` 범위 밖임 | 범위 안의 버전을 설치 |
| `WRITE_CONFLICT` | 명령이 도는 동안 문서가 바뀜 | 다시 실행 |

<!-- /published:error-codes -->

</details>

<details>
<summary><b>경고 코드</b></summary>

경고는 답이 다루지 못한 부분을 알려 줍니다. 명령 자체는 실행된 상태입니다.

<!-- published:warning-codes -->

| 코드 | 의미 |
|---|---|
| `baseline_inert` | 기준선에 비교할 것이 없어 잠금이나 비교의 한쪽이 적용되지 않음 |
| `binary_compat` | nodex 버전이 `[meta] nodex_version` 범위 밖: 읽기는 실행, 쓰기는 거부 |
| `cache` | 캐시를 읽거나 저장하지 못함. 다음 실행이 그 작업을 다시 함 |
| `change_start` | 브랜치가 비교 대상 ref에서 갈라진 지점을 확인하지 못했거나, 브랜치에 고유한 변경이 없음 |
| `config_changed` | 비교하는 두 커밋의 `nodex.toml`이 다름. 둘 다 나중 설정으로 읽었음 |
| `file_replaced` | `scaffold --force`가 이미 있는 파일을 통째로 바꿈 |
| `file_skipped` | 편집하지 못했거나, 옮긴 링크가 다른 곳을 가리키거나 아무 곳도 가리키지 않음 |
| `gate_suppression` | 목록이 걸러진 상태임. `has_errors`와 종료 코드는 검사한 전체를 기준으로 함 |
| `history_rebound` | 지운 문서를 뜻하던 참조를 새 문서가 넘겨받음 |
| `history_unread` | 읽지 못한 커밋이 있어 그 커밋의 상태 변경은 검사하지 못함 |
| `id_changed` | frontmatter 없는 문서를 옮겨 id가 바뀜. 옛 id를 쓰던 참조가 끊김 |
| `kind_changed` | 문서를 옮겨 새 경로에 따라 kind가 바뀜. 이전 kind의 잠금과 규칙이 더는 적용되지 않음 |
| `outside_range` | `--since` 범위가 만들지 않은 오류가 남아 있음. `has_errors`에는 들어가지 않음 |
| `ranking_unscored` | 점수가 없는 후보를 순위에서 제외함 |
| `reference_kept` | 정책이 있거나, 과거의 기록이거나, 자기 자신을 가리키게 되어 참조를 그대로 둠 |
| `scope_coverage` | 아무 파일과도 맞지 않는 glob, 읽거나 해석하지 못한 파일, 또는 kind 규칙이 없는 문서가 있음 |
| `threshold_undeclared` | 목록에 필요한 기준이 설정에 없음. 비어 있어도 문제가 없다는 뜻이 아님 |
| `unmatched_term` | 질문에 쓴 경로, 태그, 값, id를 찾아본 곳에서 찾지 못함 |
| `violations_introduced` | `scaffold`가 만든 문서에 아직 채울 필드가 있음 |

<!-- /published:warning-codes -->

</details>

## 설정

`nodex init`이 자주 쓰는 키를 주석과 함께 적어 줍니다. 일반적인 프로젝트는 이렇게 씁니다.

```toml
[scope]
include = ["docs/**/*.md"]

[citations]                    # 문서를 인용하는 다른 파일. 문서를 옮기면 함께 고침
include = ["README.md", "src/**"]

[kinds]
allowed = ["generic", "guide", "adr"]

[statuses]
allowed = ["draft", "active", "superseded", "archived"]
terminal = ["superseded", "archived"]

[[identity.kind_rules]]        # 경로로 kind를 정하고
glob = "docs/decisions/**"
kind = "adr"

[[identity.id_rules]]          # id도 정함: adr-0001-rest-api
kind = "adr"
template = "adr-{stem}"

[schema]
required = ["created"]
cross_field = [{ when = "status=superseded", require = "superseded_by" }]

[rules]
severity = { unresolved_reference = "error" }   # 문서의 깨진 링크는 `check` 실패
immutable_baseline = "HEAD"                     # 잠금이 비교하는 기준선

[[rules.body_immutable]]       # 결정의 본문은 커밋한 뒤 고정
name = "adr-decisions"
mode = "frozen"
trigger = "creation"
kinds = ["adr"]

[[statuses.flow]]              # 상태는 앞으로만 이동
kinds = ["adr"]
initial = "draft"
transitions = { draft = ["active"], active = ["superseded", "archived"] }

# 직접 만든 프로그램으로도 검사할 수 있음. nodex가 실행함:
# [[rules.external]]
# name = "adr-outline"
# command = ["python3", "tools/adr-outline.py"]
# kinds = ["adr"]
```

| 섹션 | 정하는 것 |
|---|---|
| `[scope]` | 어떤 파일이 문서인지 |
| `[citations]` | 문서를 인용하는 다른 파일(코드, 에이전트 지침). 문서를 옮기면 함께 고침 |
| `[kinds]` `[statuses]` | 허용 값과 상태가 이동하는 방법 |
| `[identity]` `[scaffold.paths]` | 경로에서 정하는 kind와 id, 새 문서를 둘 위치 |
| `[parser]` | 추가 관계, 링크 패턴, 위키 링크 |
| `[schema]` | kind별 필수 필드, 타입, 허용 값 |
| `[rules]` | 심각도, 잠금, 파일 이름, 직접 만든 검사 |
| `[detection]` | 낡은 문서와 고립 문서의 기준, 깨진 참조의 심각도 |
| `[output]` `[report]` `[similarity]` `[search]` | 출력 폴더, 보고서 분량, 순위 |
| `[meta]` | `nodex_version`: 이 프로젝트에 쓸 수 있는 nodex 버전 |

- **잘못된 설정은 일부만 적용되는 일이 없습니다.** 설정을 읽는 모든 명령이 `CONFIG_ERROR`로 멈춥니다.
- **올바른 설정도 기대보다 적게 막을 수 있습니다.** 믿고 쓰기 전에 [잠금](.claude/skills/nodex/reference/config.md#diff-aware-rules), [상태 흐름](.claude/skills/nodex/reference/config.md#status-flow) 등 [설정 참고 문서](.claude/skills/nodex/reference/config.md)를 읽어 봅니다.
- **신뢰하지 않는 저장소에서는** `[[rules.external]]`을 먼저 읽고 나서 nodex를 실행합니다.

## 설치

```bash
# macOS, Linux
curl -fsSL https://raw.githubusercontent.com/junyeong-ai/nodex/main/scripts/install.sh | bash
```

```powershell
# Windows
iwr -useb https://raw.githubusercontent.com/junyeong-ai/nodex/main/scripts/install.ps1 | iex
```

| | |
|---|---|
| **설치되는 것** | 바이너리는 `~/.local/bin`, Claude Code 스킬은 `~/.claude/skills` |
| **스킬 위치** | `--skill user`, `project`, `none` 중 선택(Windows: `-Skill`) |
| **플랫폼** | macOS, Linux, Windows의 x86_64와 arm64 |
| **소스에서 설치** | `cargo install --path nodex-cli` |
| **CI 버전 고정** | `nodex --check-version ">=0.80, <0.81" build` |
| **제거** | `scripts/uninstall.sh`(Windows: `uninstall.ps1`) |

## 업그레이드

1. [릴리스 노트](https://github.com/junyeong-ai/nodex/releases)의 **Compatibility**를 읽습니다.
2. 프로젝트마다 `nodex check`를 실행합니다. 없어진 설정 키가 있으면 알려 줍니다.
3. `nodex export envelope-schema`로 타입 클라이언트를 다시 생성합니다.

## 기여

push하기 전에 `./scripts/check.sh`를 실행합니다. 검사로 강제되지 않는 규칙은 `CLAUDE.md`에 있습니다.

[MIT](LICENSE)
