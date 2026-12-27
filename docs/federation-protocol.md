# SessionGraph 联邦查询协议

[English](#english) · [本机查询与 Memory v2](sessiongraph.md) · [运维手册](operations-runbook.md)

联邦查询让本机 Hub 合并多个节点的检索结果。每个节点保留自己的索引、原始会话和 Vault。下面以 `bf6bb4a` 为版本参照，说明请求边界和客户端应遵守的合并规则。

## 核验范围

- **已从源码核实**　入站授权字段及空列表语义、HTTP 路由和角色、MCP 的默认节点与分页字段、本机混合召回权重及客户端错误结构，均可从文末列出的源码核对。
- **给定协议约定**　以下跨节点 RRF 校准、逐节点截止时间与取消、逐页合并、远端只读白名单、房间隔离、错误脱敏和 `sinceAgoMs` 语义来自本次审校给定的协议。未读取禁读清单中的联邦执行文件，也未做跨机实测。这些约定可用于集成验收，不能作为执行路径已通过验证的证据。

## 从一张卡片查到证据

1. 先用 `node=local` 建立本机对照。需要跨机检索时，向本机 `POST /api/v1/sessiongraph/query` 提交下列请求。MCP 的 `flock_sessiongraph` 接受同一组参数。
2. 查看 `cards`、`remoteErrors` 和分页信息。保留所选卡片的 `nodeId, sessionId, startSeq, endSeq`。不同节点的同名会话不能互换。
3. 用 `operation=session` 将这四个值依次传入 `node, session_id, start_seq, end_seq`。仅在调用者有权限且需要原始证据时，用同一节点、会话和 `seq` 请求 `event`。

```json
{"operation":"recall","node":"all","query":"迁移检查","limit":5,"offset":0}
```

`node=all` 请求跨机检索。定向可用配对 Hub ID 或可消歧的节点标识。MCP 省略或留空 `node` 时填入 `local`，HTTP `GET /api/v1/sessiongraph/status` 也默认本机。DSH 直接转发 HTTP 查询，省略节点时列表操作可能查询在线节点。`session`、`event`、`trace` 和带会话的 `touched` 在未定向时先查本机，遇到本机未找到才尝试远端。

## 接收端授权与隔离

| 入口 | 谁决定授权 |
| --- | --- |
| 本机 `POST /api/v1/sessiongraph/query` | 校验回环连接、Host 和存在时的 Origin。Peer 可发起普通读取。HTTP 的 `event`、`mode=raw` 和索引写入需要 Admin。 |
| `POST /api/v1/federation/sessiongraph/query` | 对端检查入站授权的 `federation:sessiongraph`。仅在接收端本机执行，禁止转发至第三个 Hub。 |
| `GET /api/v1/federation/work-record` | 单独检查 `federation:work_record`。查询权不会自动附带工作记录权限。 |

两条联邦路由也识别宽授权 `federation` 或 `*`。优先只授予所需能力。常规本机 Peer 身份不能直接访问联邦协议。配对成功只解决连接和身份问题，仍须核对入站授权。

`FederationInboundToken` 的 `allowed_workspaces` 和 `allowed_sources` 分别限制工作区与来源。两者取交集，且请求中的过滤条件只能进一步收窄结果。

| 配置 | 该维度的含义 |
| --- | --- |
| 省略 | 兼容旧配置，不加该维度的限制。 |
| `[]` | 全部拒绝。配置工具必须保留空数组。 |
| 非空列表 | 仅允许明确列出的值。使用接收端工作区标识与规范来源名，例如 `chatgpt`。 |

- **默认拒绝（fail-closed）**　在限制生效时，不能证明会话、条目或聚合结果属于允许范围，就不得返回。不得在权限不足时去掉过滤条件重试。使用会话前缀、分页或追溯也必须保持隔离。
- **房间隔离**　`flock_rooms` 是独立指针源。允许某个参与者的来源或工作区不等于允许房间。受限查询不能借房间关联、`trace` 或工作记录越界获取消息。不要把允许房间指针理解为对全部参与者历史或房间正文的授权。
- **远端只读白名单**　只考虑 `search, recall, timeline, workspaces, touched, status, session, event, trace` 等已分类读操作，并继续应用权限和数据范围检查。未分类操作默认拒绝。禁止远端 `index`、`force=true`、同步、取消、维护及写操作。Vault、启动上下文和本机扩展操作不随查询权限开放。`flock_memory` 的 `index` 会转换为 `recall` 或 `search`。

## 并发、分页与排名

按协议，每个远端都应有独立截止时间（deadline）。`Semaphore` 限制并发，`FuturesUnordered` 按完成顺序收集各节点结果。到期或调用方取消时放弃相应的未完成请求并释放许可。已经成功的节点仍可构成部分结果。不要把响应先后当作排名，也不要用本机 `/sync/cancel` 取消网络查询。

合并列表时，要从各节点开头逐页获取足以覆盖全局 `offset + limit` 的候选，保留节点内跨页的连续排名。不能把全局偏移直接套在每个节点上。过滤、合并和排序后再切出客户端需要的页。上游候选受限、页面不再前进、节点失败或截止时间到达时，保留不完整信号。

协议按倒数排名融合（RRF）校准跨节点相关性分数。每个列表从 1 开始计名次，一次贡献为 `1/(60+rank)`。第一名贡献 `1/61`，第十名贡献 `1/70`。对同一候选的有效贡献求和。校准后的分数用于比较排名，不能把不同索引的原始 BM25 值或向量余弦直接相加。保留节点身份，不能仅凭同名 `sessionId` 合并跨机证据。时间线和状态等结果按各自语义解释。

本机摘要召回另有一层排序。`query.rs` 的混合路径对 BM25 和向量排名分别赋权 1.0 和 0.85，再应用时间衰减与工作区权重。卡片的 `score` 是排序信号，`matchSignals.bm25Rank` 和 `matchSignals.vecScore` 可帮助解释命中。分数不表示正确概率。

## 部分结果与重试

| 信号 | 处理方式 |
| --- | --- |
| `hasMore=true` 和 `nextOffset` | 用相同条件取下一页。偏移缺失、未增加或结果为空时停止，防止重复请求。 |
| `truncated=true` | 可能只是片段被裁剪。先看分页字段，再决定翻页还是展开会话。 |
| `candidateCapped=true` | 缩小时间段、工作区或来源再检索。单靠翻页不能恢复所有候选。 |
| `remoteErrors` | 逐项看 `hubId, displayName, error` 及可选的 `code, status, retryable`。保留成功页，仅对可重试的失败节点定向退避重试。 |
| `unavailableNodes`、`sinceAgoMs` | 查看不可用节点及原因。若附带 `sinceAgoMs`，按相对时长（毫秒）显示，不能用作 Unix 时间或 `since` 查询值。字段缺失表示未知。 |

远端错误须脱敏。对外诊断仅保留节点标识、错误类别、状态和是否可重试，丢弃原始异常、请求头、文件路径、查询正文和工作记录。部分失败时，空列表不能证明所有节点都没有命中。

## 传输与云端边界

直接 WebSocket、Iroh 桥和[加密 WSS 盲中继](relay.md)承载联邦帧。UDP 受限时可按中继文档核对出站 TCP 443。更换传输不改变授权、排名或数据归属。[CloudPull](cloud-bridge.md) 使用独立的云端收件和回复权限，加入房间不会授予联邦检索或 Vault 访问权。

## English

[Local queries and Memory v2](sessiongraph.md#english) · [Operations runbook](operations-runbook.md#english)

A local Hub can combine results from paired nodes. Each node retains its own index, original sessions and Vault. This guide describes the query boundary and merge contract for `bf6bb4a`.

### Verification scope

- **Checked in source.** The references below establish the inbound grant fields and empty-list semantics, HTTP routes and roles, MCP node defaults and pagination, local hybrid retrieval weights and client error structure.
- **Supplied protocol requirements.** Cross-node RRF calibration, per-node deadlines and cancellation, paged merging, remote read allowlisting, room isolation, error sanitization and `sinceAgoMs` semantics come from the protocol supplied for this review. The review excluded the restricted federation implementation file and did not run cross-machine tests. Treat these requirements as acceptance criteria. Runtime enforcement remains unverified.

### Follow a card to its evidence

1. Establish a baseline with `node=local`. For cross-machine retrieval, send the following JSON to the local `POST /api/v1/sessiongraph/query` or use the same arguments with MCP `flock_sessiongraph`.
2. Check `cards`, `remoteErrors` and pagination. Keep the chosen card's `nodeId, sessionId, startSeq, endSeq`. Session IDs can repeat across nodes.
3. Use `operation=session` and pass those values as `node, session_id, start_seq, end_seq`. If authorized and necessary, request an `event` on the same node and session using `seq`.

```json
{"operation":"recall","node":"all","query":"migration checks","limit":5,"offset":0}
```

Use `node=all` for fan-out or target a paired Hub ID or an unambiguous node identifier. MCP fills an omitted or blank `node` with `local`. HTTP `GET /api/v1/sessiongraph/status` also defaults to local. DSH forwards HTTP queries directly, so omitting the node may reach online nodes for lists. Untargeted `session`, `event`, `trace` and session-specific `touched` try local first and consult remotes on local NotFound.

### Authorization at the receiving Hub

| Endpoint | Gate |
| --- | --- |
| Local `POST /api/v1/sessiongraph/query` | Loopback connection and Host, plus Origin when present. Peers can request regular reads. HTTP `event`, `mode=raw` and indexing require Admin. |
| `POST /api/v1/federation/sessiongraph/query` | The receiver checks `federation:sessiongraph` and executes locally. No onward forwarding. |
| `GET /api/v1/federation/work-record` | Requires separate `federation:work_record` permission. Search access alone does not grant it. |

Both federation routes also recognize broader `federation` or `*` grants. Prefer narrow grants. Local Peer identities cannot call federation routes directly. After pairing, check the inbound authorization on the receiving node.

The `FederationInboundToken` fields `allowed_workspaces` and `allowed_sources` intersect. Request filters can narrow that intersection.

| Configuration | Effect on that dimension |
| --- | --- |
| Omitted | Unrestricted for compatibility with older configurations. |
| `[]` | Deny all. Configuration tools must preserve the empty list. |
| Nonempty list | Allow listed values only. Use the receiver's workspace identifiers and canonical source names such as `chatgpt`. |

- **Fail closed.** When restricted, withhold sessions, entries and aggregates whose scope cannot be established. Keep the restrictions during prefix resolution, pagination, tracing and retries.
- **Room isolation.** `flock_rooms` is an independent pointer source. Granting access to a participant's source or workspace grants no room access. Room links, `trace` and work records must respect the same boundaries. Access to a pointer does not imply access to all participant histories or message bodies.
- **Read-only allowlist.** Consider only classified reads such as `search, recall, timeline, workspaces, touched, status, session, event, trace`, subject to authorization and data restrictions. Reject unknown operations, remote `index`, `force=true`, sync, cancellation, maintenance and mutations. Vault access, startup context and local extensions are outside the grant. The `flock_memory` action `index` translates to `recall` or `search`.

### Concurrency, pagination and ranking

The protocol calls for a deadline per remote. A `Semaphore` bounds concurrency and `FuturesUnordered` collects completed requests. Timeouts and caller cancellation drop outstanding work and release permits. Successful nodes can still supply partial results. Arrival order has no ranking significance. Local `/sync/cancel` controls indexing only.

For merged pages, gather candidates from the beginning of each node's list, paging toward coverage of global `offset + limit`. Preserve node-local rank across page boundaries. Applying the global offset independently at each node loses candidates. Filter, merge and order before slicing the global page. Preserve indications of incomplete coverage when a candidate cap, stalled page, failed node or deadline prevents further retrieval.

The protocol uses reciprocal rank fusion (RRF) for cross-node relevance, starting each list at rank 1. Each contribution is `1/(60+rank)`, giving `1/61` for first and `1/70` for tenth. Sum eligible contributions for the same candidate. Calibrate by rank to avoid adding raw BM25 or cosine scores from unrelated indexes. Keep node identity when identifying evidence across nodes with the same `sessionId`. Interpret timelines and status according to their own semantics.

Local digest retrieval has its own scoring step. The hybrid path in `query.rs` weights BM25 and vector ranks by 1.0 and 0.85, then applies recency decay and a workspace boost. Interpret `score` as a ranking signal. Use `matchSignals.bm25Rank` and `matchSignals.vecScore` to explain a hit. Scores do not measure the probability of correctness.

### Partial results and retries

| Signal | Action |
| --- | --- |
| `hasMore=true` and `nextOffset` | Keep filters stable. Stop on an empty page or a missing or non-advancing offset. |
| `truncated=true` | A clipped snippet can also set this flag. Check pagination before deciding to page or open a session. |
| `candidateCapped=true` | Narrow the time range, workspace or source. Paging alone cannot recover all candidates. |
| `remoteErrors` | Inspect `hubId, displayName, error` and optional `code, status, retryable`. Retain successful results and back off before targeting a retryable node. |
| `unavailableNodes` and `sinceAgoMs` | Inspect node availability and reasons. If present, display `sinceAgoMs` as elapsed milliseconds. Never use it as a Unix timestamp or a `since` filter. Missing age is unknown. |

Sanitize remote errors. Share only node identifiers, error categories, status and retryability. Omit raw exceptions, headers, paths, search text and work records. An empty partial response cannot establish that all nodes had zero matches.

### Transport and cloud boundaries

Direct WebSocket, the Iroh bridge and the [encrypted WSS relay](relay.md#english) carry federation frames. If UDP is blocked, check outbound TCP 443 for the relay. Transport changes leave authorization, ranking and data ownership intact. [CloudPull](cloud-bridge.md) uses separate cloud inbox and reply grants. Joining a room grants no federated search or Vault access.

## 契约入口 / Contract references

[授权模型 / Grants](../crates/flock-core/src/federation.rs) · [认证 / Authentication](../crates/flock-hub/src/auth.rs) · [路由 / Routes](../crates/flock-hub/src/lib.rs) · [本机排序 / Local ranking](../crates/flock-sessiongraph/src/query.rs) · [分页 / MCP pagination](../crates/flock-hub/src/mcp.rs) · [传输 / Transport](../crates/flock-hub/src/federation_transport.rs) · [客户端字段 / Client fields](../apps/flock-desktop/src/types.ts)
