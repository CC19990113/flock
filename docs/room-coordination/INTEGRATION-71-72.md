# 房间协作整合验收台账

**2027-01-02，按任务书第 8 节判定为集成验收通过。** 分支 `integrate/rooms-71-72`，实测代码 `fa406512ccba49a7bed3dcd692ea1e1e7d0bced2`。T01–T22 全部通过，联合检查 17 步均退出 0。扩展套件仍有 Windows 基线失败，逐项比对未发现新增。验收后的文档提交只更新本台账和脱敏证据。

- [同版本联合验收](#同版本联合验收)列出逐项结果、命令和修复提交。[场景清单](../../scripts/room_scenarios.json)列出必须命中的全部测试。[实测结果](evidence/results.json)保留运行参数、每步计数、跳过与失败明细、对应日志的 SHA-256。
- [演示与五个问题](#演示与五个问题)对应同一次 T22 的[执行序列](evidence/trace.json)。[复现与回退](#复现与回退)说明测试端、实机边界和恢复方式。
- 两份输入均为本分支祖先。交付为本地工作树及提交，未推送、合并目标分支、发布或修改用户的原生 AI 配置。建议只审查并合入本集成分支一次，避免重复引入原 PR。

## 冻结输入和覆盖范围

2027-01-01（UTC）在 `CC19990113/flock` 以远端引用和 PR 元数据交叉核对。#71、#72 均为 OPEN，提交与任务书一致。源工作区为有本地修改的旧 master，整合使用独立工作树，未带入原工作区的未提交改动。仅使用本地测试库和模拟身份。

| 来源 | SHA | 处理 |
| --- | --- | --- |
| 共同祖先 | `25d8101753b59eb118d1819ec94f83582d5569d7` | 兼容与冲突基准 |
| 远端 master | `f97516ef9906ec848cef44a4586498b8bfd6ee63` | 集成起点，已在 #71 历史中 |
| #71 | `e22198963cfb96d518f60fa1cd43a6a8a22649fe` | 合并提交 `99ec9cb62e7623490f912854cd55c8edcc3eb876` |
| #72 | `878abadb628963966653555475477551d8a4f4a6` | 合并提交 `acf46ff499bdf53ffdba934bb3143bd6dd8b2cb0` |

两份 PR 的文件清单分别为 61 和 66 项，交集 22 项，13 个文件出现文本冲突，均已按行为处理。双父合并保留两个快照，`git diff --check f97516e..acf46ff` 和未合并索引检查通过。以各自与 master 的 merge-base 为准，不能直接将 #71 与更早的共同祖先比较来统计 PR 文件数。

- Desktop 交集为 `src/api.ts`、`app/controller.ts`、`features/rooms/ConnectedRoomsWorkspace.tsx`、`timeline/v2/{MessageV2,RoomFlowBoard,TimelineV2}.tsx`、`timeline/v2/labels.ts` 与 `types.ts`。合并只读与预览、当前频道、分组草稿、停止及版本化历史。
- Rust 交集为 DSH 的 `runtime.rs`、Core 的 `lib.rs`、Hub 的 `{federation,goal,inbox,lib,mcp,queue,routes,state}.rs` 和 `tests/room_messaging_hardening_tests.rs`、Store 的 `{federation,goals,lib}.rs`。统一发布事务、领取判定、回程证据和身份映射。
- #71 单侧含 Human 操作、CAS、Pull 恢复、CLI 发现、接力限制、请求停止、Goal 回执和相关回归。#72 单侧含频道与轮次类型、Store 与协议、摘要、联邦初始历史、成员边界及桌面控件和相关回归。

## 审查代码的入口

| 关注点 | 实现与可核查的语义 |
| --- | --- |
| 空间和身份 | [房间策略](../../crates/flock-hub/src/room_policy.rs) 的 `resolve_human_targets`、`resolve_human_channel` 解析规范成员和收件人。[发布事务](../../crates/flock-store/src/room_channels.rs) 的 `publish_room_request_with_updates` 将首次分配、请求、消息、幂等操作和各目标投递一起提交。 |
| 轮次与引用 | [RoomRequest](../../crates/flock-store/src/room_requests.rs) 以首条消息 ID 为 `request_id`。每个目标的 `turn_id` 对应投递 ID，`attempts` 区别重试。多目标首问没有唯一执行 ID。`root_request_id`、`parent_turn_id`、`source_message_id` 与 `return_*` 分别表达根、父执行、移交来源和回程。 |
| 投递与领取 | [调度](../../crates/flock-hub/src/queue.rs) 在 `run_queue_tick` 申请执行权。[投递状态](../../crates/flock-store/src/room_delivery.rs) 保存目录、匹配真实会话并区分暂停原因。[收件箱](../../crates/flock-hub/src/inbox.rs) 将浏览、`acknowledge` 与 `formatted` 分开，按本次领取结果投影行动提示。 |
| 最终交付 | [回程](../../crates/flock-store/src/room_returns.rs) 核实执行与内容。[补发](../../crates/flock-store/src/room_outbox.rs) 仅恢复未发布的结果。[请求状态](../../crates/flock-store/src/room_outcomes.rs) 按当前尝试和接收证据计算，`outcome_rev` 对同一根请求递增。 |
| 讨论和摘要 | [轮次](../../crates/flock-store/src/room_rounds.rs) 的 `claim_room_round` 处理相向调用，`check_summary_publish_permission` 校验协调权。[摘要](../../crates/flock-store/src/room_summary.rs) 的 `write_room_summary_guarded` 保护版本，独立维护来源和修订号。 |
| 任务与远端 | [Goal](../../crates/flock-hub/src/goal.rs) 的 `create_room_goal_for_request` 将正式任务关联到请求，`check_callback_source` 验证回调。[联邦](../../crates/flock-hub/src/federation_room_sync.rs) 的 `require_main`、`translate_delta` 约束传输能力与原消息映射。 |
| 桌面 | [ConnectedRoomsWorkspace](../../apps/flock-desktop/src/features/rooms/ConnectedRoomsWorkspace.tsx) 进入 [TimelineV2](../../apps/flock-desktop/src/features/rooms/timeline/v2/TimelineV2.tsx)，[controller](../../apps/flock-desktop/src/app/controller.ts) 处理历史、实时数据和当前操作。[桌面演示](../../apps/flock-desktop/tests/ui/02/roomChannels.test.tsx) 的 T22A/B/C 使用真实 Hub。 |

## 对应关系与初始缺口

复核了《后续目标》第 11、12 节及 `CONTRACT.md`、`TEST-MATRIX.md`。本表记录接手时的测试入口和缺口。末列 16 个审查编号均按 T 编号关联下方实测和场景清单，作者报告与静态风险均未直接计为通过。

| 对应场景 | 风险和用户流程 | 上游测试入口与需补断言 | 审查编号 |
| --- | --- | --- | --- |
| T01 | RC-13 | room_channels_tests 迁移与 AB/BA，增加发布失败不分配频道 | |
| T02 | RC-08 S01 S02 | room_joint_api 与 HumanComposer，验证绑定变化和重试 | #71 P2-03 |
| T03 | RC-02 RC-03 S06 | rc03_only_s2_claims_in_either_listener_order，补匿名、跨 Store | #72 P1-03 |
| T04 | RC-01 S05 | rc01_existing_session_serializes_rooms_and_returns_each_reply 与 independent_channel_debounce_does_not_extend_a_ready_sibling，补同频道独立请求 | |
| T05 | RC-02 RC-04 RC-06 RC-15 S05 S06 | rc02_explicit_new_with_parent_keeps_new_workspace、rc04_new_cli_session_routes_before_exit_without_ui、rc06_http_rejects_foreign_parent_before_routing | #72 P2-05 |
| T06 | RC-13 S02 | rc13_second_insert_failure_must_leave_no_publication_or_work、rc13_dispatch_failure_keeps_both_committed_target_results，补频道与操作原子性 | |
| T07 | RC-11 S08 | rc11_restart_before_take_restores_one_pending_item，补 201 条及再次重启 | #72 P1-02 |
| T08 | RC-11 RC-12 S08 | rc12_pause_before_pull_drain_defers_take，补双重暂停及重启 | #71 P1-03 |
| T09 | RC-12 S07 S08 | rc12_debounce_control_wins_against_old_snapshot，补启动、终态和停止顺序 | #71 P1-04 |
| T10 | RC-05 RC-09 S03 | rc05_intermediate_question_does_not_replace_native_final_for_human、rc09_same_ack_for_two_requests_survives_but_replay_has_no_effect，补反序回调 | #71 P1-02，#72 P1-01 |
| T11 | RC-05 RC-10 | rc10_completion_after_registration_wakes_waiter，补 DSH 跨频道逆序完成 | #72 P1-04 |
| T12 | RC-07 RC-08 RC-15 | rc07_observers_can_identify_actor_and_return_peer_without_claiming、rc08_http_unowned_session_must_not_become_human，补跨房间及超千条 | #71 P2-01，#71 P2-02 |
| T13 | RC-12 S07 | s07_late_reply_cannot_restart_r1_but_r2_can_quote_it，补实时与历史上的桌面控件 | #71 P1-01 |
| T14 | RC-14 S09 | roomChannels.test.tsx，补草稿转正式和迟到 ACK | #72 P2-02 |
| T15 | RC-14 S09 | s09_same_millisecond_pages_follow_insertion_order_and_reject_foreign_anchors，补频道先过滤和来源定位 | #72 P2-01 |
| T16 | RC-09 S04 | s04_default_off_then_deduplicate_tool_and_body_per_target，补跨频道和下一请求 | |
| T17 | RC-01 RC-05 RC-06 S03 S04 | simultaneous_opposite_claims_converge_and_only_one_close_wins，补实际求助与回程 | #72 P2-03 |
| T18 | S03 | room_summary_api_tests 与 room_summary_tests，补自动推断轮次权限 | #72 P2-04 |
| T19 | S10 | room_coord_goal_s10_tests 和 goal_dag_hardening_tests，补房间真实创建入口 | |
| T20 | S10 | federation_room_sync_tests 与 federation_message_consistency_tests，补双 Hub 故障演示 | |
| T21 | S10 | missing_channel_and_boundary_capabilities_fail_closed_before_queueing，补预览对照 | |
| T22 | RC-15 S01 | 增加真实 HTTP、WS、MCP、桌面组件、适配器和双 Hub 串联 | |

## 开发过程及快照反例

测试命令中的 Rust 前缀为 `cargo test --offline --locked`。Windows 使用 Rust 1.100.1、Node 26.14、pnpm 10.30.3，TEMP 与 TMP 指向独立构建目录，并行构建数 4，关闭 test/dev 调试符号和增量编译。编译器初始化报错 0xc0000142 后改为在沙箱外离线构建。

| 任务或场景 | 输入 SHA / 集成 SHA | 实际测试名与命令 | 结果及数量 | 关键断言或失败摘要 | 修复提交 | 下一步 |
| --- | --- | --- | --- | --- | --- | --- |
| T03 反例 | 878abad | `-p flock-hub --test room_joint_inbox_identity`，t03_bound_reply_has_exactly_one_receipt_even_with_anonymous_and_old_windows | 1 失败 | 匿名读取令 C2 的记录变为 Delivered 并写入时间，预期保持 Queued | acf46ff | 同用例对照 |
| T07 反例 | 878abad | `-p flock-hub --test room_joint_inbox_restart`，t07_201_unread_in_order_across_restarts_without_replaying_taken_items | 1 失败 | 离线 201 条后重开 SQLite，提前送达数及两页数量为 (201,0,0)，预期 (0,200,1) | acf46ff | 同用例对照 |
| M1 抽测 | 双快照合并工作树 | `-p flock-core --lib room_context` | 7 通过 | 仅 Core 语义 | 开发中 | 联合复测 |
| M1 抽测 | 双快照合并工作树 | `-p flock-store --test room_channels_tests --test room_summary_tests --test store_tests` | 12+12+13 通过 | 仅 Store | 开发中 | 联合复测 |
| T05、T10 反例 | 878abad | `-p flock-hub --test room_joint_return` 最早 7 项 | 1 通过，6 失败 | 显式 New 被亲和性覆盖，进度、提问和无引用发言影响原生结论及 13 token 用量，显式与原生回调双向不幂等 | acf46ff | 含重启补发共 8 项复测 |
| T08、T12 反例 | e221989 | `-p flock-hub --test room_joint_inbox_api` 最早 3 项 | 3 失败 | 重叠暂停后 Pull 丢失，第二个房间与千条以外的消息缺 targets | acf46ff | 复验恢复和方向 |
| M1 升级 | f97516e、e221989、878abad | `python scripts/test_room_store_upgrades.py` | 6/6 重开 | 三个历史版本实际建库，分别保留 5/4、7/7、6/5 条消息/投递。保留 #71 未读、暂停、停止与操作键，#72 子频道、关闭轮次、摘要修订 2，外键及完整性无误 | acf46ff | 联合复测 |
| T04 T08 T09 | 合并开发版 | `-p flock-hub --test room_joint_scheduling`，分别使用 1、3、6 个测试线程 | 每次 6/6 | 同毫秒请求独立，跨目录相同会话串行，双重暂停，外部 502 不盲重放 | acf46ff | 联合复测 |
| T05 T10 | 合并开发版 | `-p flock-hub --test room_joint_return --test room_channels_hub_tests` | 分别 8/8、24/24 | 回程匹配，历史裸消息不吞结果，写入失败后只补发 | acf46ff | 复核 GUI 和新会话 |
| T16 | 合并开发版 | `-p flock-hub --test room_context_dispatch_tests --test room_coord_handoff_e2e_tests`、Store room_context_tests 和默认关闭单测 | 2+9+4+1 通过 | 本地失败不推进，WS 正确接收后推进，旧记录零唤醒 | acf46ff | 联合复测 |
| T17 T18 | 合并开发版 | Store room_round_publication_tests、room_summary_tests、room_requests_tests、room_rounds_tests 与 Hub room_summary_api_tests | 6+12+9+10+8 通过 | 并发同主题求助归并，MCP 和 HTTP 均检查协调者及实际来源 | acf46ff | 联合复测 |
| T19 | 合并开发版 | Goal DAG、loop、goal_tests、room_coord_goal_fed_repro、room_coord_goal_s10_tests、room_joint_goal 与相关库单测和联邦 Goal | 131 通过，1 失败 | 本机 Git 子进程需在可用的临时目录启动。Iroh 直连地址绑定失败单独处理 | acf46ff | 复测联邦 |
| T13–T15 | acf46ff 加后续 UI 改动 | Desktop tsc、Vitest 全套与 build，定向 17 文件复跑 | 全套 123 文件 1658 通过，9 项条件跳过，定向 249 通过 | 大包警告，跳过的 SessionGraph DOM 测试不计为通过 | 354734e | 联合复测 |
| T22 | acf46ff 加开发中补丁 | 启用 FLOCK_TEST_DESKTOP 的 room_joint_demo | Rust 1/1，桌面三阶段各 1/1 | 本地 46 项事件，双 Hub 9 项事件，Claude R/S 各 5/1 次，C2 两次，C1、Pi、本地 DSH 零启动 | acf46ff、6575da1 | 最终版本重新导出 |

## 关键实现与兼容断言

- 旧记录无频道按 main 读取。房间消息 ID 用于精确投影与引用，业务请求及根、执行和父执行归属来自 Hub/Store 持久化数据。Human 引用默认新请求，显式补充才沿用原请求。跨频道移交使用父执行、回程及摘要来源，直接引用只能在本频道。
- 发布事务提交后才允许通知。Pull 持久化与暂停原因分开，旧断言中入队就 Delivered 改为入队仍待领取、精确会话成功领取一次后再证明已接收。预留未启动才可恢复，已启动且无结果的历史只标待确认。
- 旧合批用例按独立请求逐个验证输入、频道、模型及回程，并保留同一真实会话最大并发为一。显式答复和回退合并需同一执行、同一目的、同一内容，裸历史不能抢占用量。默认关闭正文接力时仅向明确目标交付，嵌套回程逐层回到实际问题。
- 有效来源的轮次继承主题，首次未指定主题取 `review`。有多个候选轮次时需给来源或明确轮次及版本。上下文片段及安全提示预算 16 KiB，传输元数据另计。必需内容超限保留直接问题、提示省略且不推进接收游标。

- 逐文件复核两个 PR 变更文件中的 Rust 测试、宏生成用例和前端字面标题，再按包、目标与实际通过的名字匹配。#71 的 35 个测试文件有 334 个字面名称及 8 个 `rc15_*` 宏用例，共 342 个，341 个保留原名、1 个改名。Windows 实测命中 328 个原名和 1 个改名。#72 的 30 个测试文件有 397 个名称，395 个保留原名、2 个改名。实测命中 389 个原名和 2 个改名。两边有重叠，不能相加。#71 另有 13 个 Unix 条件测试（Codex 6、Grok 1、MCP 6），#72 另有相同的 MCP 6 个。它们保留在源码中，未计入通过。可按 `results.json` 的 `old_tests` 和 `renamed` 核查。
- #71 的 `only labels request stages backed by explicit request and turn identity` 改为 `only labels request stages backed by explicit request identity`。保留旧消息不伪造身份的断言。多目标请求可以有多个执行，允许在没有唯一 turn 时展示 Hub 已确认的请求状态。
- #72 的 `pull_only_reply_is_readable_once_even_though_enqueue_already_marked_it_delivered` 改为 `pull_only_reply_is_claimed_once_by_the_qualified_room_or_peer_reader`。同一条 Pull 回复在入队、旁听和重启时仍未签收，目标房间或 Peer 的合格读者仅能签收一次。本次签收响应保留行动方向，签收后的历史只报告当前状态。
- #72 的 `registered_ab_waiter_never_absorbs_or_acks_main_or_ac` 改为 `registered_ab_waiter_never_absorbs_or_acks_main_or_bc`。原 AC 频道收件人 beta 不在参与集合内，先断言拒绝且无落库，再用合法的 BC 频道验证 AB 等待者不会吞掉主频道或兄弟频道的回复。
- 对不可映射目录，旧测试允许把显式 New 的 cwd 清空，现要求明确报错且无发布。保留 Git remote 已匹配的 Windows 与 Unix 对照。用实际临时目录验证本地 CLI 与模型选择。测试中的老路径和占位会话不再作为本地可执行凭据。旧版无目录 New 仍可对合法父消息走回复亲和性。

## 合并后追加回归

开发期间的重跑可能包含同一工作树中的并行改动。以下数字用于说明修复过程，表内“下一步”表示当时的计划。最终验收单独按冻结版本计数。

| 任务或场景 | 输入 SHA / 集成 SHA | 实际测试名与命令 | 结果及数量 | 关键断言或失败摘要 | 修复提交 | 下一步 |
| --- | --- | --- | --- | --- | --- | --- |
| T20 T21 | acf46ff 后开发版 | `-p flock-hub --test room_joint_federation`、联邦回归与 Core/Store 单测 | 137 + 23 通过 | 主频道进度独立为 peer_progress，提早回程、精确映射、回执和重放在事务中提交。断线停止为 unconfirmed | 6575da1 | 双 Hub 同版实测 |
| T02 T13–15 | acf46ff 后开发版 | Desktop API、频道与组件定向 Vitest 和 tsc | 14 文件 201 通过 | 拒绝占位会话，校验目标与回执。旧 WS 缺附件可读，同 ID 类型与用量可升级且不二次计未读 | 354734e | 生产构建与全套 |
| T05 T10 T12 | 354734e 前后开发版 | `-p flock-hub --test room_joint_return --test room_channels_hub_tests` 等定向重跑 | 修前分别 8/9、14/15，通过复测 25 项 | 后到实际会话导致重复，原生和工具异文未降级。按当前尝试与真实会话双向判定，两种顺序都保留更强终答及实际用量 | 6dea29e | 同版复跑 |
| M1 M3 | 6dea29e 后开发版 | `-p flock-hub --test hub_tests` 及 bundled-adapters，room_coord_e2e_scenarios_tests、schedule_tests | 35 + 56 + 6 + 16 通过 | 使用实际注册的房间成员与会话。适配 Cargo compiler-artifact 输出路径，仍执行 sidecar | 74a39fa | 复核工作树和同步基线 |
| T18 | 74a39fa 后开发版 | `-p flock-store --test room_round_publication_tests --test room_summary_tests --test room_requests_tests` | 28 通过 | 先复现 PermissionDenied。旧轮次关闭或停止后，合法后继轮次的新协调者和版本可更新，旧写入继续拒绝 | 0d43115 | 同版复跑 |
| T19 | 0d43115 后开发版 | `-p flock-hub --test room_joint_goal` 与 DAG、联邦 Goal 等 | 新组修前 2/5，修后五组 61 通过，另两竞态各 5 次 | 审批进程按任务和尝试停止，双重暂停阻止 answer 唤醒，裸及带范围占位符只绑定一次 | f0e1268 | 同版复跑 |
| T16 T17 | f0e1268 后开发版 | `-p flock-hub --test room_coord_handoff_e2e_tests` 等六组 | 43 通过 | 先正文后工具曾写两条 Queued。按尝试、主题、发起会话、目标复用，支持部分重叠、重启、新尝试与独立话题 | ffb09a1 | 同版复跑 |
| T02 | ffb09a1 后开发版 | `-p flock-hub --lib queue::`、room_joint_api、room_request_lineage_http、room_joint_demo | 24 + 13 + 3 + 1 通过 | 在预览后阻塞写入，变更 workspace 曾未要求重新确认。发布事务内重验成员、绑定、权限、原生目录和传输 | 0f3baac | 同版复跑 |
| T05 T20 | 0f3baac 后开发版 | `-p flock-hub --test federation_room_sync_tests --test federation_message_consistency_tests --test room_joint_federation` 和 lib | 三组 23 + 8 + 1 通过，库 234 过、6 失败、1 忽略 | 未映射 New 目录曾返回 queued。现拒绝写入，同一 ID 修正后一次成功。库失败为 5 个 Iroh 更新与 1 个模块 sidecar 检测 | fee61cd | 复核同名基线 |
| T02 T05 T11 | fee61cd 后开发版 | `-p flock-hub --test room_joint_return --test reply_affinity_tests` 等十组、Store lib、`python scripts/test_room_integration.py --only worker demo` | 150 + 49 通过，独立插件与演示各 1 通过 | 启动前房间换目录曾错投，原目录删除时不得改投。推断目录不覆盖并发绑定。DSH 创建撞到另房活跃 SID 曾误注入，WS、内置、独立插件均需核验 | cc2b6df | 同版复跑 |
| T05 | 71ef6f1 开发对照 | `step5_fallback_does_not_hijack_unrelated_idle_session`、`t05_no_new_permission_does_not_authorize_an_unrelated_adapter_fallback` | 两例先失败，默认 7 组 166 过 | 禁止新建曾错选其他项目。保留原有同项目正例，旧的全局空闲回退改为无路由，适配器返回的会话也要验证目录 | b49bf54 | 同版复跑 |
| T10 T11 | 71ef6f1 开发对照 | `room_coord_adapter_repro`、`room_joint_return`、webhook、Desktop WS | 同 ID 出现两次，修后 Rust 22 和桌面 58 通过 | 用量更新须使用 `message_updated`，同一消息首次创建才发 webhook。桌面展开、未读数与同 ID 的合并不退化 | 94194da | 同版复跑 |
| T10 | 71ef6f1 开发对照 | `antigravity_stop_fallback_wakes_muse_poller_and_dedupes_flock_send`、`reply_affinity_tests` | 原断言 2 ≠ 1，内置两组 81 过 | 旧夹具直接写库，两条正文不同、无目标投递，按任务书第 4 节第 5 项 保留两条并核验父消息和会话。新增已签收、显式 final、两次同文 Stop，串行回调验证一次发布和一次 Human 回执 | addca2d | 同版复跑 |
| T19 T20 | 71ef6f1 开发对照 | `federation_tests` | 内置 3 失败，修后两模式各 34 过，恢复 Iroh 预置会话后再测内置 4 过 | 模拟器仅 Idle 未完成注入，且不同房间复用固定 SID。现校验匹配完成事件、同 Goal 续答、多房独立及服务端退出前清理 | 8466dee | 同版复跑 |
| T13 T15 T22 | 71ef6f1 开发对照 | Desktop 21 文件与 tsc | 289 过 | 流程图曾把取消算作完成。弹窗关闭后及历史重读保留逐目标状态，直接引用和移交来源分别跳转。按 ID 补载不推进游标 | 653cc5d | 实测 T22C |
| T03 T05 T07 | 653cc5d 前后 | `t05_unresolved_auto_pull_and_room_ack_require_the_intended_project`、`t05_wrong_peer_reader_neither_blocks_resolution_nor_steals_a_live_offer` | 先后复现错领和取走通知。内置 12 组 248 过 | 未绑定 Auto 有项目目录时按注册会话核实。错误监听不阻塞队列，不取走有效通知。无目录的旧式 Pull 仍可领取 | 8222f41 | 同版复跑 |

同版复测入口为 `python scripts/test_room_integration.py`。脚本将每条实际命令、退出码、测试数量、HEAD 和工作树状态写入 `target/rooms/r-*/summary.json`，原始日志和演示事件放在同一目录。`--only full-default full-bundled adapters` 用于扩大对照范围，保留所有失败的原始退出码。按 Cargo 每个测试目标最外层结果统计，避免 Core、Store 和 optional_adapters 子进程重复计数。71ef6f1 那轮期间有开发改动，运行器判定 `checkout changed during validation`，仅作为修复过程记录。

## 最后几轮复核与修复

| 提交 | 入口与复核 | 结果与处理 |
| --- | --- | --- |
| `5ad8216`、`411b8eb`、`f96040c` | `scripts/test_room_integration.py`、`room_channels_hub_tests` 的成员变更屏障 | 每个 Cargo 目标只计最外层结果。用已登记目录确保 Auto 确实到达屏障。按测试文件、标题和具体通过状态检查清单，空匹配、整组忽略和必过用例跳过均报错。 |
| `d523c61`、`2048ef2`、`3f39abc` | `t07_room_wait_from_tail_does_not_starve_older_pull`、`cross_room_reply_dispatches_to_the_sender_without_a_new_session`、`room_broadcast_wakes_matching_sessions_and_cleans_cancelled_waiters` | 只读游标不能挡住旧投递。预留后重复 ACK 不得抢走 Push，真正启动后尝试为 1。64 名同会话等待读者看见同一条消息，恰有一次 ACK 生效，闲置读者不阻塞发布。 |
| `5a0b9dd`、`1e30158` | `t17_review_return_with_explicit_tool_and_native_mention_in_both_orders`、`t16_cross_channel_tool_and_body_share_a_turn_but_independent_quotes_do_not` | 合并同次工具与正文点名，保留其他新点名和单目标附件。延迟确认不能二次启动协调者。已抑制的重复点名只留原文，不能变成最终答复或联邦回调。 |
| `bf85978`、`c8e129c`、`27d9520` | `t06_request_outcomes_follow_delivery_events_history_and_reconnect`、`roomCoordData.test.ts`、`room_joint_demo` | 请求结果按目标、尝试和可验证的回程计算。重试作废对应的旧复核。历史与 WS 按版本归并根、子请求。演示强制检查待答、待汇总、已交付、部分成功和停止。 |
| `b755b41` | `federated_goal_answer_rapid_reply_waits_for_inflight_cli_turn_and_resumes_real_session` 等 7 个联邦 Goal 用例 | 用实际 CLI 执行状态控制快速续答，在报告后等待旧执行退出，验证重复回答、退出报错、取消和重新领取。 |
| `5e1018a` | `workspace_sync_tests`，master 和 `b755b41` 各两种 feature、1/2 线程、每种 3 轮 | 24 次对照，串行两版同样 3 处失败，并行都会受到进程级 FLOCK_HOME 影响。隔离子进程、在 Windows 用 findstr 校验并保留 .env 排除断言。1/2/5 线程 × 两种模式复跑 30/30 通过，纳入联合检查。 |
| `8a2c88d` | `t05_auto_does_not_pin_a_previous_projects_pull_reader_after_rebinding`、`t05_confirmed_existing_session_cannot_move_the_request_to_another_workspace` 等 8 个新增用例 | 先复现历史 Auto 和已确认会话移动后错投。新增可空 `deliveries.delivery_workspace`，事务保存原目标目录，领取、预留和启动均复核。默认定向 162、内置 275 通过。 |
| `fa40651` | `t05_legacy_broadcast_rechecks_the_session_before_commit`、`t04_queued_model_does_not_follow_later_room_changes`、`t13_supplement_rechecks_the_original_session_project_and_model`、`t17_review_return_waits_for_the_coordinators_original_project_and_model`、`t05_dsh_never_injects_into_an_unexpected_workspace` | 先复现广播目录、排队模型、补充、协调者回程和 DSH 错目录问题。发布时固定目录和模型，显式 New 的 cwd 优先。回程只回原协调者，新 SID 可在首次会话列表刷新前补全目录。DSH 上报实际 header.cwd，错目录零注入。内置定向 208、最后默认定向 86 通过，见下方同版复跑。 |

## 同版本联合验收

联合运行 `r-1d7abbfd18` 和扩展运行 `r-634b0c9d8c` 起止均为 `fa40651`，两轮起止工作树均干净。联合命令 `python scripts/test_room_integration.py` 返回 0。按最外层测试进程统计，Rust 共 1640 次通过，包含两种 feature 的重复覆盖，未对用例去重。数据库重开和 T22 内部桌面测试另计。

| 步骤 | 实际命令或入口 | 同版本结果 |
| --- | --- | --- |
| Core、Store、DSH | `cargo test --offline --locked --no-fail-fast` 分别使用 `-p flock-core --tests`、`-p flock-store --tests`、`-p flock-adapter-dsh --test runtime` | 75、168、8 通过 |
| 历史库 | `python scripts/test_room_store_upgrades.py` | master、#71、#72 分别用原版建库，新版各重开两次，6/6。保留消息/投递 5/4、7/7、6/5，外键及完整性检查通过 |
| DSH 独立进程 | `--only worker` 编译实际 worker 后用 `--ignored --exact` 运行 `test_dsh_plugin_create_session_rejects_streaming_session_in_another_room` | 1/1，默认组中这 1 项忽略仅在此计入 |
| Hub 默认 | `--only default-lib default` | 相关库 71 通过，40 组集成 600 通过、1 忽略 |
| Hub 内置 | `--only bundled-lib bundled` 加 `--features bundled-adapters`，含 `room_coord_adapter_repro` | 相关库 72 通过，41 组集成 644 通过 |
| DSH 插件 | `pnpm run typecheck`、`pnpm run test`、`pnpm run build` | 类型检查与编译成功，56 通过，0 跳过 |
| Desktop | `pnpm exec tsc --noEmit --pretty false`、`pnpm exec vitest run --config vitest.config.ts`、`pnpm run build` | 类型与构建通过，123 文件、1682 通过。另有 9 项 SessionGraph 条件跳过。Vite 提示压缩后有包超过 500 kB |
| 端到端 | `--only demo` 自动启用 `FLOCK_TEST_DESKTOP=1` 并导出事件 | Rust 1/1，T22A、T22B、T22C 实际桌面组件各 1/1 |

下表每行给出一个实际命中的代表用例和复跑组。`--only` 参数接在 `python scripts/test_room_integration.py` 后，按该行列出的全部组复测。默认 Hub 具名用例还必须在内置模式通过。数量按场景清单中的条目计算，覆盖 173 次引用、172 个不同的具名用例，T20 和 T21 共用同一个双 Hub 测试。每个用例及所在文件可在[完整清单](../../scripts/room_scenarios.json)按场景编号查阅，各组实际命中数见 `results.json` 的 `coverage.scenarios`。`coverage.passed_cases` 中的 Rust 数字是相应步骤原始日志中 `ok` 的行号，Vitest 路径指向实际返回通过的测试文件。输入为上表冻结的两份 PR 和 master。

| 任务或场景 | 输入 SHA / 集成 SHA | 实际测试名与命令 | 结果及数量 | 关键断言或失败摘要 | 修复提交 | 下一步 |
| --- | --- | --- | --- | --- | --- | --- |
| T01 | `e221989` + `878abad` / `fa40651` | `tests/room_joint_store_tests.rs::concurrent_first_send_ab_ba_and_same_operation_publish_one_request`<br>`--only store upgrade` | 6/6 通过 | 三库各重开两次，旧历史进 main 且无接力，AB/BA 首发只建一个频道，写入失败整体回滚。 | `acf46ff` | 保留回归 |
| T02 | `e221989` + `878abad` / `fa40651` | `tests/room_joint_api.rs::t02_confirm_scoped_targets_revalidate_members_and_replay_once`<br>`--only default-lib default bundled-lib bundled desktop` | 10/10 通过 | Single、All、MentionOnly 核对实际目标。排除代码和路径等误点名，成员、会话或目录改变时要求重新预览，重复确认一次发布。 | `354734e`、`0f3baac` | 保留回归 |
| T03 | `e221989` + `878abad` / `fa40651` | `tests/room_joint_inbox_identity.rs::t03_bound_reply_has_exactly_one_receipt_even_with_anonymous_and_old_windows`<br>`--only default bundled` | 9/9 通过 | 交换等待顺序，只有指定会话能签收一次。匿名、旧窗口、不同 Store 及旁听零 ACK，New 保持待派发。 | `acf46ff`、`d523c61`、`3f39abc` | 保留回归 |
| T04 | `e221989` + `878abad` / `fa40651` | `tests/room_joint_scheduling.rs::t04_same_millisecond_requests_keep_deadlines_models_workspaces_and_parents`<br>`--only default bundled` | 6/6 通过 | 同毫秒跨房间、频道的父消息、模型与防抖独立。同一原生会话最大并发 1。排队后修改房间模型不改变本次执行。 | `acf46ff`、`fa40651` | 保留回归 |
| T05 | `e221989` + `878abad` / `fa40651` | `tests/room_joint_return.rs::t05_new_with_cwd_overrides_resumable_parent`<br>`--only store default-lib default bundled-lib bundled desktop` | 26/26 通过 | 明确目录优先，合法引用能续接，非法引用零写入。原生 ID 在 CLI 退出前可用。广播、预留、领取和 DSH 注入都复核目录。 | `cc2b6df`、`8a2c88d`、`fa40651` | 保留回归 |
| T06 | `e221989` + `878abad` / `fa40651` | `tests/room_joint_api.rs::t06_second_insert_rolls_back_everything_and_same_confirmed_operation_can_retry`<br>`--only store default bundled desktop` | 9/9 通过 | 第二条写入失败时无半份频道、消息、操作键或通知。重试一次发布。运行中失败单列，主请求区分部分成功。 | `acf46ff`、`bf85978`、`c8e129c` | 保留回归 |
| T07 | `e221989` + `878abad` / `fa40651` | `tests/room_joint_inbox_restart.rs::t07_201_unread_in_order_across_restarts_without_replaying_taken_items`<br>`--only default bundled` | 3/3 通过 | 领取前重启，201 条按 200+1 取回。领取后再重启不重放，结果未知的外部动作须确认。 | `acf46ff`、`d523c61` | 保留回归 |
| T08 | `e221989` + `878abad` / `fa40651` | `tests/room_joint_scheduling.rs::t08_pull_keeps_bound_session_across_both_pause_orders_and_reboot`<br>`--only default bundled` | 4/4 通过 | 全局、房间暂停两种先后顺序和重启均保留 Pull，全部解除后原会话领取一次。 | `acf46ff`、`6dea29e` | 保留回归 |
| T09 | `e221989` + `878abad` / `fa40651` | `tests/room_joint_scheduling.rs::t09_pause_cancel_and_stop_between_reservation_and_runtime_receipt`<br>`--only store default bundled` | 7/7 通过 | 旧快照不能复活取消项。启动前可停止，启动后保留实际回执，其他目标继续，旧的执行和复核不能覆盖重试。 | `acf46ff`、`d523c61`、`bf85978` | 保留回归 |
| T10 | `e221989` + `878abad` / `fa40651` | `tests/room_joint_store_tests.rs::t10_concurrent_explicit_and_native_replies_have_one_result_and_one_receipt`<br>`--only store default bundled desktop` | 10/10 通过 | 进度、提问、无引用发言均保留原生结论。同一执行同一回程的同文最终答复只一次，不同请求同文各保留。补写失败只修复结果。 | `6dea29e`、`94194da`、`addca2d` | 保留回归 |
| T11 | `e221989` + `878abad` / `fa40651` | `tests/room_coord_adapter_repro.rs::t11_dsh_opposite_completion_order_keeps_channels_usage_and_notifications_separate`<br>`--only runtime worker default-lib bundled-lib bundled dsh` | 8/8 通过 | B 先 A 后分别通知，回调重复不再唤醒，用量与附件不串。另执行 DSH 独立进程，异房会话和错误工作目录零注入。 | `cc2b6df`、`94194da`、`fa40651` | 保留回归 |
| T12 | `e221989` + `878abad` / `fa40651` | `tests/room_joint_inbox_api.rs::t12_rest_and_mcp_distinguish_receipts_from_history_beyond_1000_deliveries`<br>`--only default bundled` | 4/4 通过 | 真实 MCP 与 REST 查跨房间、千条以外的投递，签收响应有行动提示。历史只读，未知 AI 身份不能降为 Human。 | `acf46ff`、`2048ef2` | 保留回归 |
| T13 | `e221989` + `878abad` / `fa40651` | `tests/room_joint_api.rs::t13_realtime_history_supplement_stop_and_independent_quote`<br>`--only default bundled desktop demo` | 9/9 通过 | 历史和 WS 均能补充及逐目标停止。已停根请求禁止继续接力，独立引用可执行，补充不可换项目。 | `653cc5d`、`c8e129c`、`fa40651` | 保留回归 |
| T14 | `e221989` + `878abad` / `fa40651` | `roomChannels.test.tsx::T14 preserves per-channel reply, session, model, attachment and newer input through a late ACK`<br>`--only desktop` | 4/4 通过 | 按房间和频道隔离回复对象、文件、模型与草稿。正式 ID 映射和迟到确认不清新输入或跳频道。 | `354734e`、`653cc5d` | 保留回归 |
| T15 | `e221989` + `878abad` / `fa40651` | `tests/room_joint_api.rs::t15_channel_search_source_jump_and_tied_history_pages_after_main_flood`<br>`--only default bundled desktop` | 6/6 通过 | 子频道消息在 501 条主频道消息后可定位。同毫秒双向翻页、搜索、按 ID 跳转和重连合并不漏不重。 | `acf46ff`、`354734e`、`653cc5d` | 保留回归 |
| T16 | `e221989` + `878abad` / `fa40651` | `tests/room_coord_handoff_e2e_tests.rs::s04_default_off_then_deduplicate_tool_and_body_per_target`<br>`--only core store default bundled` | 7/7 通过 | 旧房间默认关闭。工具和正文两种顺序每目标只启动一次，超限提示不接力，新请求与下一合法轮次可执行。 | `ffb09a1`、`1e30158`、`5a0b9dd` | 保留回归 |
| T17 | `e221989` + `878abad` / `fa40651` | `tests/room_summary_api_tests.rs::t17_two_http_senders_converge_on_one_channel_round_and_verified_summary_source`<br>`--only store default bundled desktop` | 13/13 通过 | 相向求助归并同一主题。复核到原协调会话，再向主频道交付一次。混合点名、迟到工具及目录变化不产生错误回程。 | `5a0b9dd`、`bf85978`、`fa40651` | 保留回归 |
| T18 | `e221989` + `878abad` / `fa40651` | `tests/room_summary_api_tests.rs::t18_http_mcp_omitted_round_fields_cannot_bypass_the_coordinator_or_revive_a_clear`<br>`--only store default bundled desktop` | 7/7 通过 | 省略轮次也核对协调者和版本，旧写入不能恢复已清摘要。Human 可维护，冲突保留草稿，重试不重复递增。 | `acf46ff`、`0d43115` | 保留回归 |
| T19 | `e221989` + `878abad` / `fa40651` | `tests/room_joint_goal.rs::t19_request_goal_replay_partial_retry_review_and_result_survive_reopen`<br>`--only default bundled desktop` | 15/15 通过 | Goal 创建幂等，审批与锁有效。重试屏蔽旧回调，验证器停止、暂停续答与跨 Hub 会话归属均按尝试处理。 | `f0e1268`、`8466dee`、`b755b41`、`5e1018a` | 保留回归 |
| T20 | `e221989` + `878abad` / `fa40651` | `tests/room_joint_federation.rs::t20_t21_paired_hubs_reconnect_and_replay_once`<br>`--only store default bundled` | 6/6 通过 | 双 Hub 主频道映射真实消息和执行。重连及重投只执行一次。只读历史无动作，进度不计终答，掉线停止未确认。 | `6575da1`、`bf85978`、`27d9520` | 保留回归 |
| T21 | `e221989` + `878abad` / `fa40651` | `tests/room_joint_api.rs::t21_human_preview_and_send_refuse_unsupported_subchannel_transport`<br>`--only default bundled desktop` | 3/3 通过 | v1 远端及 CloudPull 子频道在预览、提交均拒绝，错误投递为 0。主频道对照成功。 | `acf46ff`、`354734e`、`27d9520` | 保留回归 |
| T22 | `e221989` + `878abad` / `fa40651` | `tests/room_joint_demo.rs::t22_desktop_to_hub_review_restart_and_remote_delivery`<br>`--only demo` | 1/1 通过 | 同一演示记录覆盖实际组件三阶段、R/S 并发、子频道回程、补充和停止、部分失败及双 Hub 重放。 | `71ef6f1`、`27d9520`、`fa40651` | 保留回归 |

## 演示与五个问题

同一轮 T22 写出 47 个本地事件和 10 个双 Hub 事件。下表中的 ID 均取自[本轮 trace.json](evidence/trace.json)，可按完整 ID 搜索。复跑会重新分配 ID。`events` 记录顺序，`start` 和 `finish` 对应同一个 `delivery_id`，保留尝试、会话、脱敏目录、输入、输出和时间。`federation.events` 记录第二组 Hub 的映射和回执。

| 界面问题 | 这次执行的答案与证据 |
| --- | --- |
| 谁说的 | R 主频道由 Human 发出“检查项目并给出最终结论”。`ws_history` 记录 `actor`、`from_peer`、`from_session`。进度来自 `claude/Claude-R`，复核来自 `codex/C2`。`channel.participants` 记录节点与规范 Peer，双 Hub 的同名成员显示为 `worker:dsh`。 |
| 说给谁 | T22A 预览只选择 Claude，两次提交仍只有一个请求和一次初始启动。`ch-e1043798a4e7` 的成员为 Claude 与 Codex，工具求助和正文点名只唤醒 C2 一次。R/C1、R/无会话、S/C2 的 `observers.claimed` 为空。Pi 和 DSH 旁听。 |
| 属于哪一轮 | 根请求 `msg-9240ef21-e31b-4f65-b928-d95b7ea69bb1`，子请求 `msg-4a6db0fc-8076-4f84-b0cd-a46d9ca0c3de`，轮次 `round-cbb1add8-4a1c-473a-8be2-b11952bced6e`。子请求的 `parent_turn_id` 为 `del-ad922750-319c-4ee1-95df-85f34c4f1c99`，当前执行 `del-76553918-5688-4a83-864b-68f102d88bb8`。跨频道移交的 `reply_to` 为空，回程指向 main 的 Claude-R。 |
| 谁正在行动 | 根请求依次为 `pending_answer`（版本 1）、`pending_summary`（16）、`delivered`（18）。复核结果唤醒原协调者的执行为 `del-handoff-f8befe60-5f0f-4c5e-a0ed-e2571cb91891`。另见 `stop.targets`、`partial_failure.deliveries` 逐目标列出停止、待确认、失败和送达。 |
| 最后交给谁 | Claude-R 向 main 的 Human 交付“最终结论：项目检查通过，C2 已复核”。`msg-214b8869-791f-41b5-8c83-d6b962f8b3a4` 是唯一有效结论，HTTP 历史与桌面 WS 均可见。摘要修订 1 的来源 `msg-2a5df4ff-b163-4062-84c5-cbf7de48738c` 是子频道 C2 的原文。T22B 实际点击跳回该消息。 |

以下计数覆盖整段演示，包含初始请求、汇总、停止、独立新请求及部分失败。单次请求的执行次数可用 `input_id` 分组复算。

| 执行环境 | 实际启动或领取次数 | 核对结果 |
| --- | --- | --- |
| R 和 S 本地 | Claude-R 5，Claude-S 1，C2 2，C1、Pi、DSH 各 0 | 8 次启动均对应一次结束、尝试号 1。S 根请求 `msg-237af7b7-cdfc-4fd1-9d6c-37ac25950d01` 用 project-S，R 用 project-R。R 复核和结论跳数为 2 和 3，S 的结论跳数为 1。T22B 切换频道验证独立草稿、附件上传及引用。 |
| R 控制操作 | 主请求启动一次，补充启动 0 次 | `msg-c8b7c80a-1303-4681-8243-8c518b32de4f` 加补充后暂停，重开仍暂停。T22C 恢复再停止，已启动项为 `unconfirmed`，排队项为 `stopped`。迟到的点名只作记录，未启动 C2，随后独立新请求成功。 |
| R 多目标 | Claude-R、C2 各 1 次 | `msg-a943a179-fae6-4763-a083-c1fe148bec45` 的 Claude 已交付，C2 注入模拟失败。主请求为 `partial_success`，不将其中一条回执当作全部成功。 |
| 双 Hub 与 CloudPull | 远端 worker:dsh/D2 1 次，D3 0 次，本地 dsh/D1 1 次。CloudPull 共领取 2 次 | 只读历史 2 条。原投递 `del-8da1bba9-5a47-4104-926e-50133c3f86da` 映射到 `del-8a880a9f-027a-4f2f-aefb-8871845cabac`。重连后重投 2 次，远端仍为一条投递。旧完成事件被拒绝。进度为版本 7，Human 最终回执为 0。最终返回版本 8，交付一次，引用原消息 `msg-9ac98e9b-8650-4cc3-8594-de70b52458bb`。 |
| 双 Hub 部分失败 | CloudPull 已收，本地 D1 失败，远端 D3 等待 | `msg-3f2ae507-75ee-4a98-b0c4-b5073506e89f` 断线后停止，D3 标为 `unconfirmed`。不支持的子频道错误投递 0 次。 |

## 验收脚本的反向验证

在内存中对本次实测副本做了 16 项负向检查，原始日志未变。分别移除桌面标记和 T22B 阶段、制造旁听代领、重复终答、错误部分成功、错误尝试或目录、旧状态版本、远端执行不匹配、双重投递、错误停止或部分回执、必要桌面用例跳过、两种 feature 各缺失一个 T03 用例及 Cargo 零匹配。运行器全部拒绝。此项为人工复核运行器，未并入产品测试通过数。

## 扩展套件与历史失败

`python scripts/test_room_integration.py --only full-default full-bundled adapters` 返回 **1**。以下三条 Cargo 子命令各返回 **101**。未把历史失败从退出码或失败计数中滤除。实际受影响的房间、Goal、webhook、工作区同步、联邦和 DSH 事件测试在同版联合套件通过。

| 组 | 本版通过 / 失败 / 忽略 | master 可比失败 | 本版新增 | 失败范围及后续 |
| --- | --- | --- | --- | --- |
| `full-default` | 915 / 33 / 5 | 36 | 0 | Iroh 更新 5、模块检测 1、MCP CLI 6、MCP 权限 4、security_regression 11、worktree_api 6。独立跟踪模块、路径和清理问题 |
| `full-bundled` | 965 / 27 / 1 | 30 | 0 | 同组 MCP CLI 3、MCP 权限 1，其余同默认模式。两种模式各消除 3 个 workspace_sync 失败 |
| `adapters` | 538 / 12 / 0 | 12（可编译目标） | 0 | 发现失败类型 IoError 与 Unverified 不一致 5、DSH 安装链接与回滚 2、Grok/Kimi/Pi 的 Windows 路径断言 5。独立跟踪平台差异 |

- 基线为 `f97516e` 独立源码及独立构建目录，用一致的 Windows 工具链、离线 Cargo、测试线程数和临时目录策略。Hub 用 `-p flock-hub --tests` 及加 `--features bundled-adapters` 两种模式。工作树 API 在构建相应 sidecar 后另跑 `--test worktree_api_tests`，用该结果替换缺少 sidecar 时的结果。Iroh 失败发生在安装更新及本地可执行文件识别，联合的 4 个 Iroh 联邦通信测试均通过。MCP 和 security_regression 的历史失败涉及 Memory/Vault、SessionGraph 和工作区推断。
- master 的全量适配器先在 Antigravity 上遇到 `E0061`（需要 11 个参数，传入 10），缩小范围后 Claude 同样出错（需要 13 个，传入 12）。故只对可编译的 Claude、CodeBuddy、Codex、DSH、Grok、Kimi、Pi、Qoder 跑 `--lib --test malformed_boundary_tests --test installer_and_assets`，覆盖本版全部 12 项失败。基线没有完整的适配器全量通过数。本版全量目标可编译并执行。
- 按包、目标、测试名、断言源文件及行列比对，同时核对 panic 后的前三行摘要，统一临时路径、构建目录、随机 ID 和路径分隔符，并移除 Rust 在每个失败进程中只打印一次的 `RUST_BACKTRACE=1` 提示。这一提示在两次 DSH 测试中跟随不同的先失败用例。每个保留失败的断言及摘要均与基线一致。详见 `results.json` 的 `comparison.*.matching_failures`，`message` 指向 `matched_failure_messages`。`baseline_only` 列出只在基线出现的工作区同步失败。两种 feature 重复运行的失败不应相加理解为不同问题。
- 日志保留于本地 `target/rooms/r-1d7abbfd18`、`target/rooms/r-634b0c9d8c` 和 `target/rooms/master-f97516e`。提交的结果文件将工具和检出目录替换为可复现的相对路径，保留日志摘要。原始机器路径、令牌、临时数据库及构建缓存均未提交。

## 复现与回退

### 在完整检出中重跑

在工作树根目录运行。实测环境为 Windows、Git 2.52.0.windows.1、Rust 1.100.1、Node 26.14.0、pnpm 10.30.3 和 Python 3.12.8。升级测试通过 `git archive` 读取上表三个冻结提交，浅克隆需先补全相应对象。首次准备依赖可以联网，已准备好依赖时可跳过 fetch 和 install。以下 PowerShell 设置仅用于当前进程。

```powershell
git rev-parse HEAD
git status --short
git merge-base --is-ancestor e221989 HEAD
git merge-base --is-ancestor 878abad HEAD
cargo fetch --locked
pnpm --dir apps/flock-desktop install --frozen-lockfile
pnpm --dir adapters/dsh-plugin-flock install --frozen-lockfile
$env:CARGO_BUILD_JOBS = "4"
$env:CARGO_INCREMENTAL = "0"
$env:CARGO_PROFILE_DEV_DEBUG = "0"
$env:CARGO_PROFILE_TEST_DEBUG = "0"
cargo build --locked --offline -p flock-iroh-gateway -p flock-memory-module -p flock-worktree-cli
python scripts/test_room_integration.py --only demo
python scripts/test_room_integration.py
python scripts/test_room_integration.py --only full-default full-bundled adapters
```

1. `--only demo` 在隔离的临时目录建立 R/S、独立项目及测试会话，实际组件通过临时回环端口读取 Hub。T22A 在 R 主频道选择 Claude，预览并重复确认。控制端让 S 并发，R 经 MCP 发进度、请求子频道复核，再用原生输出重复点名，C2 回答，原 Claude-R 完成汇总。
2. T22B 打开结论和摘要来源，验证频道切换、附件和引用，发送第二条请求、补充并暂停。关闭并以同一数据库重启 Hub。T22C 恢复、停止、核对各目标。控制端注入迟到结果、独立请求和部分失败。
3. 同一演示继续启动本机双 Hub。依次验证主频道、只读历史、掉线重投、真实事件通道上的流和终答、远端无法确认停止，以及不支持子频道时的明确拒绝。`demo.log` 必须出现 T22A、B、C 各一次通过。查看运行器输出目录内的 `trace.json` 和 `summary.json`，按上表核对身份和计数。
4. 不带参数运行完整联合套件。扩展命令另跑，按上文比较失败明细。仅执行 `cargo test --test room_joint_demo` 会缺少三段桌面验证，不能据此宣称 T22 通过。完整命令、工作目录及可选 feature 见[运行器](../../scripts/test_room_integration.py)与[实测结果](evidence/results.json)。

### 支持范围

| 链路 | 支持与实测边界 |
| --- | --- |
| 本地房间 | 主频道、成员子频道、同项目精准会话、显式新目录、跨频道复核、摘要来源、请求控制、Pull 与 Goal。子频道按成员集合分组，沿用房间可见性。旧房间正文自动接力默认关闭。 |
| 双 Hub v1、CloudPull | 本机双 Hub 主频道及 CloudPull 主频道已测。v1 或 CloudPull 缺少子频道能力时，预览和提交均拒绝，无静默改道。未宣称支持跨节点子频道。 |
| 实际组件及进程 | Vitest 挂载 `ConnectedRoomsWorkspace`，以测试夹具提供本地视图状态，通过真实 API 客户端、HTTP 和 WS 访问 Rust Hub。MCP、适配器事件入口、独立 DSH worker 及 Node 唤醒进程均执行。使用可控会话、模拟 AI 输出及故障注入。未启动完整 Tauri 壳、真实商业 AI 客户端、生产服务或跨物理机器联调。Unix 条件项另列。 |

### 安全回退

本次只交付本地分支，原工作区和运行中的产品无需回退。实际部署前先停止接单、保存未确认投递和在途尝试清单、停止 Hub，并为各节点保存与旧二进制配套的完整数据目录、SQLite 及相关文件、配置和附件快照。需要回退时先停止新版写入，另存新版数据供核对，在独立目录还原上一版程序和对应快照，复核消息、待办及外键后再恢复服务。不要让旧程序直接写升级后的库。对升级后新增的操作逐项对账，结果未知的外部动作先确认，禁止盲目重放。

### 提交与完整性

- `git log --first-parent --oneline f97516e..fa40651` 可审阅 34 个第一父链提交，含两次保留来源的合并。相对 master 的实测代码范围为 205 个文件，新增 53,078 行、删除 4,140 行。构建产物仅保留项目原本跟踪的 DSH 插件输出。
- `git diff --check f97516e..HEAD`、未合并索引、冲突标记及两份输入的祖先关系均已核对。原工作区仍为 `b888297` 和 31 项本地变动。交付文档与实测代码可用 `git diff --name-only fa40651..HEAD` 区分。
- [trace.json](evidence/trace.json) 的 SHA-256 为 `4d8a79098b2b41f5f733dba66f672de0e0af488f097aebd9ea08eb0f2c9a087a`。[场景清单](../../scripts/room_scenarios.json) 的 SHA-256 为 `b5d6d7ef17ea2ff26c60ecb480fa1d814b7715459c3041f6116cb4f4d39dd070`。按仓库 UTF-8、LF 字节计算。
