# Known limitations and rollback

Run the commands below from `adapters/windows-agent-bridge/` on Windows. The results describe the [verification host](inventory.md).

## What remains unverified

| Component | Verified here | Limit or next private decision |
| --- | --- | --- |
| Flock 0.3.6 | GET health, loopback binding and PID ownership | The isolated roster request returned 401. No authenticated peer configuration, federation state or room contents were read. |
| OMP 19.8.15 | Version, help, confinement flags and a real ACP v1 handshake | JSON print and RPC exited 1 with `No default model` (`NO_MODEL`). The isolated home has no user model login. Session resumption and model replies were tested at the contract level only. |
| Pi | Bounded installation and interface discovery | No runnable standalone command was found (`INTERFACE_UNVERIFIED`). A profile and an incomplete npm directory do not provide a usable interface. |
| Hermes | Read-only detection produced `NOT_INSTALLED` | Hermes was not installed and was not downloaded. The module is limited to detection and the adapter interface. |
| Local MCP | A real child stdio exchange, inventory and health tool | No Flock gateway registration, native agent roster entry or live task dispatch occurred. |
| ngrok | MSIX CLI version, existing automatic service, v3 configuration and policy validation | The local API returned `ECONNREFUSED` on port 4040. The service executable, account, deployment files and public hostname were not assumed. |
| HTTPS and CloudPull | Restricted templates, local validation and fixture-based network tests | No external health request, authenticated federation, delivery, acknowledgment, enrollment or service deployment was performed. |

The bridge cannot supply private model access. If an already-approved, credential-free local model service is later available to OMP, rerun `smoke omp`. Do not redirect the child to a live user profile. The current OMP installation auto-detects certain local engines. No engine was started or configured here.

Discovery is a point-in-time snapshot. PIDs and process counts can change as existing work continues. Installation detection is bounded to known paths and names. No search of arbitrary drives, process command lines or session histories was performed. The bridge assumes trusted local binaries and a user-controlled workspace. Its private profile is a separation mechanism, not an operating-system sandbox.

## Error guide

| Code or state | Meaning |
| --- | --- |
| `CONFIG_INVALID` or `URL_INVALID` | Fix the public configuration against the template. Remove unknown fields. Keep all privilege defaults and supply only an accepted HTTPS origin. |
| `DISABLED` or `NOT_INSTALLED` | That module cannot run. Disabled modules are excluded from calls. Detection-only absence is never a successful task. |
| `INTERFACE_UNVERIFIED` | A marker exists but a compatible executable and its required isolation flags are unproven. |
| `NO_MODEL` or `LOGIN_REQUIRED` | Stop the task. Handle any authorized model access privately outside the bridge. Never copy account files into scratch or config. |
| `UNSAFE_BIND` or `HEALTH_UNVERIFIED` | Verify the loopback-only owner and health response. Do not open an inbound firewall rule, rebind Flock or bypass certificate checks. |
| `PORT_CONFLICT` or `ECONNREFUSED` | Check the service and socket owner. Do not terminate or replace a running agent. |
| `PROCESS_TIMEOUT`, `OUTPUT_LIMIT` or `PROTOCOL_ERROR` | Only the bridge-owned child is stopped. Review supported versions and the fixed output limits. |
| `ALREADY_EXISTS` or `CONFIG_BUSY` | Existing review files are protected. For a stale lock, first confirm every bridge config edit has stopped. Preserve any user-owned files. |

## Roll back this project

1. Run `.\scripts\flock-bridge.cmd rollback-plan`. Cancel only the currently open bridge command, or disconnect a specifically registered bridge MCP server after confirming its identity. No system installation is required to run the bridge.
2. To turn off one module, run for example `.\scripts\flock-bridge.cmd disable omp`. This has no effect on running Tern. For a complete shutdown, stop invoking the bridge and disable any manual registration. Restoring template defaults re-enables discovery.
3. To restore the original bridge settings, archive only `config/flock-bridge.local.json` under an approved workspace directory after review. The template remains the fallback. If a previous local file existed, restore the reviewed earlier copy instead. No other application config should be changed.
4. Review `state/plans/ngrok-endpoint.yml` and `state/plans/cloud-peer.review.json` before archiving or removing them. Plans do not change a running service by themselves. Never remove a file another process has begun using.
5. `state/runtime.json` is disposable. Keep `state/dev-checkpoint.json` and the verification report for the evidence trail. The bridge normally cleans only its freshly created `state/scratch/run-*` directory. If interrupted, confirm the exact run has ended, the directory belongs to this project and it contains no junctions before handling it. Avoid automated wildcard cleanup.
6. Leave tracked files in place when retiring the bridge in a shared checkout. Review the [project map](../README.md#project-map) before removing any local artifacts. Preserve unrelated files, user profiles and pre-existing programs. No dependency uninstall is needed.

## If you later deploy the endpoint manually

The following recovery actions apply only to resources created or changed for a separately approved deployment. None is required by the work recorded here.

- Pause new traffic at the dedicated, verified endpoint first. If the service is shared, coordinate with its owner. Do not stop, reinstall, uninstall or replace the existing service on this host.
- Remove only the new room consent using the private Flock UI or the reviewed syntax `flock rooms cloud-opt-in <ROOM_ID> <PEER_ID> --off`. Revoke just the new bound grant privately, then remove only the new CloudPull member. Do not reset unrelated members, rooms or federation settings.
- Restore only the external URL and other settings whose prior values you recorded privately. Confirm no newer changes would be lost. Retain loopback-only operation and restrictive permissions. Never hand-edit the live peer file.
- For an independently created, fully dedicated standalone ngrok service, its administrator may review `ngrok service stop` followed by `ngrok service uninstall`. These commands affect the service on that machine. Verify ownership before either action. They are not part of the bridge's executable code.
- Disable or remove only the manually added MCP server. Avoid a broad Flock rollback, bulk adoption, global pause, service restart or credential rotation unrelated to this project.
- Re-run `health` and `status`. Confirm the same intended Flock listener is healthy at `127.0.0.1:47200` and the pre-existing ngrok service remains under its original management.

See the [inventory](inventory.md), [verification record](verification-report.md) and [ngrok troubleshooting table](ngrok-guide.md#troubleshooting) for baseline evidence.
