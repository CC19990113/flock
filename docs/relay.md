# Flock WSS 盲转发中继

[English](#english)

当两台电脑都无法接收入站连接、网络阻断 UDP，但允许出站 HTTPS WebSocket 时，可以在可达的服务器上运行 `flock relay`。两端都通过 TCP 主动连接中继。无需开启 LAN 监听、向公网暴露本机 Hub、安装 Iroh 或开放 UDP。中继默认关闭，与 Iroh 的 `--iroh-relay-url` 分开配置。

## 部署中继

为中继域名准备受信任的 TLS 证书链和匹配的 PEM 私钥。首次部署在独立的受保护目录生成一份中继访问令牌，重启时复用它。

```sh
umask 077
openssl rand -hex 32 > relay.token
flock relay --cert fullchain.pem --key privkey.pem --token-file relay.token
```

默认监听 `0.0.0.0:443`。没有低端口绑定权限时可加 `--bind 0.0.0.0:8443` 并将公网 TCP 443 转发到该端口，保持 TLS 透传。也可直接使用 `wss://relay.example.com:8443`。更换证书或访问令牌后重启中继。请限制令牌持有者的范围，持有者能使用中继带宽。

## 在两台电脑上配置

1. 将同一份 `relay.token` 通过安全渠道分别放入两台电脑运行 flockd 的 `$FLOCK_HOME`，默认是 `~/.config/flock`。限制文件仅属主可读写。私钥只保留在中继服务器。若使用私有 CA，将其 PEM 根证书放到两端的 `$FLOCK_HOME/relay-ca.pem`，它只替换该中继的默认信任根，证书的主机名和有效期仍需匹配（注意：服务端证书需由该 CA 签发为带匹配域名/IP SAN 与 `serverAuth` 的叶子证书，勿将 `CA:TRUE` 单张自签证书直接复用为服务端证书）。
2. 在两端以本机管理员身份执行以下命令。只填 WSS 源地址，客户端会添加 `/v1/relay`。已有配对且两端使用相同中继时，重连会自动尝试此兜底路径。

```sh
flock federation config --relay-url wss://relay.example.com
flock federation enable
```

3. 新配对时，在 A 执行 `flock federation invite create`，通过安全渠道将一次性连接码交给 B，在 B 执行 `flock federation connect '<完整连接码>'`。链接含配对密钥，默认 10 分钟有效。已有 LAN、外部 URL 或 Iroh 时仍会尝试这些地址。要验证纯中继路径，可在没有外部 URL 的新配置上使用 `--listen loopback --iroh false`。
4. 运行 `flock federation status`，看到 `online=true transport=wss-relay` 表示中继通道已经建立。用 `flock federation test <hub-id>` 验证 RPC。手动添加时可将已配置的 WSS 地址作为 `--hub-url` 或 `--fallback-url`，对应的 `flk_fed_*` 入站令牌需绑定发起方节点 ID。关闭中继用 `flock federation config --clear-relay-url`。仅靠中继的配对会离线，已存的配对信息仍保留。

## 安全和运行边界

- WSS 验证中继身份。中继只接受独立的 64 位十六进制访问令牌。客户端只向本机配置的中继源地址发送该令牌，无重定向。不要把 `admin.token`、`auth.token`、联邦令牌或邀请码当作中继访问令牌。
- 两端从高熵邀请码密钥或按方向签发的联邦令牌分别派生路由标识和 Noise 预共享密钥，使用 `Noise_NNpsk0_25519_ChaChaPoly_SHA256` 建立会话并确认新会话密钥。中继只见到接入令牌、连接 IP、角色、稳定的匿名路由标识、包大小和时序。它仍可关联流量、延迟或丢弃消息。既有直连路径沿用各自的安全属性，配置中继不会为普通 HTTP 链路加密。
- 中继只在内存中配对，不存储离线消息，无管理 API。每个已绑定节点的入站令牌和每个有效邀请码会占用一条等待或已连接的 WSS。每个路由最多一对连接，单进程上限 512 条连接，单条加密记录最多 65,535 字节。两端自动分片，联邦帧上限 16 MiB，配对消息上限 64 KiB。连接失败会退避重试。中继断开后不保证重放在途操作。
- 如果连接失败，检查两端域名、端口、证书、访问令牌和设备时间是否正确，网络是否允许 WebSocket Upgrade。中继客户端直接连接目标主机，未实现显式 HTTP CONNECT 代理。中继没有权限授予能力，原有令牌授权范围和工作区投影默认关闭策略不变。

## English

Run the server with a trusted certificate chain and matching PEM key. Generate a separate relay access token **once** in a protected directory.

```sh
umask 077
openssl rand -hex 32 > relay.token
flock relay --cert fullchain.pem --key privkey.pem --token-file relay.token
```

The server listens on TCP 443 by default. Use `--bind 0.0.0.0:8443` with TCP passthrough if low ports are restricted. Restart after rotating credentials. Keep the private key on the server. Securely copy only the relay access token to `$FLOCK_HOME/relay.token` on both hubs (default `~/.config/flock/relay.token`, owner only). For a private CA, install its root certificate as `relay-ca.pem` alongside the token. This replaces public roots for the relay only. TLS hostname verification stays enabled (issue a separate leaf cert with matching hostname/IP SAN and `serverAuth` EKU rather than reusing a `CA:TRUE` self-signed cert as the server leaf).

On both hubs run `flock federation config --relay-url wss://relay.example.com` and `flock federation enable`. Specify only the WSS origin. Both hubs dial out to `/v1/relay` and need WebSocket Upgrade support. No inbound hub port, UDP or Iroh is required. Explicit HTTP CONNECT proxies are unsupported. Existing pairs can fall back automatically. To pair new hubs use `flock federation invite create` on A and `flock federation connect '<invite-code>'` on B. Share the code privately. For a relay-only setup use loopback mode with Iroh disabled and no external URL. Check `flock federation status` for `online=true transport=wss-relay` and run `flock federation test <hub-id>`. Disable with `flock federation config --clear-relay-url`.

WSS authenticates the server. The relay uses an independent 64-hex-digit access token and only receives routing metadata and opaque records. Each pair uses the invite secret or a node-bound federation token to authenticate a fresh Noise session. The relay can observe IPs, roles, stable route IDs, timing and lengths, and can disrupt traffic. Direct HTTP and Iroh candidates retain their existing security properties. The relay keeps no offline queue. Each bound inbound token and live invite uses a connection. The limit is 512 sockets per server, one pair per route, 65,535 bytes per encrypted record and 16 MiB per reassembled federation frame.
