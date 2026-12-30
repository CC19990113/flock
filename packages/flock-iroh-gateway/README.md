# @flock-hub/iroh-gateway

Optional standalone **Iroh P2P federation gateway** sidecar binary for **Flock**.

## Install

```bash
npm install -g @flock-hub/iroh-gateway
# or run without global install
npx @flock-hub/iroh-gateway --version
```

## Environment Variables

- `FLOCK_IROH_GATEWAY_DOWNLOAD_BASE_URL` / `FLOCK_DOWNLOAD_BASE_URL` — Custom mirror URL for release binaries and `SHA256SUMS*.txt`.
- `FLOCK_ALLOW_LATEST_FALLBACK=1` — Explicitly allow a different GitHub release if the package tag is unavailable. Off by default; does not affect custom mirrors.
- `FLOCK_STRICT_POSTINSTALL=1` — Fail installation on download errors instead of retrying on first run.
- `FLOCK_SKIP_DOWNLOAD=1` — Skip binary download during `npm install`.
- `FLOCK_IROH_GATEWAY_BIN` — Run a specific local `flock-iroh-gateway` binary instead of downloading.
