# Flock over ngrok on Windows

This guide prepares a restricted HTTPS entry point to local Flock. You control the account, Windows service, Flock identity and room consent. The bridge prepares review files and runs explicit checks. It never reads the existing ngrok config, manipulates a service, claims a domain or changes a peer.

**On the verification host** — The MSIX CLI reports 3.39.11. A Windows service called `ngrok` was already running in automatic mode. Port 4040 refused a connection. Leave the running service intact. First identify its administrator, Windows identity, intended configuration and existing endpoints privately. No step below authorizes disrupting them.

## 1. Check the local host

Start in the repository root in Windows PowerShell with Node.js 24 on `PATH`. Keep the adapter as the working directory for the remaining commands.

```powershell
Set-Location -LiteralPath '.\adapters\windows-agent-bridge'
.\scripts\flock-bridge.cmd health --json
.\scripts\flock-bridge.cmd status ngrok --json
.\scripts\flock-bridge.cmd ngrok-wizard --dry-run
```

Expect one Flock listener on `127.0.0.1:47200`, a matching process ID and HTTP 200 on `GET /healthz`. Stop if the listener is exposed on any other address, the PID differs or Flock is paused. Do not wake or restart the daemon. The ngrok API is a separate listener. A running service and an unavailable local API can coexist.

Double-click `scripts\flock-bridge.cmd` to use the guided write flow. It pauses for private work, accepts only the public URL as text input and asks before writing the two files. Enter acknowledges a step. Q pauses at a confirmation. A blank URL pauses at domain selection. In a noninteractive terminal, use the explicit commands below. Keep `--dry-run` and `--write` separate.

## 2. Sign up and confirm the static name

1. **Pause for private setup.** Open [signup](https://dashboard.ngrok.com/signup) or [login](https://dashboard.ngrok.com/login) in a private browser session. Finish verification there. No browser session details belong in the bridge.
2. Open [Domains](https://dashboard.ngrok.com/domains). Use the existing dev domain or finish the dashboard's claim step if offered. On the current free plan, ngrok assigns one fixed dev domain. It survives agent restarts. The free name is generally chosen by ngrok. [Free plan limits](https://ngrok.com/docs/pricing-limits/free-plan-limits) and [domain guide](https://ngrok.com/docs/gateway/domains)
3. Copy only the public origin. Use `https://`, a single lowercase DNS label and a supported ngrok suffix. The bridge accepts `ngrok-free.app`, `ngrok-free.dev`, `ngrok.app` and `ngrok.dev`. It rejects paths, trailing slashes, ports, query strings, user info, redirects, arbitrary domains and IP literals. Possession of a well-formed string does not prove ownership.
4. Set the public variable in your terminal. Replace this example before use. Do not contact an example host.

```powershell
$publicOrigin = 'https://your-assigned-name.ngrok-free.app'
.\scripts\flock-bridge.cmd ngrok-wizard --url $publicOrigin --dry-run
```

## 3. Keep Authtoken setup private

**Pause for private setup.** If an approved ngrok agent already has valid access, keep that setup unchanged. For new access, use [ngrok's official CLI guidance](https://ngrok.com/docs/gateway/agent/cli) for `ngrok config add-authtoken` in a separate private, non-recorded environment, or a Windows-protected credential workflow maintained by your administrator. This guide deliberately contains no command taking a private value.

- Never enter a value into the wizard, chat, bridge settings, script, project file, logs, shell history or screen recordings. Avoid commands exposing sensitive arguments to shared process listings. Use a protected provisioning method if you cannot ensure a private session.
- The normal CLI workflow writes a private ngrok config. Protect it with restrictive Windows ACLs, outside the repository. Keep it separate from the endpoint definition. An interactive user's protected store may be unavailable to a Windows service running under another identity.
- The default standalone path is usually `%LOCALAPPDATA%\ngrok\ngrok.yml`. A packaged application may redirect writes into `%LOCALAPPDATA%\Packages\<package-family>\LocalCache\Local\ngrok\`. An explicit service `--config` can differ from both. Check the path privately under the intended Windows identity. Do not copy or display the file. [ngrok v3 config](https://ngrok.com/docs/gateway/agent/config/v3) and [Microsoft's virtualization notes](https://learn.microsoft.com/en-us/windows/uwp/porting/desktop-to-uwp-behind-the-scenes)
- The bridge invokes `ngrok config check` only against its own fresh, credential-free endpoint file with an explicit path. A successful result says nothing about account authorization.

## 4. Generate and inspect the endpoint

```powershell
.\scripts\flock-bridge.cmd ngrok-wizard --url $publicOrigin --write
```

The scripted command creates two new files only after local Flock health and native endpoint validation succeed. It makes no public request. The review bundle stays non-deployable even after a successful health check. Existing files cause `ALREADY_EXISTS`. Inspect and archive your previous plans separately before regenerating. If one file already exists, a newly created first file can remain. Use the standalone `cloud-bundle` command for a missing second file.

| File | Purpose |
| --- | --- |
| `state/plans/ngrok-endpoint.yml` | Public v3 endpoint, upstream `http://127.0.0.1:47200`, inspection database off, Agent API bound to `127.0.0.1:4040` |
| `state/plans/cloud-peer.review.json` | Review-only Flock URL, CloudPull identity, caller restriction, two scopes, routes and rollback notes |

The traffic policy answers all other requests with 404. It preserves the public Host. Do not rewrite Host to localhost, publish the local inspection API, open port 47200 in the firewall or remove the deny rule. The public health response reveals version, process ID and pause state. Review that exposure before starting any endpoint. For additional access controls review your organization's edge policy separately. [ngrok custom response action](https://ngrok.com/docs/gateway/traffic-policy/actions/custom-response)

| Public method | Exact path | Reason |
| --- | --- | --- |
| GET | `/healthz` | Compare with local health |
| GET | `/api/v1/federation/inbox` | CloudPull lease for the bound peer |
| POST | `/api/v1/federation/inbox/ack` | Acknowledge accepted work |
| POST | `/api/v1/federation/reply` | Restricted reply to an existing opted-in room |

The policy excludes the local UI, MCP, dispatch, general room history and administrative routes. Flock still enforces identity and authorization for cloud operations. Do not send public test prompts or private headers in a diagnostic command.

## 5. Review the Windows background service

Use read-only checks first.

```powershell
Get-Service -Name ngrok -ErrorAction SilentlyContinue | Select-Object Name, Status, StartType
Get-Process -Name ngrok -ErrorAction SilentlyContinue | Select-Object Id, ProcessName
Get-NetTCPConnection -State Listen | Where-Object { $_.LocalPort -in @(4040,47200) } |
    Select-Object LocalAddress, LocalPort, OwningProcess
```

- **Existing service or process** — Do not install, stop, restart, kill or run another instance. Ask its owner to review any planned change. If the WindowsApps CLI and service differ, the service's actual installation controls the configuration. Never assume a CLI version identifies the running service.
- **MSIX only** — A user-scoped alias may resolve differently in the service account and may move with package upgrades. Review the supported package workflow. Avoid pointing a service at a user alias or a directory that may move.
- **New standalone service only** — An administrator must confirm that no prior service or process exists, the stable executable is appropriate, both files are protected from unauthorized writes, and only the intended endpoint is configured. Service mode starts **all** configured endpoints. Keep the binary and config at stable approved locations. A service must not load a privileged configuration from a user-writable project directory. [Windows service behavior](https://ngrok.com/docs/gateway/agent/service)

For a separately approved standalone service, the helper presents the following **review-only** commands. These are path placeholders, never account values. The first file is a private base with no endpoints. The second is the reviewed public endpoint definition deployed under proper ACLs. Confirm the standalone binary's `service --help` supports multiple config files. Under v3, later lists replace earlier lists. Do not merge with another service's routes. [Config merging](https://ngrok.com/docs/gateway/agent/config/v3)

```text
ngrok.exe service install --config "<absolute-private-base.yml>,<absolute-reviewed-endpoint.yml>"
ngrok.exe service start
```

No bridge command executes those lines. On the surveyed host the helper returns `preserve_running_service`.

## 6. Verify the local and static HTTPS URLs

### Flock v0.4.0 federation preflight

Before activating an endpoint or testing CloudPull, review these settings with the Flock administrator in the local console.

- Obtain explicit administrator approval for inbound federation. Confirm federation is enabled. The proposed `federation config` command in the review file neither enables federation nor runs automatically.
- Keep the only Flock listener on `127.0.0.1:47200` (`--listen loopback`). Stop if it binds to a LAN or wildcard address.
- Match the assigned HTTPS origin to `external_url` and check the exact public Host against the existing allowed hosts. Coordinate before changing a shared URL or host list. Keep unrestricted tunnel hosts, remote command verification, workspace projection, unbound identities and LAN discovery/pairing off.

Flock rejects an unapproved external Host even when local health succeeds. After the administrator approves and activates the endpoint, check both URLs.

```powershell
.\scripts\flock-bridge.cmd health
.\scripts\flock-bridge.cmd verify-https --url $publicOrigin --json
```

The second command is an explicit external request. It first validates local Flock. It then sends a single GET to the chosen origin's `/healthz` using public IPv4 resolution, certificate and hostname checks, bounded response size and an eight-second deadline. No redirects, account data or browser cookies are used. A pass requires HTTP 200, JSON, `ok=true` and matching version, PID and pause state. This checks routing consistency. It cannot establish CloudPull authorization or prove domain ownership. The optional wizard flag `--check-https` performs the same comparison. It cannot be combined with `--dry-run`.

## 7. Review the Cloud Peer onboarding plan

```powershell
.\scripts\flock-bridge.cmd cloud-bundle --url $publicOrigin --dry-run
```

If the wizard did not create a review bundle, replace `--dry-run` with `--write` in this command. Passing both flags returns `INVALID_ARGUMENT`. Keep the review file in the workspace. It cannot enroll a peer.

1. Complete the [federation preflight](#flock-v040-federation-preflight). Confirm the local agent receiving replies already has a resumable session in the approved room. Check that local peer's own permissions. For reuse only, require `allow_reuse_session=true` and `allow_new_session=false` to prevent fallback to a fresh session.
2. Use a new, unique CloudPull peer and matching node ID. The proposed `flock-bridge-cloud` must not collide with an existing member. Replace the caller placeholder with one approved local peer. The cloud peer's reuse-only settings apply to that peer alone. Keep `can_be_called` and `can_initiate` enabled for the request and reply, with no permission skipping or tool escalation. The template allows two autonomous hops, one for the local agent's request and one for the cloud reply. The public grant and policy exclude general dispatch.
3. **Pause for private setup.** Privately issue and bind a dedicated grant to that node using only `cloud:inbox` and `cloud:reply`. The broader cloud-peer preset includes other permissions. Do not request dispatch, room browsing, MCP, skills or workspace access. If a convenient UI automatically issues broader access, stop and choose a scoped flow. Never print grant material in a shared CLI. [Flock Cloud Bridge](https://github.com/CC19990113/flock/blob/v0.3.6/docs/cloud-bridge.md)
4. Opt in only one approved, existing test room. The native syntax available for private review is `flock rooms cloud-opt-in <ROOM_ID> <PEER_ID>`. The bridge does not run it. Keep existing rooms and sensitive work out of the test.
5. After separate authorization, a host-initiated test may use inbox polling, acknowledgment and reply in the same opted-in session. A client that requires discovery or proactive dispatch is incompatible with this restricted profile. Do not silently grant more access. [CloudPull protocol](https://github.com/CC19990113/flock/blob/v0.3.6/adapters/cloud-peer-flock/SKILL.md)

## Troubleshooting

| Symptom | Safe next check |
| --- | --- |
| Service running, 4040 refused | The inspection address may differ or be disabled. Confirm identity and ownership privately. Do not start another agent. |
| Port already in use | Compare the owning PID to Flock or ngrok. A foreign process or wildcard binding blocks the bridge. Do not stop the owner. |
| Different config after sign-in | Compare the standalone path, packaged LocalCache and service account. Use explicit paths in the approved deployment. |
| Authentication errors | Pause. Check the intended account and private provisioning with the official dashboard. Share only a non-sensitive error code. Never dump config, headers or environment. |
| HTTPS 403 | Check exact Host, allowed external origin, inbound federation settings and identity binding. Keep blanket host access disabled. |
| HTTPS 404, HTML or redirect | Check the assigned hostname, GET method, deny rule and upstream. Browser interstitials are not successful health probes. |
| 502 or upstream unavailable | Check local `health` and the exact upstream. Check approved outbound connectivity and Windows firewall restrictions. Never expose the Flock port on the LAN. |
| Health succeeds but inbox fails | Health checks carry no grant. Privately confirm narrow scopes, bound node ID, existing session, caller allowlist and room consent. |
| Plan already exists | Preserve it. Review differences manually or archive only the previous bridge plan. Never overwrite a private service config. |

See [rollback and limitations](known-limitations-and-rollback.md) before making any reversible manual change.
