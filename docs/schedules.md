# Flock 房间定时任务（Scheduled Tasks）

[English](#english)

假设你想在每周一至周五早上 9 点汇总构建失败原因。ChatGPT 的两个会话分别跟进前端和后端，Kimi 需要在项目目录里启动新会话。创建一个定时任务，选中这三个目标，就能让它们在同一个房间里收到同一条消息。

**选择了几个目标就发几个。** 上例有两个节点、三个目标。全部派发成功时，房间里有 1 条消息和 3 条 delivery。只想看最近一次发到了哪里，可以用 `flock schedule list --json` 找到任务 ID，再用 `flock schedule runs '<id>'` 查看记录。

下文按共享接口契约说明行为。具体可用性和参数以安装版本为准。请将示例中的路径、房间和会话占位符替换成自己的值。

[CLI 命令](#用-cli-管理任务) · [MCP 操作](#调用-mcp-工具-flock_schedule) · [HTTP API](#hub-http-api-参考) · [WebSocket 事件](#接收-websocket-事件)

## 选择房间和会话

`ScheduleRoomMode` 决定每次把消息发到哪个房间。`session_strategy` 决定每个目标使用哪个会话。复用房间也可以每次启动新会话。

| `room_mode` | 执行时的行为 |
| --- | --- |
| `reuse_bound_room`（默认） | 复用 `room_id` 绑定的房间。未绑定、原房间缺失、已删除或已归档时，自动新建房间并将新 `room_id` 写回任务，供后续运行复用。按去重后的 `peer_id` 同步成员。 |
| `new_room_per_run` | 每次派发都传 `room_id: None`，单独创建房间。可从当次运行记录的 `room_id` 找到它。 |

例如，要让后续每次检查都开新房间并清除旧绑定，可向 `PATCH /api/v1/schedules/{id}` 提交 `{"room_mode": "new_room_per_run", "clear_room_id": true}`。`None` 表示内部没有指定房间，JSON 中空值写作 `null`。

`targets` 是 `flock_core::TargetRoute` 数组。每项都包含 `peer_id` 和 `session_strategy`。可以混选 `chatgpt` 与 `kimi`，也可以为同一个 `peer_id` 选择多个不同的 `existing` 会话。**只对房间成员去重，保留每一条目标路由。**

| `session_strategy` 示例 | 用途 |
| --- | --- |
| `{"kind": "auto"}` | 由 Flock 自动选择会话。 |
| `{"kind": "new", "cwd": "/projects/app", "title": "Build check"}` | 新建会话。`cwd` 和 `title` 可省略。`cwd` 为空或省略时，用任务的 `default_cwd` 回填。 |
| `{"kind": "existing", "session_id": "<session_a>", "fallback_to_new": true}` | 续接指定的 `session_id`。可选的 `fallback_to_new` 为 `true` 时允许在无法续接时新建会话。需要严格保留上下文时设为 `false`。 |

## 设置触发器和时区

`ScheduleTrigger` 用 `kind` 区分三种触发方式。下面每行都是一个完整的 `trigger` 值。

| 触发器 | JSON 示例 | 何时执行 |
| --- | --- | --- |
| `once` | `{"kind": "once", "run_at_ms": 1835398800000}` | 在指定的 Unix 毫秒时间戳（`i64`）执行一次。示例为 2028 年 2 月 29 日 01:00 UTC。 |
| `interval` | `{"kind": "interval", "every_secs": 600}` | 每 10 分钟。`every_secs` 是秒数（`u64`），创建和更新时均校验最小值 `10`。 |
| `cron` | `{"kind": "cron", "expr": "0 9 * * 1-5", "timezone": "+08:00"}` | 按指定时区的日历执行，示例为周一至周五 09:00。 |

`expr` 是五字段字符串 `min hour dom month dow`，从分钟开始，没有秒字段。

| 字段 | 范围 | 示例 |
| --- | --- | --- |
| `min` 分钟 | `0–59` | `*/15` 表示第 0、15、30、45 分钟 |
| `hour` 小时 | `0–23` | `9,17` 表示 9 点和 17 点 |
| `dom` 月内日期 | `1–31` | `1-5` 表示每月 1 日至 5 日 |
| `month` 月份 | `1–12` | `2` 表示 2 月 |
| `dow` 星期 | `0–7` | `1-5` 表示周一至周五，`0` 和 `7` 都表示周日 |

| 写法 | 含义 | 完整示例 |
| --- | --- | --- |
| `*` | 任意值 | `0 * * * *` 每小时整点 |
| `*/n` | 在字段范围内按步长 `n` 取值 | `*/15 * * * *` 每刻钟 |
| `a-b` | 包含两端的范围 | `0 9 * * 1-5` 周一至周五 09:00 |
| `a,b` | 列举多个值 | `30 9,17 * * *` 每天 09:30 和 17:30 |
| `a-b/n` | 从 `a` 开始，在范围内每隔 `n` 取值 | `0 8-16/2 * * *` 每天 08:00、10:00、12:00、14:00、16:00 |

当 `dom` 和 `dow` 都受限时，**满足其一即匹配**。例如 `0 9 1 * 1` 在每月 1 日或每周一 09:00 运行。两者之一为 `*` 时只看另一项。`0 9 29 2 *` 只在闰年的 2 月 29 日运行。两者都是 `*` 时，所选月份内每天都匹配。

`timezone` 可省略。省略、`null` 或 `"local"` 使用 Hub 所在机器的本地时区。`"UTC"` 使用协调世界时。`"+08:00"` 和 `"-05:00"` 是固定偏移，不随夏令时调整。

## 从到期到派发

1. Hub 用 `spawn_scheduler` 启动后台调度器，按 `next_run_at` 查找到期任务。每次等待最长 30 秒。任务变更可通过 `Notify` 立即唤醒调度器，重新计算等待时间。
2. 每个任务有一把执行锁。定时触发和手动执行共用这把锁，避免同一任务并发重入。若 `is_sleeping()` 为真，Hub 调用 `wake_from_sleep()` 退出深度休眠。
3. 若 `global_paused` 为真，Hub 跳过本次派发并留下运行记录。否则，Hub 按房间模式确定目标房间，逐个校验目标并派发。一个目标失败不影响其他有效目标的派发。
4. Hub 将任务状态保存在 SQLite 的 `scheduled_tasks` 中，将每次运行写入 `schedule_runs`，并通过 WebSocket 通知客户端。索引支持按到期时间查找任务和按任务查询近期记录。**删除任务会级联删除其运行记录。**

`ScheduleRunStatus` 描述本次派发结果。要确认目标是否完成了提示词要求的工作，还需查看房间回复。

| `status` | 如何解读 |
| --- | --- |
| `succeeded` | 所有目标都已派发。 |
| `partial` | 只有部分目标派发成功。对照 `target_count`、`dispatched_count`、`delivery_ids` 和 `error`。 |
| `failed` | 全部目标均未派发成功。检查 `error` 和任务的 `last_error`。 |
| `skipped_paused` | 全局暂停，本次没有派发。周期任务推进 `next_run_at`，`once` 自动禁用。 |

`once` 执行后自动禁用，包括失败或因全局暂停跳过的情况。`interval` 和 `cron` 错过多个周期时，恢复后最多补发一次，随后将 `next_run_at` 推进到严格晚于 `now_ms` 的时间，避免集中补发。例如每 10 分钟运行一次，错过 09:00、09:10 和 09:20，09:26 恢复时只补发一次。

## 用 CLI 管理任务

用 `flock schedule --help` 查看子命令，用 `flock schedule create --help` 确认 `--at` 的时间格式。`--name` 指定任务名称，`--room-mode` 可选 `reuse_bound_room` 或 `new_room_per_run`。下表中的位置参数 `<id>` 和 HTTP 路径中的 `{id}` 都取自 `ScheduledTask.id`。

| CLI | `flock_schedule` 操作 | 用途 |
| --- | --- | --- |
| `flock schedule list` | `list` | 列出任务和 ID |
| `flock schedule create` | `create` | 创建任务 |
| `flock schedule get '<id>'` | `get` | 查看任务和最近运行 |
| `flock schedule update '<id>'` | `update` | 修改任务 |
| `flock schedule enable '<id>'` | `update` | 设 `enabled` 为 `true` |
| `flock schedule disable '<id>'` | `update` | 设 `enabled` 为 `false`，保留记录 |
| `flock schedule run '<id>'` | `run_now` | 立即触发一次真实派发 |
| `flock schedule runs '<id>'` | `runs` | 查看运行记录 |
| `flock schedule delete '<id>'` | `delete` | 删除任务及其运行记录 |

`--target peer:auto|new[:cwd]|existing:<sid>[:fallback]` 可重复传入。每个目标都带节点前缀。用 `--cwd` 设置任务的 `default_cwd`，用 `--room-id` 指定绑定房间。下面让 Kimi 继承默认目录，第二个 ChatGPT 会话允许回退到新会话。

```bash
flock schedule create --name build-check --cron "0 9 * * 1-5" --tz "+08:00" \
  --room-mode reuse_bound_room --room-id 'room-<old>' --cwd /projects/app \
  --target 'chatgpt:existing:<session_a>' --target 'chatgpt:existing:<session_b>:fallback' \
  --target kimi:new --prompt "汇总构建失败原因。"
flock schedule list --json
flock schedule get '<id>'
flock schedule update '<id>' --prompt "按模块汇总构建失败原因。"
flock schedule disable '<id>'
flock schedule enable '<id>'
flock schedule run '<id>'
flock schedule runs '<id>' --json

# 仅在不再需要任务及其历史时执行。删除任务会级联删除全部运行记录。
flock schedule delete '<id>'
```

创建时从 `--cron`、`--every-secs` 和 `--at` 中选一个。下面是另外两种用法，分别演示指定目标目录和自动选会话。

```bash
flock schedule create --name interval-check --every-secs 600 \
  --target kimi:new:/projects/app --prompt "检查构建日志。"
flock schedule create --name reminder --at '<time>' \
  --target chatgpt:auto --prompt "提醒我查看构建报告。"
```

## 调用 MCP 工具 `flock_schedule`

每个示例都是一次独立调用的参数。用 `operation` 指定操作，操作单个任务时用 `id` 指定任务。创建和更新时，将请求字段与 `operation` 放在同一层。

**创建**周一至周五运行的任务。同一节点续接两个会话，另一节点启动新会话。这里第二个目标只能续接原会话。

```json
{
  "operation": "create",
  "name": "build-check",
  "trigger": {"kind": "cron", "expr": "0 9 * * 1-5", "timezone": "+08:00"},
  "prompt": "汇总构建失败原因。",
  "targets": [
    {
      "peer_id": "chatgpt",
      "session_strategy": {"kind": "existing", "session_id": "<session_a>"}
    },
    {
      "peer_id": "chatgpt",
      "session_strategy": {"kind": "existing", "session_id": "<session_b>", "fallback_to_new": false}
    },
    {
      "peer_id": "kimi",
      "session_strategy": {"kind": "new", "title": "Build check"}
    }
  ],
  "room_id": "room-<old>",
  "default_cwd": "/projects/app"
}
```

**列出**任务，查找 ID。

```json
{"operation": "list"}
```

**查看**某个任务及其最近运行。

```json
{"operation": "get", "id": "sched-<uuid>"}
```

**更新**任务，清除房间绑定。复用模式下，下次运行会绑定新房间。

```json
{"operation": "update", "id": "sched-<uuid>", "clear_room_id": true}
```

**立即运行**，向目标发送提示词。

```json
{"operation": "run_now", "id": "sched-<uuid>"}
```

**查询记录**，核对目标数和成功派发数。

```json
{"operation": "runs", "id": "sched-<uuid>", "limit": 50}
```

**删除**前先保存需要保留的运行记录。

```json
{"operation": "delete", "id": "sched-<uuid>"}
```

## Hub HTTP API 参考

本机 Hub 示例地址为 `http://127.0.0.1:47200`。写接口（`POST`、`PATCH`、`DELETE`，包括立即运行）与 `/api/v1/worktrees` 一样需要管理员认证。请求头示例为 `Authorization: Bearer <ADMIN_TOKEN>`。有 JSON 请求体时使用 `Content-Type: application/json`。请勿把凭证放进 URL、提示词或 AI 客户端配置。

| 方法和路径 | 请求体 | 成功响应结构 |
| --- | --- | --- |
| `GET /api/v1/schedules` | — | `{ "schedules": ScheduledTask[] }` |
| `POST /api/v1/schedules` | `CreateScheduleRequest` | `ScheduledTask` |
| `GET /api/v1/schedules/{id}` | — | `{ "schedule": ScheduledTask, "recent_runs": ScheduleRunRecord[] }` |
| `PATCH /api/v1/schedules/{id}` | `UpdateScheduleRequest` | `ScheduledTask` |
| `DELETE /api/v1/schedules/{id}` | — | `{ "deleted": true, "id": string }` |
| `POST /api/v1/schedules/{id}/run` | — | `{ "schedule": ScheduledTask, "run": ScheduleRunRecord }` |
| `GET /api/v1/schedules/{id}/runs?limit=50` | — | `{ "runs": ScheduleRunRecord[] }` |

### 请求校验

HTTP 和 MCP 请求遵循以下规则。

| 字段或操作 | 校验规则 |
| --- | --- |
| `name`、`prompt`、`targets` | 名称和提示词均须非空，目标数组至少包含一项。 |
| `interval.every_secs` | 创建或更新间隔任务时，间隔至少为 `10` 秒。 |
| `clear_room_id`、`clear_default_cwd` | 仅限更新。`clear_room_id` 与 `room_id` 不能同时传入，`clear_default_cwd` 与 `default_cwd` 也不能同时传入。 |
| `PATCH` / `update` | 至少提供一个变更字段。空更新会被拒绝。 |
| `id` | 路径安全校验会拒绝 `.` 和 `..` 路径段。 |
| `runs` 的 `limit` | 必须为正整数，默认 `50`。 |

### 字段与类型

JSON 字段使用 `snake_case`。时间戳均为 Unix 毫秒。`CreateScheduleRequest` 用于创建，`UpdateScheduleRequest` 用于局部更新。更新时可省略不变的字段。要解除绑定或移除默认目录，使用对应的清除标志。

| 字段 | 类型 | 创建 | 更新 | `ScheduledTask` | 含义 |
| --- | --- | --- | --- | --- | --- |
| `name` | `string` | 必填 | 可选 | 有 | 任务名称 |
| `enabled` | `boolean` | 可选 | 可选 | 有 | 是否启用，默认 `true` |
| `trigger` | `ScheduleTrigger` | 必填 | 可选 | 有 | 触发方式和时间 |
| `prompt` | `string` | 必填 | 可选 | 有 | 房间消息正文 |
| `targets` | `TargetRoute[]` | 必填 | 可选 | 有 | 每个所选会话或节点各占一项 |
| `room_mode` | `ScheduleRoomMode` | 可选 | 可选 | 有 | 房间模式，默认 `reuse_bound_room` |
| `room_id` | `string` | 可选或 `null` | 可选 | 可选或 `null` | 绑定的房间 ID |
| `default_cwd` | `string` | 可选或 `null` | 可选 | 可选或 `null` | 新会话的默认工作目录 |
| `clear_room_id` | `boolean` | — | 可选 | — | 设为 `true` 清除房间绑定 |
| `clear_default_cwd` | `boolean` | — | 可选 | — | 设为 `true` 清除默认目录 |

`ScheduledTask` 还包含以下标识、调度状态和时间。

| 字段 | 类型 | 返回值 | 含义 |
| --- | --- | --- | --- |
| `id` | `string` | 有 | 任务标识 `sched-<uuid>` |
| `next_run_at` | `number` | 可选或 `null` | 下次计划运行时间 |
| `last_run_at` | `number` | 可选或 `null` | 最近一次运行时间 |
| `last_run_status` | `ScheduleRunStatus` | 可选或 `null` | 最近一次派发结果 |
| `last_room_id` | `string` | 可选或 `null` | 最近一次运行使用的房间 |
| `last_message_id` | `string` | 可选或 `null` | 最近一次运行的房间消息 |
| `last_error` | `string` | 可选或 `null` | 最近的错误信息 |
| `run_count` | `number` | 有 | 运行次数 |
| `created_at` | `number` | 有 | 创建时间 |
| `updated_at` | `number` | 有 | 更新时间 |

每条 `ScheduleRunRecord` 描述一次触发。用 `schedule_id` 关联任务，用 `room_id` 和 `message_id` 回到当时的对话。

| 字段 | 类型 | 返回值 | 含义 |
| --- | --- | --- | --- |
| `id` | `string` | 有 | 运行标识 `srun-<uuid>` |
| `schedule_id` | `string` | 有 | 对应的 `ScheduledTask.id` |
| `triggered_at` | `number` | 有 | 触发时间 |
| `manual` | `boolean` | 有 | 手动触发为 `true`，定时触发为 `false` |
| `status` | `ScheduleRunStatus` | 有 | 本次派发结果 |
| `room_id` | `string` | 可选或 `null` | 本次使用的房间 |
| `message_id` | `string` | 可选或 `null` | 本次的房间消息 ID |
| `target_count` | `number` | 有 | 所选目标数，含同一节点的不同会话 |
| `dispatched_count` | `number` | 有 | 成功派发的目标数 |
| `delivery_ids` | `string[]` | 有 | 本次派发对应的 delivery ID 列表 |
| `error` | `string` | 可选或 `null` | 本次错误信息 |

### 请求和响应示例

以下操作依次作用于同一任务，时间按 `+08:00` 表示。错误文字仅作示例。先用 `GET /api/v1/schedules` 列出任务。尚未创建任务时，响应中的列表为空。

```json
{"schedules": []}
```

**创建。** 向 `POST /api/v1/schedules` 发送以下请求体，绑定已有房间。省略 `enabled` 和 `room_mode`，使用默认值。

```json
{
  "name": "build-check",
  "trigger": {"kind": "cron", "expr": "0 9 * * 1-5", "timezone": "+08:00"},
  "prompt": "汇总构建失败原因。",
  "targets": [
    {
      "peer_id": "chatgpt",
      "session_strategy": {"kind": "existing", "session_id": "<session_a>"}
    },
    {
      "peer_id": "chatgpt",
      "session_strategy": {"kind": "existing", "session_id": "<session_b>", "fallback_to_new": false}
    },
    {
      "peer_id": "kimi",
      "session_strategy": {"kind": "new", "title": "Build check"}
    }
  ],
  "room_id": "room-<old>",
  "default_cwd": "/projects/app"
}
```

创建响应直接返回 `ScheduledTask`。示例在 2028 年 2 月 28 日周一 08:00 创建，首次计划运行时间为当天 09:00。

```json
{
  "id": "sched-<uuid>", "name": "build-check", "enabled": true,
  "trigger": {"kind": "cron", "expr": "0 9 * * 1-5", "timezone": "+08:00"},
  "prompt": "汇总构建失败原因。",
  "targets": [
    {"peer_id": "chatgpt", "session_strategy": {"kind": "existing", "session_id": "<session_a>"}},
    {"peer_id": "chatgpt", "session_strategy": {"kind": "existing", "session_id": "<session_b>", "fallback_to_new": false}},
    {"peer_id": "kimi", "session_strategy": {"kind": "new", "title": "Build check"}}
  ],
  "room_mode": "reuse_bound_room", "room_id": "room-<old>", "default_cwd": "/projects/app",
  "next_run_at": 1835312400000, "last_run_at": null, "last_run_status": null,
  "last_room_id": null, "last_message_id": null,
  "last_error": null, "run_count": 0,
  "created_at": 1835308800000, "updated_at": 1835308800000
}
```

**查看详情。** `GET /api/v1/schedules/{id}` 返回任务及近期记录。此时还没有运行记录。

```json
{
  "schedule": {
    "id": "sched-<uuid>", "name": "build-check", "enabled": true,
    "trigger": {"kind": "cron", "expr": "0 9 * * 1-5", "timezone": "+08:00"},
    "prompt": "汇总构建失败原因。",
    "targets": [
      {"peer_id": "chatgpt", "session_strategy": {"kind": "existing", "session_id": "<session_a>"}},
      {"peer_id": "chatgpt", "session_strategy": {"kind": "existing", "session_id": "<session_b>", "fallback_to_new": false}},
      {"peer_id": "kimi", "session_strategy": {"kind": "new", "title": "Build check"}}
    ],
    "room_mode": "reuse_bound_room", "room_id": "room-<old>", "default_cwd": "/projects/app",
    "next_run_at": 1835312400000, "last_run_at": null, "last_run_status": null,
    "last_room_id": null, "last_message_id": null,
    "last_error": null, "run_count": 0,
    "created_at": 1835308800000, "updated_at": 1835308800000
  },
  "recent_runs": []
}
```

**解除绑定。** 08:05 向 `PATCH /api/v1/schedules/{id}` 发送以下请求体，保留 `default_cwd`。如需同时清除默认目录，可改用 `{"clear_room_id": true, "clear_default_cwd": true}`。

```json
{"clear_room_id": true}
```

更新响应直接返回任务。此时 `room_id` 为 `null`。

```json
{
  "id": "sched-<uuid>", "name": "build-check", "enabled": true,
  "trigger": {"kind": "cron", "expr": "0 9 * * 1-5", "timezone": "+08:00"},
  "prompt": "汇总构建失败原因。",
  "targets": [
    {"peer_id": "chatgpt", "session_strategy": {"kind": "existing", "session_id": "<session_a>"}},
    {"peer_id": "chatgpt", "session_strategy": {"kind": "existing", "session_id": "<session_b>", "fallback_to_new": false}},
    {"peer_id": "kimi", "session_strategy": {"kind": "new", "title": "Build check"}}
  ],
  "room_mode": "reuse_bound_room", "room_id": null, "default_cwd": "/projects/app",
  "next_run_at": 1835312400000, "last_run_at": null, "last_run_status": null,
  "last_room_id": null, "last_message_id": null,
  "last_error": null, "run_count": 0,
  "created_at": 1835308800000, "updated_at": 1835309100000
}
```

**立即运行。** 08:10 调用 `POST /api/v1/schedules/{id}/run`，无需请求体。响应包含更新后的任务和当次记录。Hub 创建并绑定了新房间。第二个 ChatGPT 会话不可用，另外两个目标派发成功，因此状态是 `partial`。

```json
{
  "schedule": {
    "id": "sched-<uuid>", "name": "build-check", "enabled": true,
    "trigger": {"kind": "cron", "expr": "0 9 * * 1-5", "timezone": "+08:00"},
    "prompt": "汇总构建失败原因。",
    "targets": [
      {"peer_id": "chatgpt", "session_strategy": {"kind": "existing", "session_id": "<session_a>"}},
      {"peer_id": "chatgpt", "session_strategy": {"kind": "existing", "session_id": "<session_b>", "fallback_to_new": false}},
      {"peer_id": "kimi", "session_strategy": {"kind": "new", "title": "Build check"}}
    ],
    "room_mode": "reuse_bound_room", "room_id": "room-<new>", "default_cwd": "/projects/app",
    "next_run_at": 1835312400000, "last_run_at": 1835309400000, "last_run_status": "partial",
    "last_room_id": "room-<new>", "last_message_id": "msg-<id>",
    "last_error": "会话 <session_b> 不可用", "run_count": 1,
    "created_at": 1835308800000, "updated_at": 1835309400000
  },
  "run": {
    "id": "srun-<uuid>", "schedule_id": "sched-<uuid>",
    "triggered_at": 1835309400000, "manual": true, "status": "partial",
    "room_id": "room-<new>", "message_id": "msg-<id>",
    "target_count": 3, "dispatched_count": 2,
    "delivery_ids": ["<delivery_a>", "<delivery_b>"],
    "error": "会话 <session_b> 不可用"
  }
}
```

**查历史。** `GET /api/v1/schedules/{id}/runs?limit=50` 请求最近的 50 条记录。示例中只有一次手动运行。

```json
{
  "runs": [
    {
      "id": "srun-<uuid>", "schedule_id": "sched-<uuid>",
      "triggered_at": 1835309400000, "manual": true, "status": "partial",
      "room_id": "room-<new>", "message_id": "msg-<id>",
      "target_count": 3, "dispatched_count": 2,
      "delivery_ids": ["<delivery_a>", "<delivery_b>"],
      "error": "会话 <session_b> 不可用"
    }
  ]
}
```

**删除。** `DELETE /api/v1/schedules/{id}` 同时删除运行记录。如需保留记录，请改用 `PATCH` 将 `enabled` 设为 `false`。以下是删除成功的响应。

```json
{"deleted": true, "id": "sched-<uuid>"}
```

## 接收 WebSocket 事件

`/ws/ui` 上的 `WsUiEvent` 用 `type` 标识事件，`payload` 携带数据。下面是四个独立的事件示例。

| 事件 | 载荷 | 客户端处理 |
| --- | --- | --- |
| `snapshot` | `snapshot.schedules` 对应 `payload.schedules`，可选的 `ScheduledTask[]` | 字段存在时载入列表。旧版本可能省略，不能据此判断任务已删除。 |
| `schedule_updated` | `ScheduledTask` | 按 `id` 插入或替换任务。 |
| `schedule_run_recorded` | `ScheduleRunRecord` | 用 `schedule_id` 找到任务，按运行 `id` 合并记录。 |
| `schedule_deleted` | `{"id": "sched-<uuid>"}` | 按 `id` 移除任务及其缓存的运行记录。 |

```json
{
  "type": "snapshot",
  "payload": {"paused": false, "peers": [], "sessions": [], "rooms": [], "deliveries": [], "schedules": []}
}
```

```json
{
  "type": "schedule_updated",
  "payload": {
    "id": "sched-<uuid>", "name": "build-check", "enabled": true,
    "trigger": {"kind": "cron", "expr": "0 9 * * 1-5", "timezone": "+08:00"},
    "prompt": "汇总构建失败原因。",
    "targets": [
      {"peer_id": "chatgpt", "session_strategy": {"kind": "existing", "session_id": "<session_a>"}},
      {"peer_id": "chatgpt", "session_strategy": {"kind": "existing", "session_id": "<session_b>", "fallback_to_new": false}},
      {"peer_id": "kimi", "session_strategy": {"kind": "new", "title": "Build check"}}
    ],
    "room_mode": "reuse_bound_room", "room_id": "room-<new>", "default_cwd": "/projects/app",
    "next_run_at": 1835312400000, "last_run_at": 1835309400000, "last_run_status": "partial",
    "last_room_id": "room-<new>", "last_message_id": "msg-<id>",
    "last_error": "会话 <session_b> 不可用", "run_count": 1,
    "created_at": 1835308800000, "updated_at": 1835309400000
  }
}
```

```json
{
  "type": "schedule_run_recorded",
  "payload": {
    "id": "srun-<uuid>", "schedule_id": "sched-<uuid>",
    "triggered_at": 1835309400000, "manual": true, "status": "partial",
    "room_id": "room-<new>", "message_id": "msg-<id>",
    "target_count": 3, "dispatched_count": 2,
    "delivery_ids": ["<delivery_a>", "<delivery_b>"],
    "error": "会话 <session_b> 不可用"
  }
}
```

```json
{"type": "schedule_deleted", "payload": {"id": "sched-<uuid>"}}
```

## 排查和使用建议

- **到点没有消息。** 先看 `enabled`、`next_run_at` 和 `last_run_status`。若为 `skipped_paused`，检查 `global_paused`。暂停期间跳过的 `once` 已禁用，需要重新安排时间。
- **机器唤醒后只发了一次。** Hub 能自行退出深度休眠。操作系统挂起时调度器无法运行，也不能保证唤醒机器。保持 Hub 运行并让主机在预定时间保持唤醒。恢复后按补发规则处理。
- **时间相差几小时。** 按 Hub 所在机器的时区核对 `local`。跨时区协作时可显式选 `UTC` 或固定偏移。确认 `run_at_ms` 使用毫秒，`every_secs` 使用秒。
- **部分目标没收到。** 用 `flock_list_sessions` 核对 `session_id`，再检查目标权限、项目路径和 `fallback_to_new`。重跑会再次向全部所选目标派发，成功的目标可能收到重复消息。
- **命令或事件不可用。** 核对 CLI 和 Hub 的安装版本、`flock schedule --help` 及 MCP 工具清单。写请求被拒时检查管理员认证，排障时只分享脱敏后的错误。

## English

Suppose you want a summary of build failures at 9 a.m. every Monday through Friday. Two ChatGPT sessions track the frontend and backend separately, and Kimi needs a fresh session in the project directory. Select all three targets in one scheduled task to send the same message to them in one room.

**Select N targets and Flock dispatches to all N.** Here two peers account for three targets. A successful run produces one room message and three deliveries. To check where a run went, find the task ID with `flock schedule list --json` and inspect `flock schedule runs '<id>'`.

This guide describes the shared interface contract. Check your installed version for availability and exact arguments. Replace sample paths, room IDs and session IDs with your own values.

[CLI commands](#manage-tasks-from-the-cli) · [MCP operations](#call-the-mcp-tool-flock_schedule) · [HTTP API](#hub-http-api) · [WebSocket events](#receive-websocket-events)

### Choose a room and sessions

`ScheduleRoomMode` selects the room for each run. Each target's `session_strategy` selects its session. You can start fresh sessions while keeping one room.

| `room_mode` | What happens on each run |
| --- | --- |
| `reuse_bound_room` (default) | Reuse the room bound by `room_id`. If the task has no binding or the room is missing, deleted or archived, create a room and save its `room_id` on the task for later runs. Sync membership using distinct `peer_id` values. |
| `new_room_per_run` | Pass `room_id: None` on every dispatch to create a separate room. Find it in the run record's `room_id`. |

For example, send `{"room_mode": "new_room_per_run", "clear_room_id": true}` to `PATCH /api/v1/schedules/{id}` to clear the old binding and start a fresh room for each future check. Internally, `None` means no room was specified. JSON uses `null` for an empty value.

`targets` is an array of `flock_core::TargetRoute` objects. Each entry has a `peer_id` and a `session_strategy`. Mix peers such as `chatgpt` and `kimi` or select several distinct `existing` sessions on one peer. **Deduplicate room members only. Keep every target route.**

| Sample `session_strategy` | When to use it |
| --- | --- |
| `{"kind": "auto"}` | Let Flock choose the session. |
| `{"kind": "new", "cwd": "/projects/app", "title": "Build check"}` | Start a session. Both `cwd` and `title` are optional. An empty or omitted `cwd` inherits the task's `default_cwd`. |
| `{"kind": "existing", "session_id": "<session_a>", "fallback_to_new": true}` | Resume the specified `session_id`. Set the optional `fallback_to_new` to `true` to allow a fresh session if resuming fails. Set it to `false` when preserving context is essential. |

### Set a trigger and time zone

`ScheduleTrigger` uses `kind` to select one of three triggers. Each row shows a complete `trigger` value.

| Trigger | JSON example | When it runs |
| --- | --- | --- |
| `once` | `{"kind": "once", "run_at_ms": 1835398800000}` | Once at the given Unix timestamp in milliseconds (`i64`). The example is February 29, 2028 at 01:00 UTC. |
| `interval` | `{"kind": "interval", "every_secs": 600}` | Every 10 minutes. Flock checks that `every_secs` (seconds, `u64`) is at least `10` on both create and update. |
| `cron` | `{"kind": "cron", "expr": "0 9 * * 1-5", "timezone": "+08:00"}` | On a calendar in the selected time zone. This example runs Monday through Friday at 09:00. |

`expr` is a five-field string in the order `min hour dom month dow`. It starts with minutes and has no seconds field.

| Field | Range | Example |
| --- | --- | --- |
| `min` (minute) | `0–59` | `*/15` selects minutes 0, 15, 30 and 45 |
| `hour` | `0–23` | `9,17` selects hours 9 and 17 |
| `dom` (day of month) | `1–31` | `1-5` selects the first five days of the month |
| `month` | `1–12` | `2` selects February |
| `dow` (day of week) | `0–7` | `1-5` selects Monday through Friday. Both `0` and `7` mean Sunday. |

| Syntax | Meaning | Complete example |
| --- | --- | --- |
| `*` | Any value | `0 * * * *` on the hour |
| `*/n` | Step by `n` across the field | `*/15 * * * *` every quarter hour |
| `a-b` | Inclusive range | `0 9 * * 1-5` at 09:00 Monday through Friday |
| `a,b` | List of values | `30 9,17 * * *` at 09:30 and 17:30 daily |
| `a-b/n` | Step by `n` from `a` through the range | `0 8-16/2 * * *` at 08:00, 10:00, 12:00, 14:00 and 16:00 daily |

When both `dom` and `dow` are restricted, **either one can match**. For example, `0 9 1 * 1` runs at 09:00 on the first day of each month or on any Monday. When one field is `*`, only the other constrains the day. `0 9 29 2 *` runs only on February 29 in leap years. When both are `*`, every day in the selected months matches.

Omit `timezone` or use `null` or `"local"` for the Hub machine's local time zone. Use `"UTC"` for Coordinated Universal Time. Fixed offsets such as `"+08:00"` and `"-05:00"` stay constant through daylight saving changes.

### From due time to dispatch

1. The Hub starts a background scheduler with `spawn_scheduler`. It looks for tasks due by `next_run_at` and waits up to 30 seconds at a time. When tasks change, `Notify` can wake the scheduler immediately to recalculate the wait.
2. Scheduled and manual runs share a per-task execution lock so the same task cannot run concurrently with itself. If `is_sleeping()` is true, the Hub calls `wake_from_sleep()` to exit deep sleep.
3. If `global_paused` is true, the Hub skips dispatch and records the run. Otherwise it selects the room, validates each target and dispatches to the valid ones. One failing target does not block the others.
4. The Hub stores tasks in SQLite's `scheduled_tasks` table, writes each run to `schedule_runs` and notifies clients over WebSocket. Indexes support due-time lookups and recent runs by task. **Deleting a task cascades to its run records.**

`ScheduleRunStatus` describes dispatch. Check the room replies to see whether peers completed the work requested in the prompt.

| `status` | How to interpret it |
| --- | --- |
| `succeeded` | All targets received a dispatch. |
| `partial` | Some dispatches succeeded. Compare `target_count`, `dispatched_count`, `delivery_ids` and `error`. |
| `failed` | No dispatch succeeded. Check `error` and the task's `last_error`. |
| `skipped_paused` | Global pause prevented dispatch. Recurring tasks advance `next_run_at` and `once` tasks disable themselves. |

A `once` task disables itself after the run, including failure or a skip during global pause. If an `interval` or `cron` task misses several occurrences, the Hub catches up at most once and advances `next_run_at` strictly past `now_ms` to prevent a burst of messages. For example, if a ten-minute task misses 09:00, 09:10 and 09:20, resuming at 09:26 triggers just one catch-up dispatch.

### Manage tasks from the CLI

Run `flock schedule --help` for subcommands and `flock schedule create --help` for the `--at` time format. Set the task name with `--name`. The `--room-mode` option accepts `reuse_bound_room` or `new_room_per_run`. Use `ScheduledTask.id` for both the positional argument `<id>` below and the HTTP path parameter `{id}`.

| CLI | `flock_schedule` operation | Purpose |
| --- | --- | --- |
| `flock schedule list` | `list` | List tasks and IDs |
| `flock schedule create` | `create` | Create a task |
| `flock schedule get '<id>'` | `get` | Inspect a task and recent runs |
| `flock schedule update '<id>'` | `update` | Edit a task |
| `flock schedule enable '<id>'` | `update` | Set `enabled` to `true` |
| `flock schedule disable '<id>'` | `update` | Set `enabled` to `false` and keep history |
| `flock schedule run '<id>'` | `run_now` | Trigger an actual dispatch immediately |
| `flock schedule runs '<id>'` | `runs` | Inspect run records |
| `flock schedule delete '<id>'` | `delete` | Delete a task and its run records |

Repeat `--target peer:auto|new[:cwd]|existing:<sid>[:fallback]` for multiple routes. Prefix each route with its peer. Use `--cwd` for the task's `default_cwd` and `--room-id` to bind a room. Here Kimi inherits the default directory and the second ChatGPT route allows a fresh session as a fallback.

```bash
flock schedule create --name build-check --cron "0 9 * * 1-5" --tz "+08:00" \
  --room-mode reuse_bound_room --room-id 'room-<old>' --cwd /projects/app \
  --target 'chatgpt:existing:<session_a>' --target 'chatgpt:existing:<session_b>:fallback' \
  --target kimi:new --prompt "Summarize build failures."
flock schedule list --json
flock schedule get '<id>'
flock schedule update '<id>' --prompt "Summarize build failures by module."
flock schedule disable '<id>'
flock schedule enable '<id>'
flock schedule run '<id>'
flock schedule runs '<id>' --json

# Run only when you no longer need the task or its history. Deletion also removes all run records.
flock schedule delete '<id>'
```

Choose one of `--cron`, `--every-secs` and `--at` when creating a task. The other two examples show a per-target directory and automatic session selection.

```bash
flock schedule create --name interval-check --every-secs 600 \
  --target kimi:new:/projects/app --prompt "Check the build logs."
flock schedule create --name reminder --at '<time>' \
  --target chatgpt:auto --prompt "Remind me to review the build report."
```

### Call the MCP tool `flock_schedule`

Each example shows the arguments for one call. Use `operation` to select the action and `id` to identify a single task. For creation and updates, put the request fields at the same level as `operation`.

**Create** a weekday task with two existing sessions on the same peer and one new session on a different peer. Here the second route requires its original session.

```json
{
  "operation": "create",
  "name": "build-check",
  "trigger": {"kind": "cron", "expr": "0 9 * * 1-5", "timezone": "+08:00"},
  "prompt": "Summarize build failures.",
  "targets": [
    {
      "peer_id": "chatgpt",
      "session_strategy": {"kind": "existing", "session_id": "<session_a>"}
    },
    {
      "peer_id": "chatgpt",
      "session_strategy": {"kind": "existing", "session_id": "<session_b>", "fallback_to_new": false}
    },
    {
      "peer_id": "kimi",
      "session_strategy": {"kind": "new", "title": "Build check"}
    }
  ],
  "room_id": "room-<old>",
  "default_cwd": "/projects/app"
}
```

**List** tasks to find their IDs.

```json
{"operation": "list"}
```

**Get** one task and its recent runs.

```json
{"operation": "get", "id": "sched-<uuid>"}
```

**Update** the task to clear the room binding. The next run in reuse mode will bind a new room.

```json
{"operation": "update", "id": "sched-<uuid>", "clear_room_id": true}
```

**Run now** to send the prompt immediately.

```json
{"operation": "run_now", "id": "sched-<uuid>"}
```

**Inspect runs** to compare target and dispatch counts.

```json
{"operation": "runs", "id": "sched-<uuid>", "limit": 50}
```

**Delete** only after saving any history you need.

```json
{"operation": "delete", "id": "sched-<uuid>"}
```

### Hub HTTP API

The examples use the local Hub at `http://127.0.0.1:47200`. As with `/api/v1/worktrees`, writes (`POST`, `PATCH` and `DELETE`, including immediate runs) require admin authentication. A sample header is `Authorization: Bearer <ADMIN_TOKEN>`. Send `Content-Type: application/json` for JSON bodies. Keep credentials out of URLs, prompts and AI client configuration.

| Method and path | Request body | Success response shape |
| --- | --- | --- |
| `GET /api/v1/schedules` | — | `{ "schedules": ScheduledTask[] }` |
| `POST /api/v1/schedules` | `CreateScheduleRequest` | `ScheduledTask` |
| `GET /api/v1/schedules/{id}` | — | `{ "schedule": ScheduledTask, "recent_runs": ScheduleRunRecord[] }` |
| `PATCH /api/v1/schedules/{id}` | `UpdateScheduleRequest` | `ScheduledTask` |
| `DELETE /api/v1/schedules/{id}` | — | `{ "deleted": true, "id": string }` |
| `POST /api/v1/schedules/{id}/run` | — | `{ "schedule": ScheduledTask, "run": ScheduleRunRecord }` |
| `GET /api/v1/schedules/{id}/runs?limit=50` | — | `{ "runs": ScheduleRunRecord[] }` |

#### Request validation

These rules apply to HTTP and MCP requests.

| Field or operation | Validation rule |
| --- | --- |
| `name`, `prompt`, `targets` | The name and prompt must both be nonempty. The targets array must contain at least one entry. |
| `interval.every_secs` | The minimum interval is `10` seconds on creation and update. |
| `clear_room_id`, `clear_default_cwd` | Updates only. Do not send `clear_room_id` with `room_id` or `clear_default_cwd` with `default_cwd` in the same request. |
| `PATCH` / `update` | Supply at least one field to change. The Hub rejects empty updates. |
| `id` | Path validation rejects `.` and `..` as path segments. |
| `runs` query parameter `limit` | Use a positive integer. The default is `50`. |

#### Fields and types

JSON keys use `snake_case`. Timestamps are Unix milliseconds. Use `CreateScheduleRequest` to create a task and `UpdateScheduleRequest` to patch it. Omit unchanged fields on update. Use the corresponding clear flag to remove a room binding or default directory.

| Field | Type | Create | Update | `ScheduledTask` | Meaning |
| --- | --- | --- | --- | --- | --- |
| `name` | `string` | Required | Optional | Present | Task name |
| `enabled` | `boolean` | Optional | Optional | Present | Whether to enable scheduling, default `true` |
| `trigger` | `ScheduleTrigger` | Required | Optional | Present | Trigger kind and timing |
| `prompt` | `string` | Required | Optional | Present | Room message text |
| `targets` | `TargetRoute[]` | Required | Optional | Present | One route per selected session or peer |
| `room_mode` | `ScheduleRoomMode` | Optional | Optional | Present | Room policy, default `reuse_bound_room` |
| `room_id` | `string` | Optional or `null` | Optional | Optional or `null` | Bound room ID |
| `default_cwd` | `string` | Optional or `null` | Optional | Optional or `null` | Default working directory for new sessions |
| `clear_room_id` | `boolean` | — | Optional | — | Set to `true` to clear the room binding |
| `clear_default_cwd` | `boolean` | — | Optional | — | Set to `true` to clear the default directory |

`ScheduledTask` also includes these identity, scheduling and history fields.

| Field | Type | Presence | Meaning |
| --- | --- | --- | --- |
| `id` | `string` | Present | Task identifier `sched-<uuid>` |
| `next_run_at` | `number` | Optional or `null` | Next scheduled time |
| `last_run_at` | `number` | Optional or `null` | Most recent run time |
| `last_run_status` | `ScheduleRunStatus` | Optional or `null` | Most recent dispatch result |
| `last_room_id` | `string` | Optional or `null` | Room used by the latest run |
| `last_message_id` | `string` | Optional or `null` | Room message from the latest run |
| `last_error` | `string` | Optional or `null` | Latest error details |
| `run_count` | `number` | Present | Run count |
| `created_at` | `number` | Present | Creation time |
| `updated_at` | `number` | Present | Last update time |

Each `ScheduleRunRecord` describes one trigger. Follow `schedule_id` to the task, or use `room_id` and `message_id` to find the original conversation.

| Field | Type | Presence | Meaning |
| --- | --- | --- | --- |
| `id` | `string` | Present | Run identifier `srun-<uuid>` |
| `schedule_id` | `string` | Present | Parent `ScheduledTask.id` |
| `triggered_at` | `number` | Present | Trigger time |
| `manual` | `boolean` | Present | `true` for a manual run, `false` for a scheduled run |
| `status` | `ScheduleRunStatus` | Present | Dispatch result for this run |
| `room_id` | `string` | Optional or `null` | Room used for this run |
| `message_id` | `string` | Optional or `null` | Room message ID for this run |
| `target_count` | `number` | Present | Selected routes, including distinct sessions on one peer |
| `dispatched_count` | `number` | Present | Number of successful dispatches |
| `delivery_ids` | `string[]` | Present | Delivery IDs for the run |
| `error` | `string` | Optional or `null` | Error details for this run |

#### Request and response examples

These requests follow one task in `+08:00`. The error text is illustrative. Start with `GET /api/v1/schedules` to list tasks. An empty Hub returns an empty list.

```json
{"schedules": []}
```

**Create a task.** Send this body to `POST /api/v1/schedules` to bind an existing room. Omit `enabled` and `room_mode` to use the defaults.

```json
{
  "name": "build-check",
  "trigger": {"kind": "cron", "expr": "0 9 * * 1-5", "timezone": "+08:00"},
  "prompt": "Summarize build failures.",
  "targets": [
    {
      "peer_id": "chatgpt",
      "session_strategy": {"kind": "existing", "session_id": "<session_a>"}
    },
    {
      "peer_id": "chatgpt",
      "session_strategy": {"kind": "existing", "session_id": "<session_b>", "fallback_to_new": false}
    },
    {
      "peer_id": "kimi",
      "session_strategy": {"kind": "new", "title": "Build check"}
    }
  ],
  "room_id": "room-<old>",
  "default_cwd": "/projects/app"
}
```

Creation returns a `ScheduledTask` directly. This example was created at 08:00 on Monday, February 28, 2028. Its first scheduled run is at 09:00 that day.

```json
{
  "id": "sched-<uuid>", "name": "build-check", "enabled": true,
  "trigger": {"kind": "cron", "expr": "0 9 * * 1-5", "timezone": "+08:00"},
  "prompt": "Summarize build failures.",
  "targets": [
    {"peer_id": "chatgpt", "session_strategy": {"kind": "existing", "session_id": "<session_a>"}},
    {"peer_id": "chatgpt", "session_strategy": {"kind": "existing", "session_id": "<session_b>", "fallback_to_new": false}},
    {"peer_id": "kimi", "session_strategy": {"kind": "new", "title": "Build check"}}
  ],
  "room_mode": "reuse_bound_room", "room_id": "room-<old>", "default_cwd": "/projects/app",
  "next_run_at": 1835312400000, "last_run_at": null, "last_run_status": null,
  "last_room_id": null, "last_message_id": null,
  "last_error": null, "run_count": 0,
  "created_at": 1835308800000, "updated_at": 1835308800000
}
```

**Inspect the task.** `GET /api/v1/schedules/{id}` returns the task and recent runs. No runs have occurred yet.

```json
{
  "schedule": {
    "id": "sched-<uuid>", "name": "build-check", "enabled": true,
    "trigger": {"kind": "cron", "expr": "0 9 * * 1-5", "timezone": "+08:00"},
    "prompt": "Summarize build failures.",
    "targets": [
      {"peer_id": "chatgpt", "session_strategy": {"kind": "existing", "session_id": "<session_a>"}},
      {"peer_id": "chatgpt", "session_strategy": {"kind": "existing", "session_id": "<session_b>", "fallback_to_new": false}},
      {"peer_id": "kimi", "session_strategy": {"kind": "new", "title": "Build check"}}
    ],
    "room_mode": "reuse_bound_room", "room_id": "room-<old>", "default_cwd": "/projects/app",
    "next_run_at": 1835312400000, "last_run_at": null, "last_run_status": null,
    "last_room_id": null, "last_message_id": null,
    "last_error": null, "run_count": 0,
    "created_at": 1835308800000, "updated_at": 1835308800000
  },
  "recent_runs": []
}
```

**Clear the binding.** At 08:05, send this body to `PATCH /api/v1/schedules/{id}` to keep `default_cwd` while clearing the binding. To clear the directory setting as well, send `{"clear_room_id": true, "clear_default_cwd": true}`.

```json
{"clear_room_id": true}
```

The update returns the task directly. Its `room_id` is now `null`.

```json
{
  "id": "sched-<uuid>", "name": "build-check", "enabled": true,
  "trigger": {"kind": "cron", "expr": "0 9 * * 1-5", "timezone": "+08:00"},
  "prompt": "Summarize build failures.",
  "targets": [
    {"peer_id": "chatgpt", "session_strategy": {"kind": "existing", "session_id": "<session_a>"}},
    {"peer_id": "chatgpt", "session_strategy": {"kind": "existing", "session_id": "<session_b>", "fallback_to_new": false}},
    {"peer_id": "kimi", "session_strategy": {"kind": "new", "title": "Build check"}}
  ],
  "room_mode": "reuse_bound_room", "room_id": null, "default_cwd": "/projects/app",
  "next_run_at": 1835312400000, "last_run_at": null, "last_run_status": null,
  "last_room_id": null, "last_message_id": null,
  "last_error": null, "run_count": 0,
  "created_at": 1835308800000, "updated_at": 1835309100000
}
```

**Run now.** At 08:10, call `POST /api/v1/schedules/{id}/run` without a request body. The response includes the updated task and this run. The Hub created and bound a new room. The second ChatGPT session was unavailable. Dispatch to the other two targets succeeded, giving a `partial` result.

```json
{
  "schedule": {
    "id": "sched-<uuid>", "name": "build-check", "enabled": true,
    "trigger": {"kind": "cron", "expr": "0 9 * * 1-5", "timezone": "+08:00"},
    "prompt": "Summarize build failures.",
    "targets": [
      {"peer_id": "chatgpt", "session_strategy": {"kind": "existing", "session_id": "<session_a>"}},
      {"peer_id": "chatgpt", "session_strategy": {"kind": "existing", "session_id": "<session_b>", "fallback_to_new": false}},
      {"peer_id": "kimi", "session_strategy": {"kind": "new", "title": "Build check"}}
    ],
    "room_mode": "reuse_bound_room", "room_id": "room-<new>", "default_cwd": "/projects/app",
    "next_run_at": 1835312400000, "last_run_at": 1835309400000, "last_run_status": "partial",
    "last_room_id": "room-<new>", "last_message_id": "msg-<id>",
    "last_error": "Session <session_b> unavailable", "run_count": 1,
    "created_at": 1835308800000, "updated_at": 1835309400000
  },
  "run": {
    "id": "srun-<uuid>", "schedule_id": "sched-<uuid>",
    "triggered_at": 1835309400000, "manual": true, "status": "partial",
    "room_id": "room-<new>", "message_id": "msg-<id>",
    "target_count": 3, "dispatched_count": 2,
    "delivery_ids": ["<delivery_a>", "<delivery_b>"],
    "error": "Session <session_b> unavailable"
  }
}
```

**Check history.** `GET /api/v1/schedules/{id}/runs?limit=50` requests the 50 most recent records. Here the only run was manual.

```json
{
  "runs": [
    {
      "id": "srun-<uuid>", "schedule_id": "sched-<uuid>",
      "triggered_at": 1835309400000, "manual": true, "status": "partial",
      "room_id": "room-<new>", "message_id": "msg-<id>",
      "target_count": 3, "dispatched_count": 2,
      "delivery_ids": ["<delivery_a>", "<delivery_b>"],
      "error": "Session <session_b> unavailable"
    }
  ]
}
```

**Delete the task.** `DELETE /api/v1/schedules/{id}` also removes the run records. To retain them, use `PATCH` to set `enabled` to `false`. A successful deletion returns the following response.

```json
{"deleted": true, "id": "sched-<uuid>"}
```

### Receive WebSocket events

On `/ws/ui`, the `WsUiEvent` field `type` identifies the event and `payload` holds the data. The four messages below are independent examples.

| Event | Payload | Client handling |
| --- | --- | --- |
| `snapshot` | `snapshot.schedules` is the optional `ScheduledTask[]` at `payload.schedules` | Load the list when present. Older versions can omit the field. Its absence does not signal deletion. |
| `schedule_updated` | `ScheduledTask` | Insert or replace the task by `id`. |
| `schedule_run_recorded` | `ScheduleRunRecord` | Find the task by `schedule_id` and merge the record by run `id`. |
| `schedule_deleted` | `{"id": "sched-<uuid>"}` | Remove the task and its cached runs by `id`. |

```json
{
  "type": "snapshot",
  "payload": {"paused": false, "peers": [], "sessions": [], "rooms": [], "deliveries": [], "schedules": []}
}
```

```json
{
  "type": "schedule_updated",
  "payload": {
    "id": "sched-<uuid>", "name": "build-check", "enabled": true,
    "trigger": {"kind": "cron", "expr": "0 9 * * 1-5", "timezone": "+08:00"},
    "prompt": "Summarize build failures.",
    "targets": [
      {"peer_id": "chatgpt", "session_strategy": {"kind": "existing", "session_id": "<session_a>"}},
      {"peer_id": "chatgpt", "session_strategy": {"kind": "existing", "session_id": "<session_b>", "fallback_to_new": false}},
      {"peer_id": "kimi", "session_strategy": {"kind": "new", "title": "Build check"}}
    ],
    "room_mode": "reuse_bound_room", "room_id": "room-<new>", "default_cwd": "/projects/app",
    "next_run_at": 1835312400000, "last_run_at": 1835309400000, "last_run_status": "partial",
    "last_room_id": "room-<new>", "last_message_id": "msg-<id>",
    "last_error": "Session <session_b> unavailable", "run_count": 1,
    "created_at": 1835308800000, "updated_at": 1835309400000
  }
}
```

```json
{
  "type": "schedule_run_recorded",
  "payload": {
    "id": "srun-<uuid>", "schedule_id": "sched-<uuid>",
    "triggered_at": 1835309400000, "manual": true, "status": "partial",
    "room_id": "room-<new>", "message_id": "msg-<id>",
    "target_count": 3, "dispatched_count": 2,
    "delivery_ids": ["<delivery_a>", "<delivery_b>"],
    "error": "Session <session_b> unavailable"
  }
}
```

```json
{"type": "schedule_deleted", "payload": {"id": "sched-<uuid>"}}
```

### Troubleshooting and usage tips

- **No message at the expected time.** Check `enabled`, `next_run_at` and `last_run_status`. For `skipped_paused`, inspect `global_paused`. Reschedule any `once` task skipped during the pause because it has disabled itself.
- **Only one message after the machine woke up.** The Hub can exit its own deep sleep. It cannot run during OS suspension or guarantee that the machine wakes up. Keep the Hub running and the host awake at the scheduled time. Catch-up rules apply on resume.
- **The time is off by hours.** Check `local` against the Hub machine's time zone. For teams across zones, consider an explicit `UTC` or fixed offset. Verify that `run_at_ms` uses milliseconds and `every_secs` uses seconds.
- **Some targets are missing.** Check `session_id` with `flock_list_sessions`, then verify peer permissions, project paths and `fallback_to_new`. A rerun sends to all selected targets again. Peers that succeeded may receive duplicates.
- **A command or event is unavailable.** Check the installed CLI and Hub versions, `flock schedule --help` and the MCP tool list. For rejected writes, verify admin authentication. Share only redacted errors when troubleshooting.
