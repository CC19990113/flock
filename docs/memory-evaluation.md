# Flock 记忆架构 Phase 0–5 评测

2026-12-31 · macOS arm64 · 基线 `787277e` · [操作与回滚指南](memory-reliability.md) · [原生模型复现](#原生模型复现)

下列历史结果采用独立的 Python HTTP 服务和量化权重。内置 ONNX 选用不同的权重及处理方式，复现时请区分两个版本。

**部署建议**。保留默认离线检索。显式开启本机 E5 可以改善中英改写召回，但历史卡片仍可能匹配无关查询。将历史作为待核对的证据，保持语义启动注入独立关闭。此次验证只使用隔离目录、模拟 OVPack 和合成内容。没有读取用户记忆库、切换 OpenViking 或改写实际 Agent 设置。

## 检索结果

两份独立语料分别含 [12 条笔记、37 个问题](../scripts/tests/memory-retrieval-cases.json) 和 [20 条笔记、84 个问题](../scripts/tests/memory-retrieval-heldout.json)。每份语料在独立目录内运行。每个正例恰有一个目标，合并后 85 个正例、36 个无答案问题。Recall@5 为目标出现在前五名的正例占比。无答案误召回统计返回至少一条候选的问题数。各行使用相同的问题，不能将两条路径的样本相加。

| 路径 | 配置 | 首位命中 | 前五命中 | Recall@5 | 无答案误召回 |
| --- | --- | ---: | ---: | ---: | ---: |
| Vault | 默认词法 | 30 | 30 | 35.3% | 0/36 |
| Vault | 原版 E5 | 45 | 52 | 61.2% | 5/36 |
| Vault | 校准 E5 | 75 | 79 | **92.9%** | 4/36 |
| Vault | 严格 E5 | 64 | 66 | 77.6% | **0/36** |
| 历史摘要 | 默认 Hash + FTS | 54 | 58 | 68.2% | 11/36 |
| 历史摘要 | 原版 E5 | 51 | 56 | 65.9% | 10/36 |
| 历史摘要 | 校准 E5 | 63 | 78 | **91.8%** | 10/36 |
| 历史摘要 | 严格 E5 | 58 | 68 | 80.0% | 7/36 |

校准配置在第二份语料上的前五命中为 Vault 55/60、历史 54/60。历史测试用每条正文构造一个独立会话的摘要并生成对应的 FTS 与 Hash 向量，调用 `search --history`，只计 `history.cards`。它覆盖检索和排序，不衡量真实会话采集、摘要压缩的损失或时间跨度。历史通道保留词法候选，因此严格阈值也无法保证无误召回。

### 模型与复现条件

使用 `Xenova/multilingual-e5-small` 的 `model_quantized.onnx` 及 `tokenizer.json`，修订号 `761b726dd34fb83930e26aab4e9ac3899aa1fa78`。Python 3.11.15，NumPy 2.4.6，ONNX Runtime 1.23.2，tokenizers 0.22.2，CPU 推理，最大 512 tokens，掩码均值池化，384 维。Flock 独立缓存 i8 向量，查询保留浮点。

| 配置 | `model` | `query_prefix` | `passage_prefix` | `minimum_cosine` |
| --- | --- | --- | --- | ---: |
| 原版 | `multilingual-e5-small` | `"query: "` | `"passage: "` | 0.84 |
| 校准 | `multilingual-e5-small-zh-en-v1` | `"query: "` | `"query: "` | 0.32 |
| 严格 | `multilingual-e5-small-zh-en-v1` | `"query: "` | `"query: "` | 0.40 |

校准版用[脚本](../scripts/local-e5-embeddings.py)中 8 对固定中英文句子估计公共中心和平均语言差异方向，减去中心并去掉该方向的分量后重新归一化。阈值仅适用于本次处理方式。两份语料均为合成数据，不能据此预测真实使用准确率。

## 可靠性、延迟和迁移

- **启动规则**。100 个同名 `api` 项目各保存一条已确认规则，另加一条全局草稿。回环 sidecar 预热后，每个项目执行一次 256 字节自适应上下文和一次检索。100/100 完整交付，100/100 搜索仅返回本项目规则，跨项目和草稿误注入均为 0。此测试只核对返回内容，未测真实 Agent 是否主动调用和执行规则，因此无法确认实际遵守率达到 95%。
- **延迟**。每组 100 个回环请求，预热后取第 95 个有序样本，含 HTTP 和 JSON 解析。发布构建两组均达到检索 ≤100 ms、上下文 ≤200 ms 的目标。高负载开发构建的 E5 检索曾超过目标。两轮系统负载不同，不能把差异全部归因于编译优化。全部配置均关闭语义启动注入，模型组验证了检索没有降级。CLI 另报每次新起进程的 `p95_cli_ms`。未测一万条笔记的交互延迟。

  | 构建与检索方式 | 热检索 P95 | 启动上下文 P95 |
  | --- | ---: | ---: |
  | 发布构建，默认离线 | 11.69 ms | 12.44 ms |
  | 发布构建，校准 E5 | 23.96 ms | 11.97 ms |
  | 开发构建，默认离线 | 32.56 ms | 25.46 ms |
  | 开发构建，校准 E5，高负载 | 155.66 ms | 73.24 ms |

- **一致性**。测试覆盖发布第一处文件变更后进程退出、忽略建议时中断、恢复前拒读、手动删除但 SQLite 尚未同步、已发布转草稿、按版本归档和恢复。模型测试覆盖后台回填、版本变更、摘要 ID 复用、分批清除失效缓存、服务断线时走本地检索且保留向量，以及非回环地址拒绝。
- **迁移**。一万条模拟记忆同一项目、同标题、不同正文。预演 1.76 s，写入草稿 63.65 s，重复写入 5.21 s 且新增 0，首次对照 3.21 s。发布 10,000 条用时 68.75 s，第二次对照 4.97 s，匹配 10,000 条。回滚 6.97 s，最终对照 1.72 s，源包里的 10,000 条都已从目标移除。另测 OVPack 校验失败、保留来源时间、不同批次重叠、编辑后拒绝回滚和 Agent 身份映射。对照基准是导出快照，尚未验证生产数据的在线双跑。
- **回归范围**。Rust 438 项通过，含 Memory 76、SessionGraph 306、Hub 契约 47、Hub 记忆相关单测 9。包含默认忽略的 2,000 文件规模测试。DSH 类型检查、构建、53 项测试及迁移脚本 4 项测试通过。Clippy 仍有 5 条既有警告。

## 复现

在仓库根目录执行。模型试验先按[指南](memory-reliability.md)启动本地服务，分别准备表中的三份配置，每次将 `CONFIG` 设为对应文件。省略 `--embedding-config` 可仅跑离线基线。测试脚本只生成临时目录。

```sh
export CARGO_PROFILE_TEST_DEBUG=0 CARGO_PROFILE_DEV_DEBUG=0
cargo build --locked -p flock-memory-module
cargo build --locked -p flock-memory-module --example retrieval_fixture
cargo test --locked -p flock-memory-module -p flock-sessiongraph --no-fail-fast -- --include-ignored
cargo test --locked -p flock-hub --test memory_v2_contracts_tests
cargo test --locked -p flock-hub --lib -- memory vault
(cd adapters/dsh-plugin-flock && npm run typecheck && npm run build && npm test)
FLOCK_TEST_IMPORT_COUNT=10000 python3 scripts/tests/openviking-migration.py target/debug/flock-memory
python3 scripts/tests/memory-startup.py target/debug/flock-memory
```

```sh
CONFIG=/path/to/embedding.json
for corpus in scripts/tests/memory-retrieval-{cases,heldout}.json; do
  python3 scripts/tests/evaluate-memory-retrieval.py target/debug/flock-memory \
    --cases "$corpus" --embedding-config "$CONFIG"
  python3 scripts/tests/evaluate-memory-retrieval.py target/debug/flock-memory \
    --cases "$corpus" --embedding-config "$CONFIG" \
    --history-fixture target/debug/examples/retrieval_fixture
done
cargo build --release --locked -p flock-memory-module
python3 scripts/tests/memory-startup.py target/release/flock-memory
python3 scripts/tests/memory-startup.py target/release/flock-memory --embedding-config "$CONFIG"
```

## 原生模型复现

[原生模型脚本](../scripts/tests/evaluate-memory-native.py)在临时目录启动独立的 Memory 服务，写入合成笔记，比较 Hash、内置 E5 和 BGE 的前五命中、跨语言召回、误召回和请求耗时。脚本还会暂停和恢复向量检索，切换到空的本地模型目录，再恢复 E5，检查回退、进度和原有排序。默认只测 Vault。加上 `--history-fixture` 后，同一条请求还会检索一个隔离的 SessionGraph 索引，其中每条笔记的正文对应一条历史摘要。

从仓库根目录运行。先按[模型指南](memory-models.md)安装两个模型。把 `MODELS` 设为包含 `multilingual-e5-small/`、`bge-small-zh-v1.5/` 两个子目录的绝对路径。脚本读取现有模型，无需下载权重或启动 Python 推理服务。省略 `--cases` 时使用 84 个问题的语料。

```sh
cargo build --locked -p flock-memory-module --bin flock-memory --example retrieval_fixture
MODELS=/absolute/path/to/models
for corpus in scripts/tests/memory-retrieval-{cases,heldout}.json; do
  python3 scripts/tests/evaluate-memory-native.py target/debug/flock-memory "$MODELS" --cases "$corpus"
  python3 scripts/tests/evaluate-memory-native.py target/debug/flock-memory "$MODELS" --cases "$corpus" \
    --history-fixture target/debug/examples/retrieval_fixture
done
```

2027-01-01 UTC 在 Windows x64 上分别用开发构建和 Release 构建运行两份语料，每轮使用新的 sidecar，两个构建的命中数相同。要复测 Release，请在构建命令中加 `--release`，将两处程序目录都改为 `target/release`。下表合并 85 个正例和 36 个无答案问题。跨语言子集共 28 个正例，查询与目标笔记（标题和正文）中只有一方包含汉字，双方没有共同的英数字词或汉字。

| Vault 配置 | 最低余弦相似度 | 首位命中 | 前五命中 | 跨语言前五命中 | 无答案误召回 |
| --- | ---: | ---: | ---: | ---: | ---: |
| Hash，384 维 | 0.50 | 30/85 | 30/85 | 0/28 | 0/36 |
| 内置 E5，开启中英校准 | 0.36 | 76/85 | 77/85 | 25/28 | 3/36 |
| 内置 E5，关闭中英校准 | 0.50 | 57/85 | 72/85 | 15/28 | 36/36 |
| 内置 BGE 中文版 | 0.50 | 49/85 | 51/85 | 4/28 | 1/36 |

| 同一次联合查询的历史摘要 | 最低余弦相似度 | 首位命中 | 前五命中 | 跨语言前五命中 | 无答案误召回 |
| --- | ---: | ---: | ---: | ---: | ---: |
| Hash，384 维 | 0.50 | 50/85 | 50/85 | 0/28 | 7/36 |
| 内置 E5，开启中英校准 | 0.36 | 61/85 | 72/85 | 19/28 | 10/36 |
| 内置 E5，关闭中英校准 | 0.50 | 54/85 | 72/85 | 15/28 | 36/36 |
| 内置 BGE 中文版 | 0.50 | 51/85 | 53/85 | 2/28 | 7/36 |

校准 E5 在两份语料上分别命中前五 24/25、53/60。联合查询中，笔记的指标与单查笔记相同，历史分别命中前五 21/25、51/60。两路使用同一批问题，命中数不能相加。历史卡片融合全文检索与摘要向量，可能仅因局部词语相同而入选。校准 E5 的历史误召回为 10/36，引用前应核对原会话。

两轮都验证了缺少 E5 文件时回退到匹配维数的 Hash，恢复路径后复用 E5 向量并恢复原排序。在桌面测试中，设置 `FLOCK_MEMORY_TEST_BIN`、`FLOCK_MEMORY_TEST_E5_DIR` 和 `FLOCK_MEMORY_TEST_HISTORY_FIXTURE`，分别指向独立程序、E5 目录和上面的示例程序。进入 `apps/flock-desktop`，构建前端后运行 `playwright test --config playwright.live.config.ts e2e/live/memory-sidecar.spec.ts --workers=1`。该场景使用临时目录与真实回环侧车，桌面的其他接口使用测试夹具。省略最后一个变量只测笔记，省略 E5 路径只测 Hash。

两种 E5 配置的阈值和前缀也不同，差异不能全部归因于校准算法。未校准 E5 在 0.50 时对每个无答案问题都返回了候选。使用自己的语料复测时，应同时核对命中率和误召回。响应时间受构建方式、硬件和缓存状态影响。

### Windows x64 本地性能

下表为同一台机器的 Release 构建，使用校准 E5。首次配置包括校验文件、加载图和计算校准参数。检索耗时从回填完成后开始计时，包含回环 HTTP 往返。

| 语料与检索范围 | 首次配置 | 预热后状态读取 | 检索 P95 |
| --- | ---: | ---: | ---: |
| 37 题，笔记 | 3.26 秒 | 7.49 毫秒 | 32.45 毫秒 |
| 84 题，笔记 | 1.76 秒 | 9.05 毫秒 | 27.26 毫秒 |
| 37 题，笔记和历史 | 1.92 秒 | 10.94 毫秒 | 40.96 毫秒 |
| 84 题，笔记和历史 | 4.36 秒 | 17.95 毫秒 | 54.84 毫秒 |

另用 `memory-startup.py` 验证了 100 个同名目录所在的不同工作区。默认配置和校准 E5 下，各工作区都只返回对应规则，草稿未进入上下文。默认配置下上下文和检索 P95 分别为 6.11、6.77 毫秒，E5 下为 11.19、36.67 毫秒。该上下文用例没有传入查询词。独立 CLI 单次抽测中，空索引和仅其他工作区有向量时分别耗时 16、31 毫秒。存在可用向量时，冷启动并用中文找到英文笔记耗时 1.92 秒。这些是隔离的本地测量，尚未覆盖生产数据和其他平台。
