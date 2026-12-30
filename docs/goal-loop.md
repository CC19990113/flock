# Goal DAG 多轮任务

当一个任务需要多次交接时，在桌面端创建任务时勾选「启用多轮执行」，或在 `flock_goal` 的 `create` 请求中给任务添加 `loop`。未启用的节点沿用原来的 DAG 调度。每个 Loop 始终占一个节点，下游只有在该节点完成后才能启动。

## 示例

以下示例在同一个工作区轮换开发和复核角色。将路径和验收命令替换为项目实际使用的值。由 Peer 提交的 Loop 均需人类审批，包括没有验收命令的任务。审批前核对路径、命令、轮转顺序和预算。选择跳过验收会删除命令，后续可由工作器直接上报完成。

```json
{
  "operation": "create",
  "title": "修复并复核导入功能",
  "description": "导入空文件时应给出可读提示",
  "workspace_path": "/projects/importer",
  "tasks": [
    {
      "key": "import",
      "assignee_peer": "codex",
      "instruction": "补充空文件测试并修复实现，保留现有接口。",
      "verify_cmd": "cargo test --offline import_empty_file",
      "loop": {
        "enabled": true,
        "max_rounds": 6,
        "max_duration_secs": 1800,
        "fresh_session": true,
        "max_handoff_chars": 4000,
        "max_stagnant_rounds": 2,
        "stop_file": ".stop-import",
        "rotation": [
          { "peer": "codex", "role": "实现和测试" },
          { "peer": "claude", "role": "复核边界情况并验收" }
        ]
      }
    }
  ]
}
```

| 字段 | 默认值 | 限制与含义 |
| --- | --- | --- |
| enabled | false | 显式开启 |
| max_rounds | 20 | 1–256，按完成的交接或验收计数 |
| max_duration_secs | 7200 | 1–86400，从首次派发开始计算，暂停和等待输入期间也计时 |
| fresh_session | true | 默认每轮新建会话。关闭后可复用同一工作器已绑定的本地会话 |
| max_handoff_chars | 16384 | 1–65536，按 Unicode 字符计数 |
| max_stagnant_rounds | 3 | 1–256，单角色按轮，多角色按完整轮转周期比较 |
| stop_file | 无 | 相对于发起端 canonical_workspace 的路径，不允许符号链接或向上跳转。创建文件即可请求停止，内容不会进入提示词 |
| rotation | 空数组 | 最多 32 项，从首项开始，空数组沿用 assignee_peer。每项可指定 role 和目标工作器支持的 model。所有角色须与 assignee_peer 在同一台工作区主机上 |

也可以将示例保存为 JSON 文件并运行 `flock goal create --file goal.json`。CLI 根据子命令确定操作，文件中的 `operation` 可省略。

## 上报与验收

使用当轮派发消息中的完整 task_id，包括后缀。交接时说明已做的改动、剩余问题和下一步。上报成功后立即结束当前轮，停止编辑文件。回执中的 running 表示仍在等待工作器退出或验收。

```sh
flock goal report "$TASK_ID" --status continue --handoff "已写回归测试，请检查空行处理" --summary "复现问题"
flock goal report "$TASK_ID" --status done --summary "修复并补齐测试"
```

上面两条命令分别对应两种选择，每轮只上报一次。MCP 和 DSH 使用 `flock_goal(operation="report", task_id=..., status="continue", handoff=...)`。提出问题时使用 `needs_input` 和 `question`，收到答复后仍属同一轮。租约过期和派发故障不计入业务轮次。

- 交接时保留工作区锁，等待 CLI 退出或 GUI 回合结束且稳定空闲。上报约 10 秒后可请求取消，约 15 秒仍无法确认退出时转人工复核。取消请求成功本身不会启动下一轮。若清理时仍无法确认停机，沿用 DAG 的 60 秒宽限期并记录未确认解锁事件，重试前请先确认旧工作器已经停止。
- 上报 done 后，有命令则由 Hub 独立验收。正常非零退出会携带真实输出尾部进入下一轮。通过记为 verified_done，无命令记为 reported_done。未上报时不执行验收。
- Git 指纹覆盖索引中的文件版本、已暂存和未暂存差异及未跟踪文件内容，过滤构建目录和停止文件。未跟踪文件最多 128 个、单个 1 MiB、合计 4 MiB，采样限时 3 秒。没有 Git 时仅比较验收退出码和规范化错误输出。采样不完整会清空比较窗口。
- 达到时长或轮数上限、检测到停滞或反复回退、发现停止文件时进入 needs_review。查看桌面端记录或运行 `flock goal get "$GOAL_ID"` 核对停止原因。
- 移除停止文件后，人类可用桌面端重试或 `flock goal retry "$GOAL_ID" "$TASK_ID" --text "先核对输入数据"` 补充指令。控制任务时使用节点原始 ID。每次人工重试追加一份原始轮数和时长预算，清空停滞及振荡窗口，保留累计轮数和审计。普通重试不追加预算。

## 远端节点

两端均需使用支持 Loop 的 Hub。未使用投影时只在工作节点运行验收命令，需该节点允许远程验收。使用投影时，发起端工作区必须与投影源一致，并开启投影自动应用。发起端拉取候选变更、检查冲突、应用修改并等待工作节点确认版本提升和释放写锁，随后在源工作区执行验收。冲突或缺少确认会停止自动续轮。两种模式都由发起端判断是否继续，停止文件只在发起端检查。

远端退出后，发起端以 `awaiting_worker` 等待工作节点的结果。投影回执持久化后进入 `verifying`，同步和验收独立于回调执行。投影写锁等待匹配的版本和持锁任务确认，等待期最多 180 秒。若源端已应用变更但未收到确认，先核对两端的版本和工作区。遇到冲突或任务基线已失效时会拒绝重试。确认两端重新同步后，使用一致的基线重新创建任务。

Hub 重启后不会重新派发仍处于 running 的尝试，缺少后续回执时由租约或停机检查转入人工复核。使用 `flock_goal(operation="get", goal_id=..., compact=true)` 可查看轮数、阶段、截止时间和停止原因。完整交接记录可在非精简视图中查看。
