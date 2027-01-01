# Flock 记忆模型与检索

[English](#english) · [REST API](#rest-api) · [Vault 与历史](sessiongraph.md) · [恢复与迁移](memory-reliability.md)

只查已发布的笔记可以直接用 `flock-memory search`。默认走词法检索，无需下载模型。要查近义表达，可以启用向量模型。历史向量化、启动时的语义检索和精炼建议需要分别开启。

桌面端在记忆页面打开 **概览与模型设置**，选择 **向量模型与索引** 或 **记忆精炼**。保存设置后再回填或测试。下面用独立 CLI 演示同一套设置。

在 **Markdown 记忆库 → 检索已发布笔记** 输入问题或关键词。需要时填写工作区或智能体，点击 **检索**。填入完整工作区路径后可勾选 **包含此工作区的会话历史**。智能体筛选只作用于笔记。点 **打开笔记** 查看原文，用 **返回筛选列表** 回到原来的列表。

## 先在空目录试用

独立安装可用 `npm install -g @flock-hub/memory`，平台要求见[安装说明](../packages/flock-memory/README.md)。从仓库运行可用 `cargo build --locked -p flock-memory-module`，再把下文的 `flock-memory` 换成 `target/debug/flock-memory`。使用与 Hub 对应版本的模块。

在新开的终端里临时设置目录。关闭该终端即可恢复原环境，示例数据保留在打印出的目录里。

```sh
export FLOCK_HOME="$(mktemp -d)"
unset FLOCK_MEMORY_DIR FLOCK_SESSIONGRAPH_DB
echo "$FLOCK_HOME"
```

PowerShell 用户改用以下命令。

```powershell
$env:FLOCK_HOME = (New-Item -ItemType Directory -Path (Join-Path ([IO.Path]::GetTempPath()) ([guid]::NewGuid().ToString()))).FullName
$env:FLOCK_MEMORY_DIR = $null
$env:FLOCK_SESSIONGRAPH_DB = $null
$env:FLOCK_HOME
```

```sh
flock-memory save --scope workspace --workspace /work/team-a/api --id storage --type project --title Storage --content "Use SQLite with WAL." --json
flock-memory search SQLite --workspace /work/team-a/api
flock-memory search SQLite --workspace /work/team-b/api
flock-memory embed-config --provider hash --background false --json
flock-memory embed-backfill
flock-memory embed-status --json
flock-memory search SQLite --workspace /work/team-a/api
```

两个项目都叫 `api`，只有第一个能查到这条规则。Vault 将绝对路径转换为项目分区，用 `flock-memory project-id /work/team-a/api` 可查看分区名。已有的命名分区仍用原名。结果包含全局、共享及匹配 `--workspace`、`--agent` 的已发布笔记。草稿留在 `list` 供复核。相同 ID 可以出现在不同分区，查看正文时带上范围，例如 `flock-memory list --id storage --scope workspace --workspace /work/team-a/api --json`。

## 选择模型

| 选项 | 适用场景 | 数据去向 |
| --- | --- | --- |
| 未配置 | 关键词检索 | 本机，无 Vault 向量回填 |
| `hash` | 离线字符片段匹配 | 本机，无模型文件 |
| `onnx` | 多语言 E5 或中文 BGE | 下载或导入后在本机推理 |
| `http` | 已有兼容 OpenAI 的向量服务 | 将请求内容发给指定端点 |

**内置 ONNX**。下载只安装文件。选中并保存模型后，还要为已有笔记回填向量。

```sh
flock-memory embed-catalog --json
flock-memory embed-download --model multilingual-e5-small --json
flock-memory embed-config --provider onnx --model multilingual-e5-small --json
flock-memory embed-backfill
flock-memory search 数据库 --workspace /work/team-a/api --limit 5
```

- `multilingual-e5-small` 为 384 维，`bge-small-zh-v1.5` 为 512 维。切换时在下载和配置命令中同时更换模型名，维数取自目录。已安装的模型可跳过下载。
- 新切换到内置 E5 时会默认启用中英校准，查询和笔记都使用 `query: ` 前缀，默认最低余弦相似度为 0.36。旧配置没有 `bilingual_calibration` 字段时沿用原设置。仅内置 E5 支持校准，用 `flock-memory embed-config --bilingual-calibration true` 开启，改为 `false` 关闭。切换校准模式后检查阈值并重新回填。参见[原生模型评测](memory-evaluation.md#原生模型复现)。
- 默认从 Hugging Face 下载。下载时可加 `--mirror-url https://hf-mirror.com` 或使用可信镜像。离线导入用 `embed-download --model multilingual-e5-small --local-dir /absolute/path/to/e5`。源目录需要包含与[预置版本](../crates/flock-memory-module/src/embed/catalog.rs)一致的 `config.json`、`tokenizer.json` 和 `onnx/model.onnx`。三个文件通过 SHA-256 校验后才会发布到 `$FLOCK_HOME/models/<id>`，不会覆盖已有目录。
- 在 `embed-config` 中使用 `--local-dir` 会直接从该绝对路径加载。清空桌面端的本地模型目录并保存，可恢复使用托管副本。删除托管模型前先切换到其他模型。

**HTTP 服务**。将下例的地址、模型名和维数换成服务的实际值。纯 HTTP 限回环地址，远端必须使用 HTTPS，路径为 `/v1/embeddings`。旧版配置有端点且没有 `provider` 时按 HTTP 读取。

```sh
flock-memory embed-config --provider http --endpoint http://127.0.0.1:11435/v1/embeddings --model org/model:tag --dimensions 384 --disable-history --disable-context --background false --json
```

如果服务需要密钥，可在桌面端填写，或在上述命令中加 `--api-key-env EMBEDDING_API_KEY`，让 CLI 从预先设置的环境变量读取。用 `embed-config --clear-api-key` 清除向量服务密钥。密钥仅用于保存时的端点。默认 Vault 下两类服务的密钥分开保存在 `$FLOCK_HOME/memory/.credentials.json` 中。不要把密钥写入模型设置文件或 URL。

**检查数据范围**。HTTP 服务可能收到查询词、各分区已发布笔记的标题和正文片段，以及你选中的历史摘要。工作区和 Agent 参数只筛选查询结果，无法限制整个 Vault 的回填范围。系统跳过疑似密钥，但检测无法识别所有敏感内容。切换模型时，先检查历史范围、后台扫描和上下文阈值，这些设置可能沿用。

CLI 和 REST 会先校验检索参数。发送 HTTP 查询前，Memory 会检查当前可见、已发布的笔记是否有与正文版本匹配的向量。如果请求了历史，还会检查该工作区是否已获准向量化、缓存是否与当前摘要一致。两边都没有可用向量时，查询词留在本机。一次联合检索只需生成一次查询向量，笔记和历史分别报告检索方式。启动上下文只使用笔记。

## 回填与排查

- `embed-backfill` 每次处理一批，最多 16 条。重复到 `pending=0`。桌面端或 REST 提交一次就会分批处理。用 `embed-status --json` 看当前配置及已完成和待处理数量。要查看常驻服务正在处理的任务和错误，请看桌面端或该服务的 `GET /api/v1/memory/embedding/status`。
- `embed-config --background true` 让运行中的 sidecar 定期扫描。`false` 关闭定期扫描。向量服务开启时，通过 sidecar 保存已发布笔记仍会尝试异步更新向量。CLI 写入或直接编辑 Markdown 后可手动回填。
- 关闭桌面端的 **启用向量检索** 或执行 `flock-memory embed-config --enabled false`，可暂停查询和上下文推理、回填和发布后的自动同步。此时仍可按关键词搜索。用 `flock-memory embed-config --enabled true` 恢复，保留配置和已有向量。精炼有独立开关。移除设置和缓存见[关闭与清理](memory-reliability.md#关闭与清理)。
- 先看 `configured`，未保存设置时它和 `ready` 都是 `false`。对比 `effective_provider`、`effective_model` 和请求的模型。ONNX 加载失败时检查 `degraded_reason`。单条笔记同步和查询可回退到 Hash，Hash 和 ONNX 向量分开缓存。批量回填需要先修复模型或明确改用 Hash。HTTP 的 `ready` 只说明配置就绪。用实际回填检查端点和维数。缓存为空、推理失败或超时，仍可用词法检索。
- `search` 的 `retrieval` 保留 `hybrid` 或 `lexical` 标签。详情在 CLI 的 `retrieval_meta` 或 REST 的 `retrieval` 中，含 `mode`、`provider`、`model_id`、`degraded_reason`。笔记的 `score_breakdown` 中，`lexical_rank` 是词法名次，`semantic_score` 是余弦相似度，`rrf_score` 是融合两路名次后的排序分。缺少某一路时对应值为 `null`。`total` 统计截断前的笔记命中数，`truncated` 表示还有结果未展示。
- `hybrid` 表示比较过有效向量，即使没有一条达到阈值。仅历史有向量时，笔记仍可显示 `lexical_fallback`。仅笔记有向量时，历史可显示 `default`。编辑正文或重建历史索引后，旧向量会失效。重新回填即可更新。查询过程中变更了配置时，可能看到 `configuration_changed`，请按新设置重新检索。

## 历史与启动上下文

`--history` 只在本次检索附上历史证据。使用 SessionGraph 索引中的完整工作区路径，末尾不加分隔符。即使没有开启历史向量化，仍可检索本机历史。看 `history.cards` 和独立的 `history.retrieval`，索引不可用时看 `history.degraded`。历史卡片不会作为已确认笔记加入启动上下文。

下例需要已有的关联索引。空目录试用可跳过。使用自定义 Vault 时显式传入 `--sessiongraph-db` 指向相应的现有数据库。

```sh
flock-memory embed-config --history-workspace /work/team-a/api --json
flock-memory embed-backfill --history
flock-memory search SQLite --workspace /work/team-a/api --history
flock-memory embed-config --disable-history --json
```

同一命令里可重复传 `--history-workspace`，整份列表会替换旧范围。用 `--all-history-workspaces` 会包括后续新增工作区，且清空原列表。历史回填重复到 `more=false`。修改范围后按新范围回填。关闭历史向量化不会清除已有缓存或阻止普通历史检索。

要在自适应启动上下文中查近义表达，设置语义阈值并提供查询词。两个阈值均在 0 到 1 之间，含端点。上下文阈值不能低于检索阈值。下例仅演示开关，实际值应根据模型和语料调整。

```sh
flock-memory embed-config --minimum-cosine 0.50 --context-minimum-cosine 0.85 --json
flock-memory context --workspace /work/team-a/api --query SQLite --adaptive --max-tokens 256 --json
flock-memory embed-config --disable-context --json
```

REST 可用 `{"context_minimum_cosine":null}` 关闭语义启动检索，保留普通搜索。

## 精炼建议

精炼默认关闭。选好服务后还要分别开启 `learn`、`summarize`、`conflicts` 或 `consolidate`。下面只启用摘要。请按实际服务改写模型名和端口。

```sh
flock-memory refiner-config --mode local_model --endpoint http://127.0.0.1:11434/v1/chat/completions --model my-chat-model --enable-feature summarize --json
flock-memory refiner-test --json
```

- `local_model` 使用兼容 OpenAI 的聊天服务，可用回环 HTTP 或远端 HTTPS。需要密钥时在桌面端或通过 REST 设置。测试结果看 `ok` 和 `detail`。
- `flock_agent` 向在线的本机同伴发送请求。先查看 `GET /api/v1/memory/refiner/peers`，再用 `refiner-config --mode flock_agent --peer-id <id> --enable-feature summarize`。测试只检查该同伴是否在线。真正精炼时才会发送内容。同伴所用的模型可能在远端。
- 在桌面端粘贴文本或选中一段，点击生成摘要。未启用模型摘要或模型不可用时，使用本机提取的摘要。REST 返回 `refiner.value`、`source`、`advisory_only` 和 `fallback_reason`。空文本和疑似密钥会被拒绝。
- 桌面端在「预览建议」「比对版本」「预演整合」中单独展示模型或同伴的建议。启用对应功能后，预览时可能发送候选文本或选中笔记的正文。模型不可用时仍可查看原始报告。发布、归档和整合只使用原始报告，精炼建议不会自动写入。核对原始报告后按[正常流程](sessiongraph.md)使用最新的 ETag 执行操作。用 `flock-memory refiner-config --mode off` 停用精炼。

## English

[REST API](#rest-api) · [Vault and history](sessiongraph.md#english)

Use `flock-memory search` for keyword matches in published notes. The default search runs offline without a model. To find paraphrases, enable embeddings. Indexing historical digests, using semantic matches at startup and asking for Refiner suggestions are separate choices.

In the desktop Memory view, open **Overview and model settings** and choose **Embeddings and indexing** or **Memory refiner**. Save settings before starting a backfill or testing a connection. The standalone CLI below uses the same settings.

In **Markdown Memory Vault → Search published notes**, enter a question or keywords, optionally specify a workspace or agent, and click **Search**. Enter an absolute workspace path to enable **Include workspace history**. Agent filters apply only to notes. Choose **Open note** to read the body and **Back to filtered list** to return.

### Try a clean Vault

Install with `npm install -g @flock-hub/memory` and check the [platform requirements](../packages/flock-memory/README.md). To run from source, build with `cargo build --locked -p flock-memory-module` and substitute `target/debug/flock-memory` for `flock-memory`. Use matching Hub and module versions.

Open a new shell and use a temporary home. Closing the shell restores the original environment. The sample files remain in the printed directory.

```sh
export FLOCK_HOME="$(mktemp -d)"
unset FLOCK_MEMORY_DIR FLOCK_SESSIONGRAPH_DB
echo "$FLOCK_HOME"
```

For PowerShell, use this setup instead.

```powershell
$env:FLOCK_HOME = (New-Item -ItemType Directory -Path (Join-Path ([IO.Path]::GetTempPath()) ([guid]::NewGuid().ToString()))).FullName
$env:FLOCK_MEMORY_DIR = $null
$env:FLOCK_SESSIONGRAPH_DB = $null
$env:FLOCK_HOME
```

```sh
flock-memory save --scope workspace --workspace /work/team-a/api --id storage --type project --title Storage --content "Use SQLite with WAL." --json
flock-memory search SQLite --workspace /work/team-a/api
flock-memory search SQLite --workspace /work/team-b/api
flock-memory embed-config --provider hash --background false --json
flock-memory embed-backfill
flock-memory embed-status --json
flock-memory search SQLite --workspace /work/team-a/api
```

Only the first of the two projects named `api` should match. Run `flock-memory project-id /work/team-a/api` to see the partition derived from an absolute path. Existing named partitions still use their original names. Search returns published global and shared notes plus notes matching the requested `--workspace` and `--agent`. Review drafts with `list`. IDs may repeat across scopes, so include the scope when opening the result, e.g. `flock-memory list --id storage --scope workspace --workspace /work/team-a/api --json`.

### Choose an embedding provider

| Option | Use | Where inference runs |
| --- | --- | --- |
| Unconfigured | Keyword search | Local, no Vault vector jobs |
| `hash` | Match character sequences | Local, no model files |
| `onnx` | Multilingual E5 or Chinese BGE | Local after download or import |
| `http` | An OpenAI-compatible embedding service | At your configured endpoint |

**Built-in ONNX**. Downloading installs the files. Select the model and backfill existing notes to use it.

```sh
flock-memory embed-catalog --json
flock-memory embed-download --model multilingual-e5-small --json
flock-memory embed-config --provider onnx --model multilingual-e5-small --json
flock-memory embed-backfill
flock-memory search database --workspace /work/team-a/api --limit 5
```

- Choose `multilingual-e5-small` (384 dimensions) or `bge-small-zh-v1.5` (512). To switch, change the name in both commands. The catalog supplies the dimensions. Skip the download for an installed model.
- Switching to built-in E5 enables Chinese–English calibration by default. It uses `query: ` for both queries and notes and sets the default minimum cosine to 0.36. Saved configurations without `bilingual_calibration` keep their previous behavior. Only built-in E5 supports this feature. Run `flock-memory embed-config --bilingual-calibration true` to enable it or use `false` to disable it. Check thresholds and backfill again after changing modes. See the [native evaluation](memory-evaluation.md#原生模型复现).
- Downloads use Hugging Face by default. Pass `--mirror-url https://hf-mirror.com` or another trusted mirror to the download command. For an offline import, run `embed-download --model multilingual-e5-small --local-dir /absolute/path/to/e5`. The directory must contain `config.json`, `tokenizer.json` and `onnx/model.onnx` matching the [pinned revision](../crates/flock-memory-module/src/embed/catalog.rs). All three files must pass SHA-256 verification before installation in `$FLOCK_HOME/models/<id>`. Installation preserves existing directories.
- With `embed-config`, `--local-dir` loads directly from that absolute path. To switch back to the managed copy, clear the local directory field in Desktop and save. Select another model before deleting a managed copy.

**HTTP service**. Use the actual endpoint, model name and output dimensions. Plain HTTP requires loopback. Remote endpoints require HTTPS. Use the exact path `/v1/embeddings`. Legacy configurations with an endpoint and no `provider` field select HTTP.

```sh
flock-memory embed-config --provider http --endpoint http://127.0.0.1:11435/v1/embeddings --model org/model:tag --dimensions 384 --disable-history --disable-context --background false --json
```

Supply a key in Desktop or add `--api-key-env EMBEDDING_API_KEY` to read a previously set environment variable. Use `embed-config --clear-api-key` to remove the embedding key. Each key is bound to its original endpoint. By default, the two services have separate entries in `$FLOCK_HOME/memory/.credentials.json`. Keep keys out of model settings files and URLs.

**Review the data scope**. HTTP inference can send queries, titles and body excerpts from published notes across all partitions, and historical digests you opted into. Workspace and agent filters narrow search results. A Vault backfill still spans all partitions. The secret scanner skips suspected credentials but cannot detect all sensitive text. Check history, background indexing and startup thresholds before switching providers, as those settings can carry over.

CLI and REST validate search parameters first. Before sending a query over HTTP, Memory checks for a vector matching a visible, published note’s current revision. If you request history, it also checks for a current digest vector in the selected, opted-in workspace. If neither source has usable vectors, the query stays local. A combined search shares one query embedding across both sources and reports their retrieval modes separately. Startup context uses notes only.

### Backfill and troubleshooting

- Each `embed-backfill` handles one batch of up to 16 items. Repeat until `pending=0`. A single Desktop or REST job processes successive batches. Run `embed-status --json` for the configuration and counts. To see a running sidecar’s jobs and errors, use Desktop or that sidecar’s `GET /api/v1/memory/embedding/status`.
- `embed-config --background true` enables periodic scans in a running sidecar. With `false`, publishing a note through a sidecar with embeddings enabled can still schedule an asynchronous update. Backfill manually after CLI or direct Markdown edits.
- Turn off **Enable embeddings** in Desktop or run `flock-memory embed-config --enabled false` to pause query and context inference, backfills and post-save updates. Keyword search remains available. Run `flock-memory embed-config --enabled true` to resume with the saved settings and vectors. The Refiner has its own switch.
- To remove embedding settings, move `embedding.json` out of the Vault. To discard derived vectors, stop all sidecar and backfill processes for this Vault and move `.embedding-v1.sqlite3` and its SQLite companion files together. Backfill again after re-enabling embeddings.
- Before configuration, both `configured` and `ready` are `false`. Compare `effective_provider` and `effective_model` with the requested settings. On ONNX load failure, inspect `degraded_reason`. Individual note updates and queries can fall back to Hash. Hash and ONNX use separate vector caches. For bulk backfill, restore the requested model or select Hash explicitly. HTTP `ready` reports configuration readiness. Verify the endpoint and dimensions with a real backfill. Keyword search remains available when the cache is empty or inference fails or times out.
- CLI search keeps its `hybrid` or `lexical` tag in `retrieval`. Find `mode`, `provider`, `model_id` and `degraded_reason` in CLI `retrieval_meta` or REST `retrieval`. Each note’s `score_breakdown` shows its keyword rank (`lexical_rank`), cosine similarity (`semantic_score`) and fused ranking score (`rrf_score`). A missing signal is `null`. `total` counts matching notes before the limit. `truncated` indicates more notes were available.
- `hybrid` means Memory compared valid vectors, even when none met the threshold. With vectors only for history, notes can report `lexical_fallback`. With vectors only for notes, history can report `default`. After editing Markdown or rebuilding a history index, backfill again to refresh stale vectors. If settings changed during a search, you may see `configuration_changed`. Retry with the new settings.

### History and startup context

`--history` requests separate evidence for this search only. Use the exact absolute workspace path from SessionGraph without a trailing separator. Ordinary local history retrieval remains available without digest embeddings. Check `history.cards` and the independent `history.retrieval`, or `history.degraded` if the index is unavailable. History cards stay out of startup context.

The example below requires an existing index. Skip it in an empty home. For a custom Vault, pass `--sessiongraph-db` pointing at the correct existing database.

```sh
flock-memory embed-config --history-workspace /work/team-a/api --json
flock-memory embed-backfill --history
flock-memory search SQLite --workspace /work/team-a/api --history
flock-memory embed-config --disable-history --json
```

Repeat `--history-workspace` in a single command to replace the whole selection. `--all-history-workspaces` clears the list and includes future workspaces. Repeat the history backfill until `more=false` and backfill again after changing scope. Disabling digest embeddings leaves the cache and ordinary history searches available.

For semantic startup matches, configure a threshold and supply a query in adaptive mode. Both thresholds range from 0 through 1, inclusive. The context threshold must be at least the search threshold. Tune the example values to the model and corpus.

```sh
flock-memory embed-config --minimum-cosine 0.50 --context-minimum-cosine 0.85 --json
flock-memory context --workspace /work/team-a/api --query SQLite --adaptive --max-tokens 256 --json
flock-memory embed-config --disable-context --json
```

In REST, `{"context_minimum_cosine":null}` disables semantic startup matches while preserving search.

### Refiner previews

The Refiner defaults to off. Select a backend and enable individual operations from `learn`, `summarize`, `conflicts` and `consolidate`. This example enables summaries in a new Vault. Substitute the actual model and port.

```sh
flock-memory refiner-config --mode local_model --endpoint http://127.0.0.1:11434/v1/chat/completions --model my-chat-model --enable-feature summarize --json
flock-memory refiner-test --json
```

- `local_model` accepts an OpenAI-compatible chat endpoint over loopback HTTP or remote HTTPS. Supply any required key in Desktop or REST. Check `ok` and `detail` in the test response.
- `flock_agent` requests help from an online local peer. Check `GET /api/v1/memory/refiner/peers`, then use `refiner-config --mode flock_agent --peer-id <id> --enable-feature summarize`. The test checks peer availability. A real preview sends content to the peer, whose model may run remotely.
- In Desktop, paste text and optionally select a passage to summarize. When model summaries are disabled or unavailable, Flock extracts a local preview. REST returns `value`, `source`, `advisory_only` and `fallback_reason` under `refiner`. Empty input and suspected secrets are rejected.
- Desktop shows suggestions separately in **Preview suggestions**, **Compare revisions** and **Preview consolidation**. If enabled, a preview can send candidate text or note bodies to the selected service or peer. The original report remains available if refinement fails. Only the original report drives publishing, archiving and consolidation. Review the original report and follow the [normal workflow](sessiongraph.md#english) with the latest ETag. Use `flock-memory refiner-config --mode off` to disable refinement.

## REST API

Hub 的本机读接口使用普通认证。写入、测试和摘要预览需要管理员权限。独立服务可设置临时环境变量 `FLOCK_MODULE_TOKEN` 后执行 `flock-memory serve --port 0`。保持标准输入打开，从第一行 JSON 读取端口。每次请求使用该服务自己的 Bearer 令牌。

Hub reads use normal local authentication. Writes, connection tests and summary previews require an administrator. For a standalone sidecar, set a temporary `FLOCK_MODULE_TOKEN`, run `flock-memory serve --port 0` and keep stdin open. Read the port from the first JSON line. Every request requires that sidecar’s bearer token.

托管模式由 Hub 为本次精炼请求提供授权。独立模式下，`flock_agent` 还需要本机 `flockd` 的身份。操作员可显式提供 `FLOCK_ADMIN_TOKEN`。工作节点使用 `FLOCK_WORKER_PEER` 和 `FLOCK_AUTH_TOKEN`。仅连接默认 `127.0.0.1:47200` 时可读取本机已有的工作节点令牌。`FLOCK_MODULE_TOKEN` 只认证进入独立服务的请求。

The Hub authorizes managed Refiner requests. For standalone `flock_agent` use, authenticate separately to the local `flockd`. Operators can explicitly supply `FLOCK_ADMIN_TOKEN`. Workers use `FLOCK_WORKER_PEER` and `FLOCK_AUTH_TOKEN`. A stored worker token can be used only at the default `127.0.0.1:47200`. `FLOCK_MODULE_TOKEN` authenticates incoming sidecar requests only.

下表路径省略 `/api/v1/memory`。Paths below omit `/api/v1/memory`.

| Method and path | 请求或结果 / Request or result |
| --- | --- |
| `GET /embedding/catalog` | 可用模型与镜像 / Models and mirrors |
| `POST /embedding/download` | `{"model_id":"multilingual-e5-small"}`，可选 / optional `mirror_url`, `local_model_dir` |
| `DELETE /embedding/models/{id}` | 删除托管副本 / Remove the managed copy |
| `PUT /embedding/config` | `{"provider":"hash","background":false,"context_minimum_cosine":null,"history_workspaces":[]}` |
| `PUT /embedding/config` | 暂停 / Pause `{"enabled":false}` · 恢复 / Resume `{"enabled":true}` |
| `POST /embedding/backfill` | `{"target":"vault"}`，也支持 / also accepts `history`, `all` |
| `GET /embedding/status` | `configured`, `enabled`, `ready`, `effective_provider`, `effective_model`, `degraded_reason`, `download`, `vault`, `history`, `backfill_error` |
| `GET /refiner/config` | 当前配置与脱敏密钥提示 / Settings and masked key hint |
| `PUT /refiner/config` | `{"mode":"local_model","features":{"summarize":true},"local_model":{"endpoint":"http://127.0.0.1:11434/v1/chat/completions","model":"my-chat-model"}}` |
| `GET /refiner/peers` | 本机同伴及在线状态 / Local peers and availability |
| `POST /refiner/test` | `{}` → `ok`, `latency_ms`, `detail` |
| `POST /refiner/summarize` | `{"text":"Use SQLite with WAL."}` → `refiner.value.summary`, `refiner.value.key_points` |

先看 `configured` 判断是否保存过设置，再看开关。CLI 的 `embed-status --json` 把开关放在 `config.enabled`，REST 的 `enabled` 位于顶层。向量设置按字段更新。精炼设置应同时提交 `mode` 和完整的 `features` 选择。向量服务密钥字段 `api_key`、`clear_api_key` 位于顶层，精炼服务的相应字段放在 `local_model` 内。需要禁用模型默认前缀时将 `query_prefix` 或 `passage_prefix` 设为 `""`。配置文件中省略或设为 `null` 时使用模型默认值。

Check `configured` first to see whether settings exist. CLI `embed-status --json` reports `config.enabled`, while REST returns `enabled` at the top level. Embedding updates merge fields. Send the desired `mode` and complete `features` selection together for the Refiner. The embedding service takes `api_key` and `clear_api_key` at the top level. Nest these under `local_model` for the Refiner. To suppress a catalog prefix, set `query_prefix` or `passage_prefix` to `""`. A missing or `null` prefix in the saved file uses the model default.

在另一个终端设置 `MEMORY_PORT` 和相同的临时 `FLOCK_MODULE_TOKEN` 后，可查询示例笔记并预览摘要。以下示例假定服务在上述示例目录中运行。

In another terminal, set `MEMORY_PORT` and the same temporary `FLOCK_MODULE_TOKEN`. These examples assume the sidecar is running in the sample home.

```sh
MEMORY_API="http://127.0.0.1:$MEMORY_PORT/api/v1"
curl -fsS -H "Authorization: Bearer $FLOCK_MODULE_TOKEN" \
  "$MEMORY_API/memory/embedding/status"
curl -fsS -G -H "Authorization: Bearer $FLOCK_MODULE_TOKEN" \
  --data-urlencode "query=SQLite" --data-urlencode "workspace=/work/team-a/api" \
  "$MEMORY_API/sessiongraph/vault-search"
curl -fsS -H "Authorization: Bearer $FLOCK_MODULE_TOKEN" \
  -H "Content-Type: application/json" -d '{"text":"Use SQLite with WAL."}' \
  "$MEMORY_API/memory/refiner/summarize"
```

下载和回填都在后台执行。检查 `download.state` 是否为 `ready` 或 `failed`。回填提交返回 `accepted` 后根据任务范围检查 `vault.running`、`history.running`、`pending` 和 `backfill_error`。如果已有任务，重复回填会返回 409。

Downloads and backfills run asynchronously. Check `download.state` for `ready` or `failed`. After a backfill returns `accepted`, check `vault.running`, `history.running`, the relevant `pending` counts and `backfill_error`. A second backfill while one is running returns 409.
