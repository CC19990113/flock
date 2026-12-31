# Flock 写时复制工作区与 Room Chat

[English](#english)

假设 30 个 Agent 并行构建同一个 Rust 项目。共用一个 `target` 目录时，Cargo 会争用构建目录锁。给每个 Agent 完整复制一份已有产物，又会占用大量磁盘空间。

为每个并行任务创建一个 Git worktree，让 Cargo 使用各自的 `target`。Flock 默认用写时复制（CoW）克隆已有产物。在支持 CoW 的文件系统上，副本起初共享数据块，写入时才为改动分配新块。若所有任务都把 `CARGO_TARGET_DIR` 指向同一目录，仍会争用同一把锁。

下文的 Git、文件系统和清理行为来自 [flock-worktree](../crates/flock-worktree/src)。Room Chat、CLI、MCP 和 HTTP 接口均已接入对应模块，具体可用性取决于安装的版本。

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

房间可以用 `create_worktree` 创建一个共享工作区，也可以用 `worktree_id` 关联已有工作区，二者互斥。绑定后，工作区路径优先于请求里的 `default_cwd`。只想指定普通目录时，单独传 `default_cwd`。

1. 发送「`@kimi` 请复现构建失败」只派给指定节点。省略 `@peer` 时默认广播给房间全部成员。
2. 房间按节点查找绑定后产生的 `peer_sessions`。未指定其他会话或目录时，新会话优先使用成员工作区，再使用房间工作区。切换工作区后，旧会话不会自动继承。
3. 引用回复时，将 `reply_to` 设为原消息的 ID，方便其他成员追溯讨论。
通过 HTTP `POST /api/v1/worktrees` 或 MCP 的 `create` 同时传入 `room_id` 和房间成员的正式 `peer_id`，可以为一名成员持久绑定独立的工作区。房间改绑后会清除旧的成员绑定。任务级隔离需要分别创建工作区，并明确分配任务和工作目录。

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

- `base_ref` 优先取创建请求，其次取仓库配置，默认用 `HEAD`。Git 管理目录另存起点 `base_oid` 和本地合并目标 `merge_target`。从提交、标签或远程引用起步时，首次合并请显式指定本地分支 `--into`，成功后将记录该目标。
- `artifact_mode` 指定默认模式。请求中的模式覆盖仓库默认值。`[artifacts]` 可添加目录或逐项覆盖模式，优先级最高。`no_artifacts: true` 关闭整个产物处理步骤。
- Windows 本地 NTFS 目标卷不支持块克隆时，未指定模式的 `target` 默认跳过，避免共享 Cargo 锁。`node_modules`（含自动发现的子目录）和 `.venv` 默认用目录联接（Junction，等同于 `mklink /J`），不复制、不遍历依赖目录，分项字节数记零。这些目录与源仓库共享写入，安装或删除依赖会影响其他工作区。需要隔离时可显式指定 `cow`，需要全新环境时用 `skip` 或 `--no-artifacts`。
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

macOS APFS 使用 `clonefile(2)` 和 `CLONE_NOFOLLOW`。遇到 `EXDEV`、`ENOTSUP`、`EOPNOTSUPP`、`EINVAL` 或 `ENOSYS` 时回退复制，其他错误由克隆函数返回。Linux 对每个普通文件尝试 `FICLONE` reflink（`0x40049409`），失败后逐字节复制。`cow_backend` 可能为 `apfs_clonefile`、`linux_reflink`、`windows_block_clone` 或 `fallback_copy`。混合结果中有普通复制，或仅用 Git 检出且未克隆产物时，均报告 `fallback_copy`。

Windows 在同一个支持块克隆的卷（如 ReFS Dev Drive）内用 `FSCTL_DUPLICATE_EXTENTS_TO_FILE` 克隆整簇，末尾不足一簇的部分单独复制。跨卷或不支持块克隆时回退普通复制。Windows 按 `GetDiskFreeSpaceExW` 返回的当前用户可用空间预检普通复制，已知整目录需复制时先检查总量。空间不会被预留。

检测到不支持的卷后，`clonefile` 的子目录回退复制不会再次调用失败的系统调用，Linux 仍会对每个普通文件尝试 `FICLONE`（对照 `crates/flock-worktree/src/cow.rs`）。

`disk` 统计工作区内的文件与链接本身，排除目录元数据，不跟随链接。`artifacts` 中的字节数另有口径。`cow` 统计副本，显式 `symlink` 和 `shared` 统计源目录，`skip` 记为零。不要把这些数字再加到 `disk` 上。

- `logical_bytes` 是长度总和。
- Unix（含 macOS）的 `physical_bytes` 按各项的 `blocks() * 512` 累加，共享 extent 可能被重复计入。
- `estimated_saved_bytes` 取 `max(logical_bytes - physical_bytes, 0)`，只能估计稀疏分配带来的差额。即使 CoW 生效也可能为零，无法据此推算独占空间或删除后可回收的空间。

列表中的磁盘大小是创建时快照，单个 `status` 会重新统计。Hub GC 对明确识别为 CoW 的工作区不累计可回收字节。回退复制的估计来自创建时的块数，混合复制仍可能高估。Unix 普通复制前会按文件检查可用空间，macOS 整目录克隆回退还会先检查整个目录。空间检查不会预留容量。

## 命令与接口

下表对照 CLI、MCP 工具 `flock_worktree` 的 `operation` 和 Hub HTTP API。单个工作区建议用 `WorktreeRecord.id`，同名查找有歧义时必须用 ID。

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
| 创建 | 必填 `repo_root` 和 `name`。可用 `--branch`（`branch`）、`--base`（`base_ref`）、`--path`（`path`）、`--sparse`（`sparse_paths` 数组）选择分支和检出范围。 |
| 产物和关联 | `--artifact-mode`（`artifact_mode`）、`--no-artifacts`（`no_artifacts`）、`--room`（`room_id`）、`--goal`（`goal_id`）。创建请求还可带 `session_id`、`ttl_secs`。 |
| 合并 | `into_branch` 指定目标分支，`ff_only` 为真时只允许快进合并。 |
| 移除 | `--keep-branch`（`keep_branch`）保留分支。`--force`（`force`）跳过改动与合并检查，可能丢失工作。 |
| 清理 | 可用 `repo_root` 指定仓库。`--dry-run`（`dry_run`）预览，`--merged-only`（`merged_only`）要求已合并。`--ttl-hours` 用小时，接口的 `ttl_secs` 用秒。 |

例如，先用 `flock worktree gc --repo /projects/app --dry-run --merged-only --ttl-hours 24` 预览已合并且创建满一天的候选项。对应的 MCP 请求如下。

```json
{
  "operation": "gc",
  "repo_root": "/projects/app",
  "dry_run": true,
  "merged_only": true,
  "ttl_secs": 86400
}
```

[Hub 返回类型](../crates/flock-core/src/types.rs#L792-L968)中的关键字段如下。

- `WorktreeStatusView` 含 `record`、`exists`、`dirty`、`is_merged`、`disk`，以及可选的 `current_branch` 和 `head_oid`。
- `WorktreeMergeResult` 含 `id`、`merged`、`into_branch`、`head_oid` 和 `message`。
- `WorktreeGcResult` 含 `dry_run`、`removed`、`skipped`（每条含 `id`、`path`、`reason`）、`pruned_git_entries` 和 `freed_estimated_bytes`。底层库单列的 `would_remove` 和 `pruned` 不属于这个 Hub 类型。

## 合并和移除

**合并前先提交。** `merge` 只合入已提交的改动。目标分支已检出时，合并会更新该工作区，包括恰好检出目标分支的主工作区。目标有改动或存在 `MERGE_HEAD` 时拒绝合并。未检出的目标使用临时工作区，不切换主工作区的分支。

**移除前先检查状态。** `remove` 只移除 Git 已登记的关联工作区。主工作区和未登记工作区受 `WorktreeError::NotLinked` 保护。`--force` 也不能绕过这项限制或 Git 工作区锁。默认还会执行两项检查。

- `WorktreeError::Dirty` 表示 Git 状态显示未提交的修改、未跟踪文件或未解决的合并冲突。
- `WorktreeError::Unmerged` 表示当前提交尚未合入基准。`--keep-branch` 只决定是否删除分支，不会跳过未合并检查，也不保留未提交内容。

**移除前请备份需要保留的本地产物。** 默认移除和 GC 会检查未完成的合并、变基等 Git 状态，但忽略文件仍可能随目录删除。强制移除不会越过分支、身份或 Git 锁检查。主仓库丢失且无法验证目录归属时，强制操作只清登记，返回 `removed: false` 和 `record_removed: true`。

## 预览和执行 GC

先用 `--dry-run` 并指定 `--repo`。不限定仓库时，Hub 会检查它登记的全部工作区。仅考虑 Flock 管理、路径和分支匹配、未锁定且干净的关联工作区。独立执行的底层库无法感知 Hub 的运行状态，应通过 Hub、CLI 或 MCP 清理。Hub 会跳过活跃房间、未结束目标、忙碌或等待审批的会话、待派发消息，以及其他受管工作区依赖的父目录。

| GC 选项 | 清理条件 |
| --- | --- |
| 默认 | 已合并且达到 TTL 才清理，无 TTL 时保护 24 小时。未合并工作区仅在显式 TTL 到期后移除目录，保留分支。 |
| `--merged-only` | 必须已合并且达到 TTL，未设置时也保护 24 小时。 |

TTL 从 `created_at` 起算，请求的值覆盖创建值。显式设为 0 表示不等待，仍受占用及 Git 状态保护。预览只列候选项。实际移除成功后才修剪对应仓库的 Git 登记。预览不会锁定状态，两个请求之间的变化可能改变结果。

## English

If 30 agents build the same Rust project in one `target` directory, they compete for Cargo's build directory lock. Copying the entire build cache 30 times can consume substantial disk space.

Give each parallel task a Git worktree with its own `target`. Flock clones existing build artifacts using copy-on-write (CoW) by default. On supported filesystems, copies initially share data blocks and allocate new blocks as writes diverge. Setting `CARGO_TARGET_DIR` to the same directory for every task reintroduces lock contention.

The Git, filesystem and cleanup behavior below comes from [flock-worktree](../crates/flock-worktree/src). Room Chat, CLI, MCP and HTTP interfaces are wired into the corresponding modules; availability depends on your installed version.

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

Choose either `create_worktree` for a new shared checkout or `worktree_id` for an existing one. The bound path takes precedence over `default_cwd`. To bind a separate checkout for a member, pass both `room_id` and the canonical `peer_id` to the HTTP or MCP worktree create operation. Rebinding a room clears previous member bindings.

1. Send “`@kimi` Please reproduce the build failure” to target one peer. Omit `@peer` to broadcast to all room members.
2. Room routing resumes sessions remembered since the binding changed. New sessions inherit the member checkout first, then the room directory, unless the caller explicitly chooses another directory.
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

- Creation takes `base_ref` from the request, repository configuration or `HEAD`, in that order. Git metadata stores a separate origin commit and local merge target. For a commit, tag or remote base, specify a local branch with `--into` on the first merge. A successful merge records that target.
- The request's `artifact_mode` overrides the repository default. Individual entries in `[artifacts]` add directories or override either default. Set `no_artifacts: true` to disable all artifact handling.
- On local Windows NTFS destinations without block cloning, the implicit policy skips `target` to avoid sharing Cargo locks. It creates directory junctions (equivalent to `mklink /J`) for `.venv` and discovered `node_modules` directories. These entries report zero bytes without scanning the source. Installing or removing dependencies through a junction changes the source too. Select `cow` explicitly for isolation or `skip` or `--no-artifacts` for a fresh environment.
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

On macOS, Flock uses APFS `clonefile(2)` with `CLONE_NOFOLLOW`. The clone function falls back to copying on `EXDEV`, `ENOTSUP`, `EOPNOTSUPP`, `EINVAL` or `ENOSYS` and returns other errors. Linux tries a `FICLONE` reflink (`0x40049409`) per regular file, then copies bytes if it fails. The reported `cow_backend` is `apfs_clonefile`, `linux_reflink`, `windows_block_clone` or `fallback_copy`. A mix that includes ordinary copies and a pure Git checkout without filesystem clones both report `fallback_copy`.

Windows uses `FSCTL_DUPLICATE_EXTENTS_TO_FILE` for aligned extents on the same capable volume, including a ReFS Dev Drive. A final partial cluster is copied separately. Cross-volume and unsupported copies use ordinary I/O. Windows checks the caller’s available bytes with `GetDiskFreeSpaceExW` before byte copying, including a whole-tree check for directories known to require a full copy. Space is not reserved.

After `clonefile` detects an unsupported volume, fallback copies of subdirectories do not repeat the failed system call, while Linux still tries `FICLONE` for every regular file. See `crates/flock-worktree/src/cow.rs`.

The `disk` totals count files and links in the worktree, exclude directory metadata and never follow links. Each entry in `artifacts` measures the copy for `cow`, the source directory for explicit `symlink` and `shared`, or zero bytes for `skip`. Don't add those figures to `disk`.

- `logical_bytes` sums lengths.
- On Unix, including macOS, `physical_bytes` sums `blocks() * 512` per entry and can count shared extents more than once.
- `estimated_saved_bytes` uses `max(logical_bytes - physical_bytes, 0)` to estimate the gap due to sparse allocation. It can be zero even with CoW and cannot tell you how many bytes the worktree owns exclusively or how much space removal will reclaim.

List views show the creation-time disk snapshot. Individual status calls measure the live checkout. GC excludes known CoW checkouts from estimated reclaimed bytes. Fallback snapshots can overstate savings in mixed copies. Unix byte copies check file size against available space, and macOS checks the entire directory before a clone fallback. These checks reserve no space.

### Commands and APIs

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
| Create | Supply `repo_root` and `name`. Choose the branch and checkout scope with `--branch` (`branch`), `--base` (`base_ref`), `--path` (`path`) and `--sparse` (`sparse_paths` array). |
| Artifacts and associations | Use `--artifact-mode` (`artifact_mode`), `--no-artifacts` (`no_artifacts`), `--room` (`room_id`) and `--goal` (`goal_id`). Creation also accepts `session_id` and `ttl_secs`. |
| Merge | Set `into_branch` to choose the target. Set `ff_only` to true to require a fast-forward. |
| Remove | `--keep-branch` (`keep_branch`) preserves the branch. `--force` (`force`) bypasses dirty and ancestry checks and can discard work. |
| Collect | Select a repository with `repo_root`. Preview with `--dry-run` (`dry_run`) or require a merge with `--merged-only` (`merged_only`). `--ttl-hours` takes hours and `ttl_secs` takes seconds. |

For example, `flock worktree gc --repo /projects/app --dry-run --merged-only --ttl-hours 24` previews merged candidates at least a day old. This MCP request runs the same preview for the example repository.

```json
{
  "operation": "gc",
  "repo_root": "/projects/app",
  "dry_run": true,
  "merged_only": true,
  "ttl_secs": 86400
}
```

The [Hub response types](../crates/flock-core/src/types.rs#L792-L968) expose the following fields.

- `WorktreeStatusView` includes `record`, `exists`, `dirty`, `is_merged`, `disk` and optional `current_branch` and `head_oid`.
- `WorktreeMergeResult` includes `id`, `merged`, `into_branch`, `head_oid` and `message`.
- `WorktreeGcResult` includes `dry_run`, `removed`, `skipped` (each with `id`, `path` and `reason`), `pruned_git_entries` and `freed_estimated_bytes`. The lower-level library's `would_remove` and `pruned` fields are absent from this Hub type.

### Merge and removal

**Commit your work before merging.** `merge` brings in committed changes only. It updates the target branch's checkout, which can be the primary worktree. Flock rejects a dirty target or one with `MERGE_HEAD`. For an inactive target branch, Flock uses a temporary worktree and leaves the primary branch selection intact.

**Check status before removal.** Only Git-registered linked worktrees are eligible for `remove`. Even with `--force`, `WorktreeError::NotLinked` protects the primary and unregistered worktrees, and Git worktree locks still apply. Two additional checks run by default.

- `WorktreeError::Dirty` means Git status shows uncommitted changes, untracked files or unresolved merge conflicts.
- `WorktreeError::Unmerged` means the base history does not include the current commit. The `--keep-branch` option preserves the branch and still requires a merge for normal manual removal. It preserves only committed history.

**Back up important local artifacts first.** Normal removal and GC check for pending Git operations, including merges and rebases. Ignored files can still disappear with the checkout. A forced removal with a missing parent repository forgets the orphan record and preserves the directory, returning `removed: false` and `record_removed: true`.

### Preview and run garbage collection

Start with `--dry-run` and `--repo`. Without a repository filter, the Hub checks all registered worktrees. GC requires clean, unlocked, managed linked checkouts with matching paths and branches. Hub operations also protect active rooms, unfinished goals, busy sessions, pending approvals and deliveries, and parents of managed checkouts. Standalone engine calls have no Hub activity data.

| GC options | When a worktree qualifies |
| --- | --- |
| Default | A merged checkout must reach its TTL, or 24 hours when no TTL is set. An unmerged checkout requires an explicit expired TTL and keeps its branch. |
| `--merged-only` | Require a merge and an expired TTL. The same 24-hour default applies. |

Age starts at `created_at`. A request TTL overrides the creation value. Zero waives the age requirement. Other protections still apply. Live Hub runs prune repositories after successful removals. Preview takes no lock across requests, so later changes may affect eligibility.
