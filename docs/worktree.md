# Flock 写时复制工作区与 Room Chat

[English](#english)

假设 30 个 Agent 并行构建同一个 Rust 项目。共用一个 `target` 目录时，Cargo 会争用构建目录锁。给每个 Agent 完整复制一份已有产物，又会占用大量磁盘空间。

为每个并行任务创建一个 Git worktree，让 Cargo 使用各自的 `target`。Flock 默认用写时复制（CoW）克隆已有产物。在支持 CoW 的文件系统上，副本起初共享数据块，写入时才为改动分配新块。若所有任务都把 `CARGO_TARGET_DIR` 指向同一目录，仍会争用同一把锁。

下文的 Git、文件系统和清理行为来自 [flock-worktree](../crates/flock-worktree/src)。Room Chat、CLI、MCP 和 HTTP 按 Wave 2 接口约定说明，具体可用性取决于安装的版本。

## 在 Room Chat 中协作

用 `POST /api/v1/rooms` 提交 `CreateRoomRequest`。`members` 至少包含一个非 `human` 节点。下面的请求用可选的 `title` 命名房间，并通过 `create_worktree` 同时创建工作区。请把 `repo_root` 换成本机仓库根目录。

```json
{
  "title": "排查构建失败",
  "members": ["chatgpt", "kimi"],
  "create_worktree": {
    "repo_root": "/projects/app",
    "name": "build-check"
  }
}
```

也可以用 `worktree_id` 关联已有工作区，或用 `default_cwd` 指定新会话的起始目录。示例中的两名成员共用一个房间，`create_worktree` 只创建一个工作区。若两个任务要独立构建，请为它们分别创建工作区。

1. 发送「`@kimi` 请复现构建失败」只派给指定节点。省略 `@peer` 时默认广播给房间全部成员。
2. 房间按节点查找 `peer_sessions`。已有会话时用 `existing` 续接。没有历史会话且设置了 `default_cwd` 时，用 `new` 在该目录启动。
3. 引用回复时，将 `reply_to` 设为原消息的 ID，方便其他成员追溯讨论。

## 路径和仓库配置

默认路径为 `<repo_parent>/.flock-worktrees/<repo_slug>/<name>`，其中 `repo_slug` 是仓库根目录名。例如 `/projects/app` 的上述工作区位于 `/projects/.flock-worktrees/app/build-check`。这样通常能与仓库同卷，满足 APFS 克隆的同卷要求。自定义 `path` 必须指向仓库外尚不存在的路径，不能含 `..` 路径段。跨卷时可能回退为完整复制。

`validate_name` 要求 `name` 非空，仅含 ASCII 字母、数字、点、下划线或连字符，且不能是 `.` 或 `..`。新分支默认为 `flock/<name>`，分支名还须通过 Git 校验。

产物路径和稀疏检出路径都相对于仓库根目录。`validate_relative` 和 `validate_sparse_path` 拒绝绝对路径、空路径段、`.`、`..`、任意大小写的 `.git`、NUL 和换行符。稀疏路径先去掉末尾的斜杠。产物路径禁用反斜杠，Unix 稀疏路径允许字面反斜杠。

可在仓库根目录放置普通文件 `.flock-worktree.toml`。`WorktreeConfig` 启用 `deny_unknown_fields`，未知顶层字段会报错。

```toml
base_ref = "main"
artifact_mode = "cow"

[artifacts]
target = "cow"
dist = "skip"
"out/cache" = "shared"
```

- `base_ref` 优先取创建请求，其次取配置，默认用 `HEAD`。创建时会把 `HEAD` 记为当时的分支名，分离头指针时记为提交 ID。
- `artifact_mode` 指定默认模式。请求中的模式覆盖仓库默认值。`[artifacts]` 可添加目录或逐项覆盖模式，优先级最高。`no_artifacts: true` 关闭整个产物处理步骤。
- 自动发现已有的 `target`、`node_modules`、`.venv`、`venv`、`.next`、`.nuxt`、`.turbo`、`.build`、`.gradle`、`dist`、`apps/*/node_modules` 和 `packages/*/node_modules`。

Flock 逐层确认产物路径是实际目录，递归复制时保留符号链接本身，不跟随其目标。发现的目录不能互相嵌套。源或目标中含 Git 跟踪文件的候选目录按 `skip` 处理。

| 模式 | 新工作区如何使用产物 |
| --- | --- |
| `cow`（默认） | 克隆出可独立写入的目录。无法使用 CoW 时可回退为普通复制。 |
| `symlink` | 创建指向源目录的符号链接。写操作会影响源目录，构建锁也会共享。 |
| `shared` | 仅记录源目录信息，供支持共享的工具直接使用。不会创建副本或链接。 |
| `skip` | 跳过目录，产物记录中的字节数为零。 |

## 检出与磁盘统计

1. Flock 解析基准提交，运行 `git worktree add --no-checkout` 创建关联工作区和新分支。
2. 完整检出时，先用 `git read-tree` 填充目标索引，再根据 `git status --porcelain=v1 -z` 排除源工作区的脏路径。只有干净、已跟踪且文件模式与对象 ID 均匹配目标索引的文件才尝试克隆。缺失、已修改、版本不同或克隆失败的文件由 `git checkout-index` 恢复。随后用 `git update-index -q --refresh` 刷新索引，并用 `git diff-files` 复查和修复克隆期间的改动。
3. 指定 `sparse_paths` 时，源码改由 `git sparse-checkout` 的非锥形模式按字面路径检出文件或目录。两种检出方式都会再按配置处理产物。源码检出不会带入源工作区的未跟踪文件或未提交改动。**产物目录会单独处理，可能包含未跟踪文件**，只需要 Git 内容时请启用 `no_artifacts`。

macOS APFS 使用 `clonefile(2)` 和 `CLONE_NOFOLLOW`。遇到 `EXDEV`、`ENOTSUP`、`EOPNOTSUPP`、`EINVAL` 或 `ENOSYS` 时回退复制，其他错误由克隆函数返回。Linux 对每个普通文件尝试 `FICLONE` reflink（`0x40049409`），失败后逐字节复制。`cow_backend` 可能为 `apfs_clonefile`、`linux_reflink` 或 `fallback_copy`。混合结果中有普通复制，或仅用 Git 检出且未克隆产物时，均报告 `fallback_copy`。
检测到不支持的卷后，`clonefile` 的子目录回退复制不会再次调用失败的系统调用，Linux 仍会对每个普通文件尝试 `FICLONE`（对照 `crates/flock-worktree/src/cow.rs`）。

`disk` 统计工作区内的文件与链接本身，排除目录元数据，不跟随链接。`artifacts` 中的字节数另有口径。`cow` 统计副本，`symlink` 和 `shared` 统计源目录，`skip` 记为零。不要把这些数字再加到 `disk` 上。

- `logical_bytes` 是长度总和。
- Unix（含 macOS）的 `physical_bytes` 按各项的 `blocks() * 512` 累加，共享 extent 可能被重复计入。
- `estimated_saved_bytes` 取 `max(logical_bytes - physical_bytes, 0)`，只能估计稀疏分配带来的差额。即使 CoW 生效也可能为零，无法据此推算独占空间或删除后可回收的空间。

## Wave 2 命令与接口

下表对照规划中的 CLI、MCP 工具 `flock_worktree` 的 `operation` 和 Hub HTTP API。对单个工作区操作时，MCP 的 `id` 和 HTTP 的 `{id}` 都取自 `WorktreeRecord.id`。

| CLI | `operation` | Hub HTTP API | 用途 |
| --- | --- | --- | --- |
| `flock worktree create` | `create` | `POST /api/v1/worktrees` | 从基准提交创建工作区 |
| `flock worktree list` | `list` | `GET /api/v1/worktrees` | 查找工作区及其 ID |
| `flock worktree status` | `status` | `GET /api/v1/worktrees/{id}` | 检查改动、合并状态和磁盘用量 |
| `flock worktree merge` | `merge` | `POST /api/v1/worktrees/{id}/merge` | 将已提交的改动合入目标分支 |
| `flock worktree remove` | `remove` | `DELETE /api/v1/worktrees/{id}` | 移除一个关联工作区 |
| `flock worktree gc` | `gc` | `POST /api/v1/worktrees/gc` | 预览或执行批量清理 |

CLI 规划用 `--json` 输出结构化结果。下表列出常用选项与 MCP 字段，具体命令语法以所用版本的 `flock worktree --help` 为准。

| 操作 | 参数 |
| --- | --- |
| 创建 | 必填 `repo_root` 和 `name`。可用 `--branch`（`branch`）、`--base-ref`（`base_ref`）、`--path`（`path`）、`--sparse`（`sparse_paths` 数组）选择分支和检出范围。 |
| 产物和关联 | `--artifact-mode`（`artifact_mode`）、`--no-artifacts`（`no_artifacts`）、`--room`（`room_id`）、`--goal`（`goal_id`）。创建请求还可带 `session_id`、`ttl_secs`。 |
| 合并 | `into_branch` 指定目标分支，`ff_only` 为真时只允许快进合并。 |
| 移除 | `--keep-branch`（`keep_branch`）保留分支。`--force`（`force`）跳过改动与合并检查，可能丢失工作。 |
| 清理 | 可用 `repo_root` 指定仓库。`--dry-run`（`dry_run`）预览，`--merged-only`（`merged_only`）要求已合并。`--ttl-hours` 用小时，接口的 `ttl_secs` 用秒。 |

例如，先用 `flock worktree gc --dry-run --merged-only --ttl-hours 24` 预览已合并且创建满一天的候选项。对应的 MCP 请求如下。

```json
{
  "operation": "gc",
  "repo_root": "/projects/app",
  "dry_run": true,
  "merged_only": true,
  "ttl_secs": 86400
}
```

[Hub 返回类型](../crates/flock-core/src/types.rs#L792-L966)中的关键字段如下。

- `WorktreeStatusView` 含 `record`、`exists`、`dirty`、`is_merged`、`disk`，以及可选的 `current_branch` 和 `head_oid`。
- `WorktreeMergeResult` 含 `id`、`merged`、`into_branch`、`head_oid` 和 `message`。
- `WorktreeGcResult` 含 `dry_run`、`removed`、`skipped`（每条含 `id`、`path`、`reason`）、`pruned_git_entries` 和 `freed_estimated_bytes`。底层库单列的 `would_remove` 和 `pruned` 不属于这个 Hub 类型。

## 合并和移除

**合并前先提交。** `merge` 只合入已提交的改动。目标分支已检出时，合并会更新该工作区，包括恰好检出目标分支的主工作区。目标有改动或存在 `MERGE_HEAD` 时拒绝合并。未检出的目标使用临时工作区，不切换主工作区的分支。

**移除前先检查状态。** `remove` 只移除 Git 已登记的关联工作区。主工作区和未登记工作区受 `WorktreeError::NotLinked` 保护。`--force` 也不能绕过这项限制或 Git 工作区锁。默认还会执行两项检查。

- `WorktreeError::Dirty` 表示 Git 状态显示未提交的修改、未跟踪文件或未解决的合并冲突。
- `WorktreeError::Unmerged` 表示当前提交尚未合入基准。需要保留分支时使用 `--keep-branch`。它只保留已提交的历史。

**移除或 GC 前，请先完成或中止待处理的合并，并备份需要保留的本地产物。** 这两项操作都不单独检查 `MERGE_HEAD`。Git 状态可能仍显示干净，Git 忽略的文件也可能随工作区一起被删除。

## 预览和执行 GC

先用 `--dry-run` 预览。GC 仅考虑 Flock 管理、路径与分支仍匹配、未锁定且干净的关联工作区。若工作区的 `HEAD` 是基准提交的祖先，或两者是同一提交，便算已合并。因此，**刚创建、没有新提交的干净工作区也可能立即被清理**。

| GC 选项 | 清理条件 |
| --- | --- |
| 默认 | 已合并或 TTL 到期。仅因到期而移除时保留未合并分支。 |
| `--merged-only` | 必须已合并。若设置了 TTL，还必须到期。 |

TTL 从创建时间 `created_at` 起算，本次指定值覆盖创建时的值。实际清理后执行 `git worktree prune`。预览不会移除工作区或修剪 Git 登记项。

## English

If 30 agents build the same Rust project in one `target` directory, they compete for Cargo's build directory lock. Copying the entire build cache 30 times can consume substantial disk space.

Give each parallel task a Git worktree with its own `target`. Flock clones existing build artifacts using copy-on-write (CoW) by default. On supported filesystems, copies initially share data blocks and allocate new blocks as writes diverge. Setting `CARGO_TARGET_DIR` to the same directory for every task reintroduces lock contention.

The Git, filesystem and cleanup behavior below comes from [flock-worktree](../crates/flock-worktree/src). Room Chat, CLI, MCP and HTTP follow the Wave 2 interface design. Availability depends on your installed version.

### Collaborate in Room Chat

Send a `CreateRoomRequest` to `POST /api/v1/rooms`. Include at least one peer other than `human` in `members`. This example uses the optional `title` to name the room and `create_worktree` to create a worktree at the same time. Replace `repo_root` with the root of your local repository.

```json
{
  "title": "Investigate build failure",
  "members": ["chatgpt", "kimi"],
  "create_worktree": {
    "repo_root": "/projects/app",
    "name": "build-check"
  }
}
```

You can also attach an existing worktree with `worktree_id` or set the starting directory for new sessions with `default_cwd`. In this example, `create_worktree` creates one worktree for the room even though it has two members. Give each task a separate worktree if the builds need to run independently.

1. Send “`@kimi` Please reproduce the build failure” to target one peer. Omit `@peer` to broadcast to all room members.
2. The room looks up each recipient in `peer_sessions`. A match resumes that session with `existing`. If there is no prior session and `default_cwd` is set, `new` starts a session in that directory.
3. To quote a message in a reply, set `reply_to` to the original message ID.

### Location and repository settings

The default path is `<repo_parent>/.flock-worktrees/<repo_slug>/<name>`, where `repo_slug` is the repository directory name. The example above puts the checkout for `/projects/app` at `/projects/.flock-worktrees/app/build-check`. This layout normally keeps both on the same volume, as APFS cloning requires. A custom `path` must be outside the repository, must not already exist and cannot contain a `..` component. Crossing volumes can trigger a full copy.

`validate_name` accepts a nonempty `name` containing only ASCII letters, digits, dots, underscores and hyphens. It rejects `.` and `..`. The new branch defaults to `flock/<name>` and must also pass Git's branch name checks.

Artifact and sparse checkout paths are relative to the repository root. `validate_relative` and `validate_sparse_path` reject absolute paths, empty components, `.`, `..`, case-insensitive `.git`, NUL and line breaks. Sparse paths have trailing slashes stripped first. Artifact paths reject backslashes. Unix sparse paths allow literal backslashes.

To set repository defaults, put a regular file named `.flock-worktree.toml` at the repository root. `WorktreeConfig` uses `deny_unknown_fields`, so unknown top-level fields cause an error.

```toml
base_ref = "main"
artifact_mode = "cow"

[artifacts]
target = "cow"
dist = "skip"
"out/cache" = "shared"
```

- Flock takes `base_ref` from the request, then the configuration, then `HEAD`. At creation it records `HEAD` as the current branch name or the commit ID for a detached HEAD.
- The request's `artifact_mode` overrides the repository default. Individual entries in `[artifacts]` add directories or override either default. Set `no_artifacts: true` to disable all artifact handling.
- Discovery looks for existing `target`, `node_modules`, `.venv`, `venv`, `.next`, `.nuxt`, `.turbo`, `.build`, `.gradle`, `dist`, `apps/*/node_modules` and `packages/*/node_modules` directories.

Flock checks for real directories at every level. Recursive copying preserves symlinks without following them. Discovered directories cannot nest inside one another. A candidate containing tracked files in either checkout gets `skip`.

| Mode | Effect in the new worktree |
| --- | --- |
| `cow` (default) | Clone an independently writable directory. A regular copy is the fallback when CoW is unavailable. |
| `symlink` | Link to the source directory. Writes affect the source, and builds share its lock. |
| `shared` | Record the source directory for tools that can use it directly. No copy or link is created. |
| `skip` | Leave the directory alone and record zero artifact bytes. |

### Checkout and disk usage

1. Flock resolves the base commit and runs `git worktree add --no-checkout` to create a linked worktree and a new branch.
2. For a full checkout, `git read-tree` populates the destination index. Flock excludes dirty source paths reported by `git status --porcelain=v1 -z`. It only attempts to clone clean tracked files whose mode and object ID match the destination index. Missing, modified, mismatched or failed paths go through `git checkout-index`. Flock refreshes the index with `git update-index -q --refresh` and uses `git diff-files` to detect and repair changes made during cloning.
3. With `sparse_paths`, Git checks out literal file or directory paths using `git sparse-checkout` in non-cone mode. Artifact processing follows either checkout method. The source checkout excludes untracked files and uncommitted edits. **Artifact directories can contain untracked files.** Set `no_artifacts` if you only want Git content.

On macOS, Flock uses APFS `clonefile(2)` with `CLONE_NOFOLLOW`. The clone function falls back to copying on `EXDEV`, `ENOTSUP`, `EOPNOTSUPP`, `EINVAL` or `ENOSYS` and returns other errors. Linux tries a `FICLONE` reflink (`0x40049409`) per regular file, then copies bytes if it fails. The reported `cow_backend` is `apfs_clonefile`, `linux_reflink` or `fallback_copy`. A mix that includes ordinary copies and a pure Git checkout without filesystem clones both report `fallback_copy`.
After `clonefile` detects an unsupported volume, fallback copies of subdirectories do not repeat the failed system call, while Linux still tries `FICLONE` for every regular file. See `crates/flock-worktree/src/cow.rs`.

The `disk` totals count files and links in the worktree, exclude directory metadata and never follow links. Each entry in `artifacts` measures the copy for `cow`, the source directory for `symlink` and `shared`, or zero bytes for `skip`. Don't add those figures to `disk`.

- `logical_bytes` sums lengths.
- On Unix, including macOS, `physical_bytes` sums `blocks() * 512` per entry and can count shared extents more than once.
- `estimated_saved_bytes` uses `max(logical_bytes - physical_bytes, 0)` to estimate the gap due to sparse allocation. It can be zero even with CoW and cannot tell you how many bytes the worktree owns exclusively or how much space removal will reclaim.

### Wave 2 commands and APIs

The table maps the planned CLI to the `operation` field of the `flock_worktree` MCP tool and the Hub HTTP API. For a single worktree, use `WorktreeRecord.id` as the MCP `id` or the HTTP `{id}`.

| CLI | `operation` | Hub HTTP API | Purpose |
| --- | --- | --- | --- |
| `flock worktree create` | `create` | `POST /api/v1/worktrees` | Create a worktree from a base commit |
| `flock worktree list` | `list` | `GET /api/v1/worktrees` | Find worktrees and their IDs |
| `flock worktree status` | `status` | `GET /api/v1/worktrees/{id}` | Check changes, merge status and disk usage |
| `flock worktree merge` | `merge` | `POST /api/v1/worktrees/{id}/merge` | Merge committed changes into a target branch |
| `flock worktree remove` | `remove` | `DELETE /api/v1/worktrees/{id}` | Remove a linked worktree |
| `flock worktree gc` | `gc` | `POST /api/v1/worktrees/gc` | Preview or run garbage collection |

The planned CLI uses `--json` for structured output. The table pairs common options with MCP fields. Check `flock worktree --help` for syntax in your installed version.

| Operation | Parameters |
| --- | --- |
| Create | Supply `repo_root` and `name`. Choose the branch and checkout scope with `--branch` (`branch`), `--base-ref` (`base_ref`), `--path` (`path`) and `--sparse` (`sparse_paths` array). |
| Artifacts and associations | Use `--artifact-mode` (`artifact_mode`), `--no-artifacts` (`no_artifacts`), `--room` (`room_id`) and `--goal` (`goal_id`). Creation also accepts `session_id` and `ttl_secs`. |
| Merge | Set `into_branch` to choose the target. Set `ff_only` to true to require a fast-forward. |
| Remove | `--keep-branch` (`keep_branch`) preserves the branch. `--force` (`force`) bypasses dirty and ancestry checks and can discard work. |
| Collect | Select a repository with `repo_root`. Preview with `--dry-run` (`dry_run`) or require a merge with `--merged-only` (`merged_only`). `--ttl-hours` takes hours and `ttl_secs` takes seconds. |

For example, `flock worktree gc --dry-run --merged-only --ttl-hours 24` previews merged candidates at least a day old. This MCP request runs the same preview for the example repository.

```json
{
  "operation": "gc",
  "repo_root": "/projects/app",
  "dry_run": true,
  "merged_only": true,
  "ttl_secs": 86400
}
```

The [Hub response types](../crates/flock-core/src/types.rs#L792-L966) expose the following fields.

- `WorktreeStatusView` includes `record`, `exists`, `dirty`, `is_merged`, `disk` and optional `current_branch` and `head_oid`.
- `WorktreeMergeResult` includes `id`, `merged`, `into_branch`, `head_oid` and `message`.
- `WorktreeGcResult` includes `dry_run`, `removed`, `skipped` (each with `id`, `path` and `reason`), `pruned_git_entries` and `freed_estimated_bytes`. The lower-level library's `would_remove` and `pruned` fields are absent from this Hub type.

### Merge and removal

**Commit your work before merging.** `merge` brings in committed changes only. It updates the target branch's checkout, which can be the primary worktree. Flock rejects a dirty target or one with `MERGE_HEAD`. For an inactive target branch, Flock uses a temporary worktree and leaves the primary branch selection intact.

**Check status before removal.** Only Git-registered linked worktrees are eligible for `remove`. Even with `--force`, `WorktreeError::NotLinked` protects the primary and unregistered worktrees, and Git worktree locks still apply. Two additional checks run by default.

- `WorktreeError::Dirty` means Git status shows uncommitted changes, untracked files or unresolved merge conflicts.
- `WorktreeError::Unmerged` means the base history does not include the current commit. Use `--keep-branch` to keep the branch. It preserves only committed history.

**Before removal or GC, finish or abort any pending merge and back up local artifacts you need.** Neither operation checks `MERGE_HEAD` separately. Git status can still look clean, and ignored files can disappear along with the worktree.

### Preview and run garbage collection

Start with `--dry-run`. GC considers only clean, unlocked, Flock-managed linked worktrees whose path and branch still match the record. Git considers the worktree merged if its `HEAD` is an ancestor of the base commit or both point to the same commit. **A new clean worktree with no new commits can qualify immediately.**

| GC options | When a worktree qualifies |
| --- | --- |
| Default | The worktree is merged or its TTL has expired. Expiration alone preserves an unmerged branch. |
| `--merged-only` | The worktree must be merged. Any configured TTL must also have expired. |

Age starts at `created_at`. A TTL supplied for this run overrides the one set at creation. A live run ends with `git worktree prune`. A dry run neither removes worktrees nor prunes Git records.
