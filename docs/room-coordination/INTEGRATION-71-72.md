# 房间协作整合验收台账

分支 `integrate/rooms-71-72`。本表区分上游快照、已复现反例、开发中抽测与同版本联合验证。仅在同版本最后一次联合实测通过后勾选验收。

## 冻结输入和覆盖范围

2027-01-01 在 `CC19990113/flock` 以远端引用和 PR 元数据交叉核对。#71、#72 均为 OPEN，提交与任务书一致。源工作区为有本地修改的旧 master，整合使用独立工作树，未带入原工作区的未提交改动。仅使用本地测试库和模拟身份。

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

## 对应关系与初始缺口

复核了《后续目标》第 11、12 节及 `CONTRACT.md`、`TEST-MATRIX.md`。下表列出测试入口，不代表已通过。末列的 16 个编号均为原审查风险，须用实际结果判定。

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

- 审计两个 PR 的变更文件，以 Rust test 属性和前端 it/test 字面标题逐文件比对。#71 的 35 个含测试文件中检出 335 个名称并全部保留。#72 的 30 个含测试文件中检出 397 个名称，395 个原名保留。此静态统计有重叠，不与实际运行数量相加。
- #72 的 `pull_only_reply_is_readable_once_even_though_enqueue_already_marked_it_delivered` 改为 `pull_only_reply_is_claimed_once_by_the_qualified_room_or_peer_reader`。同一条 Pull 回复在入队、旁听和重启时仍未签收，目标房间或 Peer 的合格读者仅能签收一次。本次签收响应保留行动方向，签收后的历史只报告当前状态。
- #72 的 `registered_ab_waiter_never_absorbs_or_acks_main_or_ac` 改为 `registered_ab_waiter_never_absorbs_or_acks_main_or_bc`。原 AC 频道收件人 beta 不在参与集合内，先断言拒绝且无落库，再用合法的 BC 频道验证 AB 等待者不会吞掉主频道或兄弟频道的回复。
- 对不可映射目录，旧测试允许把显式 New 的 cwd 清空，现要求明确报错且无发布。保留 Git remote 已匹配的 Windows 与 Unix 对照。用实际临时目录验证本地 CLI 与模型选择。测试中的老路径和占位会话不再作为本地可执行凭据。旧版无目录 New 仍可对合法父消息走回复亲和性。

## 合并后追加回归

开发期间的重跑可能包含同一工作树中的并行改动。以下数字用于说明修复过程，最终验收单独按冻结版本计数。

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
| T10 | 71ef6f1 开发对照 | `antigravity_stop_fallback_wakes_muse_poller_and_dedupes_flock_send`、`reply_affinity_tests` | 原断言 2 ≠ 1，内置两组 81 过 | 旧夹具直接写库，两条正文不同、无目标投递，按 §4.5 保留两条并核验父消息和会话。新增已签收、显式 final、两次同文 Stop，串行回调验证一次发布和一次 Human 回执 | addca2d | 同版复跑 |
| T19 T20 | 71ef6f1 开发对照 | `federation_tests` | 内置 3 失败，修后两模式各 34 过，恢复 Iroh 预置会话后再测内置 4 过 | 模拟器仅 Idle 未完成注入，且不同房间复用固定 SID。现校验匹配完成事件、同 Goal 续答、多房独立及服务端退出前清理 | 8466dee | 同版复跑 |
| T13 T15 T22 | 71ef6f1 开发对照 | Desktop 21 文件与 tsc | 289 过 | 流程图曾把取消算作完成。弹窗关闭后及历史重读保留逐目标状态，直接引用和移交来源分别跳转。按 ID 补载不推进游标 | 653cc5d | 实测 T22C |
| T03 T05 T07 | 653cc5d 前后 | `t05_unresolved_auto_pull_and_room_ack_require_the_intended_project`、`t05_wrong_peer_reader_neither_blocks_resolution_nor_steals_a_live_offer` | 先后复现错领和取走通知。内置 12 组 248 过 | 未绑定 Auto 有项目目录时按注册会话核实。错误监听不阻塞队列，不取走有效通知。无目录的旧式 Pull 仍可领取 | 8222f41 | 同版复跑 |

同版复测入口为 `python scripts/test_room_integration.py`。脚本将每条实际命令、退出码、测试数量、HEAD 和工作树状态写入 `target/rooms/r-*/summary.json`，原始日志和演示事件放在同一目录。`--only full-default full-bundled adapters` 用于扩大对照范围，保留所有失败的原始退出码。按 Cargo 每个测试目标最外层结果统计，避免 Core、Store 和 optional_adapters 子进程重复计数。71ef6f1 那轮期间有开发改动，运行器判定 `checkout changed during validation`，仅作为修复过程记录。
