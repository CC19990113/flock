import { expect, it } from "vitest";
import { createUpdateLock, failureKind, installTarget, officialRelease, progressView, versionLabel } from "./update";

it("only opens official release pages with an explicit HTTPS authority", () => {
  const base = "https://github.com/CC19990113/flock/releases";
  expect(officialRelease(base + "/tag/v1.2.3-beta.2")).toBe(base + "/tag/v1.2.3-beta.2");
  for (const url of [
    "http://github.com/CC19990113/flock/releases", "https://github.com.example.org/CC19990113/flock/releases",
    "https://host@github.com/CC19990113/flock/releases", base + "/../issues",
    base + "/tag/%2F", base + "/download/v1/file", base + "?next=other", " " + base,
  ]) expect(officialRelease(url)).toBeNull();
});

const info = {
  hasUpdate: true, canInstallInApp: true, currentVersion: "1", latestVersion: "2",
  assetName: "Flock.dmg", releaseUrl: "", downloadUrl: "download", sha256Url: "sums",
};

it("requires a complete target and invalidates confirmation when the asset changes", () => {
  expect(installTarget(info)).toBeTruthy();
  expect(installTarget({ ...info, downloadUrl: "new" })).not.toBe(installTarget(info));
  for (const change of [{ sha256Url: null }, { assetName: "" }, { downloadUrl: null },
    { hasUpdate: false }, { canInstallInApp: false }, { latestVersion: " " }]) {
    expect(installTarget({ ...info, ...change })).toBeNull();
  }
  expect(versionLabel(undefined)).toBe("—");
  expect(versionLabel("v2")).toBe("v2");
});

it("shows determinate progress only for a known download percentage", () => {
  expect(progressView("downloading", 0)).toEqual({ stage: "downloading", percent: 0 });
  expect(progressView("downloading", null).percent).toBeNull();
  expect(progressView("downloading", NaN).percent).toBeNull();
  for (const stage of ["verifying", "installing", "restarting", "opened_installer"]) {
    expect(progressView(stage, 100)).toEqual({ stage, percent: null });
  }
  expect(progressView("other").stage).toBe("unknown");
});

it.each([
  ["Update failed [signature verification]", "signature"],
  ["Gatekeeper rejected the update", "signature"],
  ["SHA-256 checksum mismatch", "digest"],
  ["Failed to fetch SHA256SUMS.txt (connection failed)", "network"],
  ["Release is missing SHA256SUMS.txt", "manifest"],
  ["Failed to create update file (PermissionDenied)", "permission"],
  ["Update failed [helper startup]", "helper"],
  ["Update failed [package preparation]", "other"],
])("classifies %s", (reason, expected) => expect(failureKind(reason)).toBe(expected));

it("locks synchronously, rejects duplicate clicks and ignores a retired completion", () => {
  const lock = createUpdateLock();
  const first = lock.acquire()!;
  expect(lock.acquire()).toBeNull();
  lock.reset();
  const second = lock.acquire()!;
  expect(first.current()).toBe(false);
  expect(first.finish()).toBe(false);
  expect(lock.acquire()).toBeNull();
  expect(second.finish()).toBe(true);
  expect(lock.acquire()).not.toBeNull();
});
