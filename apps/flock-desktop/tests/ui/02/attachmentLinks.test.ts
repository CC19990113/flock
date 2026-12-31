import { expect, it } from "vitest";
import { api } from "../../../src/api";
import { resolveAttachmentUrl } from "../../../src/features/rooms/timeline/v2/attachmentUtils";

it("allows web downloads and hub files while ignoring unknown protocols", () => {
  expect(resolveAttachmentUrl({ name: "file", uri: "custom:report" })).toBeNull();
  expect(api.attachmentUrl("CUSTOM:report")).toBe("");
  expect(resolveAttachmentUrl({ name: "file", uri: "HTTPS://example.com/docs" })).toBe("HTTPS://example.com/docs");
  expect(resolveAttachmentUrl({ name: "file", uri: "/api/v1/attachments/room/file" }))
    .toMatch(/^https?:\/\/.+\/api\/v1\/attachments\/room\/file/);
});
