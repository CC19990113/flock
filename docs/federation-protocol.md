# SessionGraph 联邦查询协议

[English](#english) · [本机查询与 Memory v2](sessiongraph.md) · [运维手册](operations-runbook.md)

联邦查询让本机 Hub 合并多个节点的检索结果。每个节点保留自己的索引、原始会话和 Vault。本文以 `474b3da` 为版本参照。

## 核验范围

- **接口可核实的行为**　下列源码定义了 HTTP 路由和角色、入站授权字段、默认节点、MCP 分页、本机混合召回权重和 Desktop 错误字段。
- **跨机验收条件**　涉及跨节点 RRF、逐节点截止时间和取消、分页合并、远端只读白名单、范围与房间隔离、错误脱敏的条款是部署时应验证的协议要求。接口定义本身无法证明远端执行效果。使用受控数据在两端分别核对授权内外的结果。

## 从一张卡片查到证据

1. 先用 `node=local` 建立本机对照。需要跨机检索时，向本机 `POST /api/v1/sessiongraph/query` 提交下列请求。MCP 的 `flock_sessiongraph` 接受同一组参数。
2. 查看 `cards`、`remoteErrors` 和分页信息。保留所选卡片的 `nodeId, sessionId, startSeq, endSeq`。不同节点的同名会话不能互换。
3. 用 `operation=session` 将这四个值依次传入 `node, session_id, start_seq, end_seq`。仅在调用者有权限且需要原始证据时，用同一节点、会话和 `seq` 请求 `event`。

```json
{"operation":"recall","node":"all","query":"迁移检查","limit":5,"offset":0}
```

HTTP `POST /api/v1/sessiongraph/query`、`GET /api/v1/sessiongraph/status` 和 MCP 在省略或留空 `node` 时均默认 `local`。合并跨机列表须显式传 `all`。定向时优先沿用卡片的 `nodeId`。DSH [工具说明](../adapters/dsh-plugin-flock/src/tools.ts)仍描述默认跨机和本机未命中时尝试远端的旧行为。插件实际直接转发已提供字段，省略节点时遵循 Hub 的本机默认值。

## 接收端授权与隔离

| 入口 | 谁决定授权 |
| --- | --- |
| 本机 `POST /api/v1/sessiongraph/query` | 校验回环连接、Host 和存在时的 Origin。Peer 可发起普通读取。HTTP 的 `event`、`mode=raw` 和索引写入需要 Admin。 |
| `POST /api/v1/federation/sessiongraph/query` | 需要 `federation:sessiongraph`。接收端应在本机执行，禁止转发至第三个 Hub。 |
| `GET /api/v1/federation/work-record` | 单独检查 `federation:work_record`。查询权不会自动附带工作记录权限。 |

接收端须启用联邦，两条联邦路由也识别宽授权 `federation` 或 `*`。工作区投影权限需要单独显式授予。优先只授予所需能力。常规本机 Peer 不能直接访问联邦协议。配对后仍须核对接收端入站授权。

**区分操作权限与数据范围。** 省略入站 `scopes` 时默认使用最小 CloudPull 权限集合，包含基本信息、节点、派发、房间读取及云端收发，不包含上表两种检索或工作记录权限。创建时显式空权限列表会被拒绝。下表的空数组规则只针对数据范围字段。

`FederationInboundToken` 的 `allowed_workspaces` 和 `allowed_sources` 分别限制工作区与来源。按协议两者取交集，请求过滤条件只能进一步收窄结果。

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
| `unavailableNodes` | 当前 Desktop 类型声明 `hubId, displayName, reason`，未声明 `sinceAgoMs`。仅在对端明确提供该扩展时按相对毫秒时长解释，不能当作 Unix 时间或 `since`。缺失表示未知。 |

远端错误须脱敏。对外诊断仅保留节点标识、错误类别、状态和是否可重试，丢弃原始异常、请求头、文件路径、查询正文和工作记录。部分失败时，空列表不能证明所有节点都没有命中。

## 传输与云端边界

直接 WebSocket、Iroh 桥和[加密 WSS 盲中继](relay.md)承载联邦帧。更换传输不改变授权、排名或数据归属。[CloudPull](cloud-bridge.md) 使用独立的云端收件和回复权限，加入房间不会授予联邦检索或 Vault 访问权。

## macOS 部署与排障

先在两台机器各自的本地终端检查状态。分享诊断前移除凭证、私人路径和节点详情。

```sh
flock federation status
flock federation iroh status
flock --json sessiongraph status --node local
```

1. **监听与发现**　默认关闭联邦，Hub 默认监听 `127.0.0.1:47200`（TCP）。明确需要且信任当前局域网时才启用联邦并选择 LAN 监听。核对 `bind_addr`、`bind_error`、`lan_urls`，以及 UDP 发现端口 `discovery_port`（默认 `47201`，可用 `FLOCK_DISCOVERY_PORT` 覆盖）。检查防火墙是否允许预期网络的连接与发现。
2. **监听未生效**　`FLOCK_ADDR` 或启动参数 `--addr` 会固定监听地址，阻止热切换。LAN 绑定失败时可能回退到回环。先核对 [launchd 实际服务](operations-runbook.md#spotlight-与-launchd)和启动参数，确认需要变更后再安排重启。管理接口和本机 SessionGraph 查询仍要求回环连接及回环 Host。远端应使用获授权的联邦路由。
3. **可选网关**　Apple Silicon 使用 `flock-iroh-gateway-aarch64-apple-darwin`，Intel 使用 `flock-iroh-gateway-x86_64-apple-darwin`。受管路径为 `<flock_home>/bin/flock-iroh-gateway`，默认根目录 `~/.config/flock`。核对 `iroh_module_path`、`iroh_module_version`、`iroh_module_download_error`、`iroh_online`。指向另一副本的 `FLOCK_IROH_GATEWAY_BIN` 会阻止受管原地更新。参见[网关校验](release-signing.md#iroh-gateway-updates)。
4. **UDP 受限**　双方启用 WSS 盲中继时，检查到各自配置中继的出站 TCP 443（或指定端口）。检查本机基线后再显式查询 `node=all`，分别判断连接失败与授权不足。

## English

[Local queries and Memory v2](sessiongraph.md#english) · [Operations runbook](operations-runbook.md#english)

A local Hub can combine results from paired nodes. Each node retains its own index, original sessions and Vault. This guide targets baseline `474b3da`.

### Verification scope

- **Interface behavior.** The references below define HTTP routes and roles, inbound grant fields, node defaults, MCP pagination, local hybrid retrieval weights and Desktop error fields.
- **Cross-machine acceptance criteria.** Verify cross-node RRF, per-node deadlines and cancellation, paged merging, remote read allowlisting, scope and room isolation and error sanitization in the deployed system. Interface definitions alone cannot establish remote enforcement. Check both allowed and excluded results with controlled data on each node.

### Follow a card to its evidence

1. Establish a baseline with `node=local`. For cross-machine retrieval, send the following JSON to the local `POST /api/v1/sessiongraph/query` or use the same arguments with MCP `flock_sessiongraph`.
2. Check `cards`, `remoteErrors` and pagination. Keep the chosen card's `nodeId, sessionId, startSeq, endSeq`. Session IDs can repeat across nodes.
3. Use `operation=session` and pass those values as `node, session_id, start_seq, end_seq`. If authorized and necessary, request an `event` on the same node and session using `seq`.

```json
{"operation":"recall","node":"all","query":"migration checks","limit":5,"offset":0}
```

HTTP `POST /api/v1/sessiongraph/query`, `GET /api/v1/sessiongraph/status` and MCP default to `local` when `node` is missing or blank. Set `all` explicitly to merge remote lists. For a targeted request reuse the card's `nodeId`. The [DSH tool description](../adapters/dsh-plugin-flock/src/tools.ts) still describes default fan-out and remote fallback on a local miss. The plugin forwards supplied fields directly, so an omitted node follows the Hub's local default.

### Authorization at the receiving Hub

| Endpoint | Gate |
| --- | --- |
| Local `POST /api/v1/sessiongraph/query` | Loopback connection and Host, plus Origin when present. Peers can request regular reads. HTTP `event`, `mode=raw` and indexing require Admin. |
| `POST /api/v1/federation/sessiongraph/query` | Requires `federation:sessiongraph`. The receiver should execute locally without onward forwarding. |
| `GET /api/v1/federation/work-record` | Requires separate `federation:work_record` permission. Search access alone does not grant it. |

The receiving Hub must enable federation. Both routes also accept broader `federation` or `*` grants. Workspace projections require explicit permissions. Prefer narrow grants. Local Peer identities cannot call federation routes directly. After pairing, check inbound authorization on the receiving node.

**Operation permissions and data filters are separate.** Omitted inbound `scopes` select the minimal CloudPull set for information, peers, dispatch, room reads and cloud inbox and replies. It includes neither SessionGraph query nor work-record permission. Creation rejects an explicitly empty scope list. The empty-array rule below applies to the data filters.

The protocol requires the `FederationInboundToken` fields `allowed_workspaces` and `allowed_sources` to intersect. Request filters can only narrow the result.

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
| `unavailableNodes` | The current Desktop type declares `hubId, displayName, reason` and omits `sinceAgoMs`. If a peer explicitly supplies this extension, interpret it as elapsed milliseconds. Never use it as a Unix timestamp or a `since` filter. A missing age is unknown. |

Sanitize remote errors. Share only node identifiers, error categories, status and retryability. Omit raw exceptions, headers, paths, search text and work records. An empty partial response cannot establish that all nodes had zero matches.

### Transport and cloud boundaries

Direct WebSocket, the Iroh bridge and the [encrypted WSS relay](relay.md#english) carry federation frames. Transport changes leave authorization, ranking and data ownership intact. [CloudPull](cloud-bridge.md) uses separate cloud inbox and reply grants. Joining a room grants no federated search or Vault access.

### macOS deployment and troubleshooting

Start in a local terminal on each machine. Remove credentials, personal paths and node details before sharing diagnostics.

```sh
flock federation status
flock federation iroh status
flock --json sessiongraph status --node local
```

1. **Listening and discovery.** Federation starts disabled. The Hub defaults to TCP `127.0.0.1:47200`. Enable federation and LAN listening only on a trusted network when needed. Check `bind_addr`, `bind_error`, `lan_urls` and UDP `discovery_port` (default `47201`, configurable via `FLOCK_DISCOVERY_PORT`). Check firewall access for connections and discovery on the intended network.
2. **Unexpected bind address.** `FLOCK_ADDR` or the startup flag `--addr` pins the listener and prevents live switching. A failed LAN bind can fall back to loopback. Check the [active launchd service](operations-runbook.md#spotlight-and-launchd) and arguments before scheduling a restart for an intended change. Administration and local SessionGraph queries still require both a loopback connection and loopback Host. Remote callers must use authorized federation routes.
3. **Optional gateway.** Apple Silicon uses `flock-iroh-gateway-aarch64-apple-darwin` and Intel uses `flock-iroh-gateway-x86_64-apple-darwin`. The managed path is `<flock_home>/bin/flock-iroh-gateway` under the default root `~/.config/flock` or its override. Check `iroh_module_path`, `iroh_module_version`, `iroh_module_download_error` and `iroh_online`. A different `FLOCK_IROH_GATEWAY_BIN` blocks managed in-place updates. See [gateway verification](release-signing.md#iroh-gateway-updates).
4. **Restricted UDP.** If both hubs opt into the WSS relay, check outbound TCP 443 or the configured port to each relay. Establish a local baseline before explicitly querying `node=all`. Distinguish connectivity failures from insufficient grants.

## 契约入口 / Contract references

[授权模型 / Grants](../crates/flock-core/src/federation.rs) · [认证 / Authentication](../crates/flock-hub/src/auth.rs) · [路由 / Routes](../crates/flock-hub/src/lib.rs) · [本机排序 / Local ranking](../crates/flock-sessiongraph/src/query.rs) · [分页 / MCP pagination](../crates/flock-hub/src/mcp.rs) · [传输 / Transport](../crates/flock-hub/src/federation_transport.rs) · [客户端字段 / Client fields](../apps/flock-desktop/src/types.ts)
