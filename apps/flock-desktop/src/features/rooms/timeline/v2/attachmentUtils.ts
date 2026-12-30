import { api } from "@/api";
import type { Attachment } from "@/types";

const IMAGE_EXTENSIONS = /\.(?:png|jpe?g|webp|gif|svg|bmp|avif|ico)(?:[?#].*)?$/i;

export type AttachmentWithMeta = Attachment & {
  id?: string | null;
  url?: string | null;
  preview_url?: string | null;
  size?: number | null;
  size_bytes?: number | null;
};

export function isImageAttachment(attachment: AttachmentWithMeta): boolean {
  const mime = attachment.mime_type?.trim().toLowerCase() ?? "";
  if (mime.startsWith("image/")) return true;
  if (IMAGE_EXTENSIONS.test(attachment.name ?? "")) return true;
  if (attachment.uri && /^data:image\//i.test(attachment.uri)) return true;
  if (attachment.preview_url && /^data:image\//i.test(attachment.preview_url)) {
    return true;
  }
  return false;
}

/**
 * Resolve a safe display/download URL for an attachment.
 * Routes relative hub paths/URIs through `api.attachmentUrl(...)` so hub base
 * URL and auth query parameters are attached consistently.
 */
export function resolveAttachmentUrl(
  attachment: AttachmentWithMeta,
): string | null {
  const candidate =
    attachment.preview_url?.trim() ||
    attachment.url?.trim() ||
    attachment.uri?.trim() ||
    attachment.id?.trim() ||
    "";
  if (!candidate) return null;

  if (isImageAttachment(attachment) && /^(?:data:image\/|blob:)/i.test(candidate)) {
    return candidate;
  }
  if (/^[a-z][a-z\d+.-]*:/i.test(candidate) && !/^[a-z]:[\\/]/i.test(candidate)) {
    return isValidSafeHref(candidate) ? candidate : null;
  }
  const resolved = api.attachmentUrl(candidate);
  return isValidSafeHref(resolved) ? resolved : null;
}

export function formatFileSize(bytes?: number | null): string | null {
  if (typeof bytes !== "number" || !Number.isFinite(bytes) || bytes < 0) {
    return null;
  }
  if (bytes < 1024) return `${Math.round(bytes)} B`;
  if (bytes < 1024 * 1024) return `${(bytes / 1024).toFixed(1)} KB`;
  return `${(bytes / (1024 * 1024)).toFixed(1)} MB`;
}

export function isValidSafeHref(url: string): boolean {
  try {
    const parsed = new URL(url);
    return parsed.protocol === "http:" || parsed.protocol === "https:";
  } catch {
    return false;
  }
}
