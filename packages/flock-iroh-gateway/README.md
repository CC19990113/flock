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
- `FLOCK_SKIP_DOWNLOAD=1` — Skip binary download during `npm install`.
- `FLOCK_IROH_GATEWAY_BIN` — Run a specific local `flock-iroh-gateway` binary instead of downloading.
