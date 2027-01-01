# Flock 记忆检索、恢复与 OpenViking 迁移

[接口契约](sessiongraph.md) · [记忆模型与检索](memory-models.md) · [评测和适用范围](memory-evaluation.md)

默认无需模型。启动时用 `context` 获取规则，查资料用 `search`，需要核对历史时再加 `--history`。安装或升级这版不会切换外部服务、重写 Agent 规则或自动导入旧数据。

## 在临时目录试用

在仓库根目录运行下列命令。后续示例沿用该终端的 `fm` 函数。它清除可能覆盖目录的环境变量，并固定本次实验的 Flock home。

```sh
cargo build --locked -p flock-memory-module
LAB=$(mktemp -d)
fm() {
  env -u FLOCK_MEMORY_DIR -u FLOCK_SESSIONGRAPH_DB target/debug/flock-memory --flock-home "$LAB" "$@"
}
fm project-id /work/team-a/api
fm save --scope workspace --workspace /work/team-a/api --type project \
  --id storage --title 存储约定 --content '项目数据库统一用 SQLite，开启 WAL。' --json
fm search '数据库 SQLite' --workspace /work/team-a/api --limit 5
fm context --adaptive --workspace /work/team-a/api --query 数据库 --max-tokens 256 --json
fm search 数据库 --workspace /work/team-b/api
fm search 数据库 --workspace /work/team-a/api --history
```

最后两次查询中，B 项目不会收到 A 的规则。新目录没有历史库，A 的笔记仍可读，历史部分返回 `degraded: true`。不用为了演示而扫描本机会话。

- **项目身份**。绝对路径按 SessionGraph 的词法路径规范化，分区为 `project-` 加规范键 SHA-256 前 32 位十六进制。Windows 盘符路径与 UNC 路径忽略大小写。不会查文件系统或推测同名仓库、软链接和 worktree 的关系。已有命名分区仍需按原名称访问。要沿用同一分区，可显式指定它，历史联查始终使用索引里的完整绝对路径，末尾不加分隔符。
- **可见性**。查询包含全局、共享和匹配的工作区及 Agent 笔记。未指定的命名分区不进入结果。草稿可由 `list` 复核，重新生成的 `MEMORY.md`、SQLite 托管投影、启动上下文和向量检索排除草稿。旧版本生成的 Markdown 索引会在下一次发布时刷新。`stale` 是提醒，字面检索仍可找到旧记录。要停止使用规则，执行归档、替换或删除。
- **结果**。`notes` 返回元数据，用 `list --id ... --workspace ... --json` 展开原文。`history.cards` 是单独的历史证据，不能作为已确认规则自动注入。`limit` 为 1–200，默认最多 200 篇笔记和 5 张历史卡片。查询可匹配子串或按空白拆分的多个词，中文连续文本支持内部词匹配。`memory_index` 保留原历史分页语义，对托管笔记另做 Markdown 版本校验。

### Hub、MCP 和 DSH

使用同版 Hub、Memory sidecar 和 DSH 插件。本地读接口为 `GET /api/v1/sessiongraph/vault-search`，接受 `query`、`workspace`、`agent`、`limit` 和 `history=true`。沿用 Hub 的读权限，写入仍需管理员。作用域筛选不能替代访问控制。

```json
{"action":"index","mode":"combined","query":"数据库","workspace":"/work/team-a/api","limit":5}
```

将上面的参数传给 `flock_memory`。只查笔记用 `mode=vault`，查历史摘要用 `cards`，查历史条目用 `search`。前两种本地笔记查询不支持远端节点。开局单独调用 `{"action":"context","workspace":"/work/team-a/api","adaptive":true}`，检查 `noteIds`、`truncated` 和正文。预算按 UTF-8 字节保守计量，MCP 还计入 JSON 开销。

## 复现早期评测的 Python E5 服务

日常使用可直接[安装内置 ONNX 模型](memory-models.md)，无需 Python。下面的本机 HTTP 服务使用另一套权重和预处理，只用于复现[早期评测](memory-evaluation.md)。请勿把这里的前缀和阈值直接套到内置 E5。

将同一版本的 `tokenizer.json` 与 `model_quantized.onnx` 放在同一目录。脚本仅从磁盘加载文件，不下载权重。以下命令沿用[报告](memory-evaluation.md)的 Python 3.11 依赖。在另一终端使用独立 Python 环境启动模型，目录参数改成本机实际路径。

```sh
python3 -m pip install numpy==2.4.6 onnxruntime==1.23.2 tokenizers==0.22.2
python3 scripts/local-e5-embeddings.py /path/to/e5 --port 11435
```

将以下内容保存为实验目录 `$LAB/memory/embedding.json`。示例选用较严格的搜索阈值，关闭后台推理和语义启动注入。请用实际模型版本替换 `revision`，本地权重或预处理变化时也应更改它。

```json
{
  "provider": "http",
  "endpoint": "http://127.0.0.1:11435/v1/embeddings",
  "model": "multilingual-e5-small-zh-en-v1",
  "revision": "761b726dd34fb83930e26aab4e9ac3899aa1fa78",
  "dimensions": 384,
  "minimum_cosine": 0.40,
  "query_prefix": "query: ",
  "passage_prefix": "query: ",
  "history_workspaces": [],
  "background": false
}
```

```sh
fm embed-backfill
fm search 'embedded relational storage' --workspace /work/team-a/api
```

脚本只监听 `127.0.0.1`，不做身份验证。此配置让模型读取各分区的已发布笔记和查询词。回填时重复执行 `fm embed-backfill` 到 `pending=0`。配置示例关闭历史向量化和语义启动检索。其他地址、历史授权、后台处理和查询降级见[记忆模型与检索](memory-models.md)。

## 关闭与清理

执行 `fm embed-config --enabled false` 可暂停向量推理、回填和笔记发布后的自动同步。用 `fm embed-config --enabled true` 恢复，已有配置和向量仍可复用。需要同时停用精炼时执行 `fm refiner-config --mode off`。

要移除向量设置，移走 Vault 下的 `embedding.json`。如需清除服务密钥，先执行 `fm embed-config --clear-api-key`。模型、版本、维数、端点、校准或实际前缀变化会隔离向量缓存，历史授权范围也参与历史版本计算。查询会复核当前笔记 ETag 或摘要指纹。回填清理当前版本的失效行，未启用版本可能仍留在磁盘。

彻底丢弃派生缓存时，先停止该目录的 sidecar 和回填进程，再移走 `.embedding-v1.sqlite3` 及同名 SQLite 附属文件。重新启用后再次回填。缓存、凭据、日志、归档和导入回执按原文同等保护。

## 中断与索引修复

Memory sidecar 与独立 CLI 持 `.vault.lock` 发布文件，提交前写入 `.flock-undo-v1.json`。进程异常退出后，读取会拒绝使用中间状态。下次通过 VaultStore 写入会先尝试恢复，也可执行 `fm recover`。它检查每个目标是否仍等于原内容或本次写入的内容，恢复旧快照，并对已有的关联 SQLite 索引重新同步。`rolled_back=false` 表示无待回滚日志，`sync_skipped=true` 表示没有关联库。使用自定义目录时显式传入 `--sessiongraph-db` 指向已有库。

若提示外部编辑冲突，先备份整个 Vault 和日志，逐项核对冲突，保留人工修改，再重试恢复。不要直接删除日志。Markdown 已提交而 SQLite 同步失败时，先检查 `warnings` 和文件，再解除写锁并重新同步。进程退出测试不覆盖断电或介质损坏。

## OpenViking 离线迁移与回滚

输入为已有的 OVPack v3 导出包。工具不连接 OpenViking，不改写原包、服务或客户端设置。每个来源子树单独决定目标，选择 `--project /绝对路径`、`--agent 名称` 或 `--global` 之一。Agent 来源必须显式映射到 Agent 分区。先核对来源用户、项目和权限。

```sh
python3 scripts/openviking-to-flock.py /path/to/export.ovpack "$LAB/bundle.json" \
  --prefix viking://user/default/memories --project /work/team-a/api --limit 200
fm import-viking "$LAB/bundle.json" > "$LAB/plan.json"
python3 -m json.tool "$LAB/plan.json"
TAG=$(python3 -c 'import json,sys; print(json.load(open(sys.argv[1]))["etag"])' "$LAB/plan.json")
fm import-viking "$LAB/bundle.json" --apply "$TAG"
fm import-viking "$LAB/bundle.json" --compare
fm list --workspace /work/team-a/api --json
```

1. 转换器校验清单、记录数、索引和选中文件的校验和，仅提取非隐藏 Markdown，输出文件独占创建。默认上限 200，最大 20,000 条，每条正文最多 1 MiB，转换时选中正文总计最多 32 MiB，JSON 包最多 64 MiB。`preferences`、`decisions`、`feedback` 分别映射到 `user`、`project`、`feedback`，其他为 `reference`。缺失时间用 0 标识并单独统计，可能被标记为陈旧。
2. 预演不写 Vault。核对计划里的 URI、目标路径和状态。`--apply` 只创建草稿，URI 决定稳定 ID，保留时间和来源。批次 ETag 绑定包的原始字节和目标目录。保留原包、计划和 `.imports/` 回执。大批次压紧索引链接，笔记正文不会因同名而合并。
3. `--compare` 对照导出快照和本地 Markdown，检查 `matched`、`missing`、`changed` 以及每项的 `draft`、`owned`。它不发起线上双写或查询真实服务。发布前逐篇复核正文、来源、作用域和冲突。若来源继续变化，重新导出并核对增量。同一目标已有不同内容会阻止覆盖。
4. 只在隔离目录完成审核后演练下面的发布和回滚。发布后对照相同问题的检索结果及启动上下文。重复执行同批次不会新增副本。回滚仅移除该批次拥有且未被改动的笔记，碰到后续人工编辑会中止，保留现状。

```sh
fm import-viking "$LAB/bundle.json" --publish "$TAG"
fm import-viking "$LAB/bundle.json" --compare
fm search 数据库 --workspace /work/team-a/api
fm import-viking "$LAB/bundle.json" --rollback "$TAG"
fm import-viking "$LAB/bundle.json" --compare
```

生产切换需要另行盘点、备份并确认客户端写入目标。切换前保留旧系统可读，记录最后一次导出后的变更。回退时先保留 Flock 新写入，再恢复旧客户端配置。批次回滚不会把新写入反向同步给 OpenViking。
