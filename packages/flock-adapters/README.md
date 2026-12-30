# Flock 按需适配器

默认构建的 Hub 和 CLI 可以在没有适配器时启动。每个 npm 包只包含对应的本机工作进程和必要资源，使用私有标准输入输出协议 1。客户端软件仍需自行安装。当前包仅供本地验证，尚未发布到 npm。

## 只使用 Pi

在仓库根目录执行下列命令。打包脚本读取仓库的版本号，下面的示例对应 0.4.0。

```sh
cargo build --locked -p flock-cli -p flock-adapter-pi
FLOCK_PACK_DEBUG=1 node packages/flock-adapters/pack.mjs pi
target/debug/flock adapters install pi --from target/adapter-packs/flock-hub-adapter-pi-0.4.0.tgz
target/debug/flock adapters list
target/debug/flock detect
target/debug/flock apply pi --dry-run
```

安装完成后重启正在运行的 Hub。只在需要修改客户端集成配置时单独运行 `flock apply pi`。包安装不会自动修改客户端配置。升级旧版时，按需安装已有客户端对应的包，原有配置、历史和 Peer ID 继续使用。需要全内置版本时可执行 `cargo build --locked -p flock-cli --features bundled-adapters`。

### 直接用 npm

选择直接安装时，先按上面的前两条命令构建和打包，跳过托管安装。默认发现目录是 `$FLOCK_HOME/adapters/node_modules/@flock-hub/`。未指定 FLOCK_HOME 时使用用户主目录下的 `.config/flock`。自定义安装位置时，CLI 和 Hub 应使用同一绝对路径的 `FLOCK_ADAPTER_PREFIX`。只安装可信来源的包，工作进程拥有当前用户的文件访问权限。Hub 不会自动搜索项目目录或下载缺失的包。

```sh
export FLOCK_ADAPTER_PREFIX="${FLOCK_HOME:-$HOME/.config/flock}/adapters"
npm install --prefix "$FLOCK_ADAPTER_PREFIX" --ignore-scripts ./target/adapter-packs/flock-hub-adapter-pi-0.4.0.tgz
target/debug/flock adapters list
```

重启 Hub 后即可使用。移除时执行 `npm uninstall --prefix "$FLOCK_ADAPTER_PREFIX" @flock-hub/adapter-pi`，然后重启 Hub。正式发布后可将本地归档路径换成对应版本的包名，或使用 `flock adapters install pi` 安装与 CLI 同版本的包。

### 托管安装

- `flock adapters list` 显示安装状态、版本和恢复提示。加全局选项 `--json` 可查看 Peer、历史来源和运行时能力。此命令会启动已安装的工作进程验证握手。
- `flock adapters install pi --from <包.tgz>` 在新的独立目录安装并验证包名、协议、版本和身份。成功后原子切换，失败时保留旧版。再次安装即可升级。使用 `flock adapters rollback pi` 切回上一版。安装、启用或回退时只启动一次候选进程，允许 15 秒完成握手。Hub 启动和 `adapters list` 仍为每个进程等待最多 5 秒的握手响应。
- `flock adapters disable pi` 和 `flock adapters enable pi` 只切换启用状态。安装、升级、切换或卸载后重启 Hub 以刷新注册表。运行期间卸载会拒绝新请求，已派发的请求仍可返回或取消。关闭 Hub 时未完成的工作可能中断。
- `flock adapters uninstall pi` 仅移除托管版本。若还需撤销客户端集成，请在卸载前单独执行 `flock rollback pi`。删除正在被 DSH 引用的目录前，先撤销其集成。
- 版本不匹配或启动失败时查看 `flock adapters list`，安装正确平台的包。派发后若工作进程退出、回执超时或结果无法解析，Hub 队列会标记失败并停止自动重试。任务可能已经执行，重新派发前先核对客户端历史。后续调用可重新启动进程。

## 兼容清单

包名前缀统一为 `@flock-hub/adapter-`。每项提供安装检测、运行时、MCP 与技能资产、SessionGraph 接口。十个包均在 macOS arm64 和 Rosetta x86_64 通过离线安装、身份握手和注册检查。两种架构均验证了仓库外默认目录安装、损坏包隔离，以及真实 Pi 离线接收消息和取消任务。能力来自各工作进程声明，GUI 支持不代表可以直接向 GUI 注入消息。

| 包后缀 | Peer | 历史来源 | GUI | CLI | 额外验证 |
| --- | --- | --- | --- | --- | --- |
| pi | pi | pi | 否 | 是 | 真实 Pi 离线接收、会话 ID 和取消，模拟回包、历史解析、慢启动升级、卸载与回执丢失 |
| antigravity | antigravity | antigravity | 是 | 是 | 跨进程等待收件箱和唤醒 |
| dsh | dsh | dsh | 是 | 否 | WebSocket 会话查询和取消，已链接版本保护和回退，安装目标 dsh_desktop |
| codex | chatgpt | chatgpt | 是 | 是 | 模拟 app-server 收到房间拒绝审批的决定 |
| codebuddy | codebuddy_cn | codebuddy | 是 | 是 | CN 身份映射 |
| claude | claude | claude | 是 | 是 | 注册检查 |
| grok | grok | grok | 是 | 是 | 注册检查 |
| kimi | kimi | kimi | 否 | 是 | 与 Pi 独立卸载、故障隔离 |
| qoder | qoder | qoder | 是 | 是 | 注册检查 |
| zcode | zcode | zcode | 是 | 是 | 注册检查 |

## 开发验证

需要 Rust、Node、npm。DSH 使用已有的 `lib` 和锁文件对应的 `node_modules/ws`。可通过 `FLOCK_PACK_WS` 指定该目录。Antigravity 的脚本和资源只进入自己的包。默认按当前 Node 平台打包。同一 npm 名称和版本只能发布一次，多个目标可合入同一个适配器的归档。

```sh
cargo build --locked -p 'flock-adapter-*'
node --test packages/flock-adapters/pack.test.mjs
FLOCK_PACK_DEBUG=1 node packages/flock-adapters/pack.mjs
node packages/flock-adapters/test.mjs
cargo test --locked -p flock-hub --test optional_adapters
cargo test --locked -p flock-adapter-pi --test pi_adapter_tests layout_
cargo check --locked --tests -p flock-hub -p flock-cli
cargo check --locked --tests -p flock-hub -p flock-cli --features bundled-adapters
cargo test --locked -p flock-hub --features bundled-adapters --test hub_tests hub_wires_
cargo tree --locked -p flock-hub -e normal
cargo tree --locked -p flock-cli -e normal
```

省略 `FLOCK_PACK_DEBUG` 时使用 release。可通过 `FLOCK_PACK_BIN` 覆盖 native 输入目录，`FLOCK_PACK_DIR` 覆盖归档输出目录。显式指定 `FLOCK_PACK_TARGETS` 时用逗号分隔，除 native 外从 `$CARGO_TARGET_DIR/<Rust 目标>/<debug 或 release>` 读取，每个目标必须已编译。默认 CARGO_TARGET_DIR 为仓库的 target。以下示例适用于 Apple Silicon 和 Rosetta，先完成上面的本机构建。

```sh
cargo build --locked --target x86_64-apple-darwin -p 'flock-adapter-*'
export FLOCK_PACK_DIR="$PWD/target/adapter-packs-macos"
FLOCK_PACK_TARGETS=native,x86_64-apple-darwin FLOCK_PACK_DEBUG=1 node packages/flock-adapters/pack.mjs
# 可选，装有 Pi 时加入真实 CLI 的离线用例
export FLOCK_TEST_PI="$(command -v pi)"
node packages/flock-adapters/test.mjs
CARGO_BUILD_TARGET=x86_64-apple-darwin node packages/flock-adapters/test.mjs
```

测试在临时 HOME 中离线安装，使用本机回环连接，无需真实账号。Unix 上默认用脚本模拟 Pi，设置 `FLOCK_TEST_PI` 后会额外运行真实 Pi CLI 的离线用例。Pi 1.12.0 通过临时输入扩展处理测试消息，跳过模型推理。`optional_adapters` 中标为忽略的用例由 Node 在装好对应包后单独执行。Windows 和 Linux 已验证归档文件布局，尚未实机运行。Windows 跳过依赖 Unix 脚本的用例。
