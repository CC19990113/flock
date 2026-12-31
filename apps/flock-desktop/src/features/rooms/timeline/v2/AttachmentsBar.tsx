import { useState } from "react";
import {
  ChevronDown,
  ChevronRight,
  Download,
  ExternalLink,
  FileText,
  Maximize2,
  Paperclip,
} from "lucide-react";
import { Badge } from "@/components/ui/badge";
import {
  DialogRoot,
  DialogContent,
  DialogHeader,
  DialogTitle,
} from "@/components/ui/Dialog";
import { cn } from "@/lib/utils";
import {
  formatFileSize,
  isImageAttachment,
  isValidSafeHref,
  resolveAttachmentUrl,
  type AttachmentWithMeta,
} from "./attachmentUtils";
import type { TimelineV2Labels } from "./labels";

export interface AttachmentsBarProps {
  attachments: readonly AttachmentWithMeta[];
  labels: TimelineV2Labels;
  className?: string;
}

export function AttachmentsBar({
  attachments,
  labels,
  className,
}: AttachmentsBarProps) {
  const [preview, setPreview] = useState<{ name: string; url: string } | null>(
    null,
  );
  const [openTextIndex, setOpenTextIndex] = useState<number | null>(null);

  const valid = attachments.filter(
    (item): item is AttachmentWithMeta =>
      Boolean(item && typeof item.name === "string" && item.name.trim()),
  );
  if (valid.length === 0) return null;

  const images = valid.filter((att) => isImageAttachment(att) && resolveAttachmentUrl(att));
  const files = valid.filter((att) => !(isImageAttachment(att) && resolveAttachmentUrl(att)));

  return (
    <div className={cn("mt-2.5 flex min-w-0 max-w-full flex-col gap-2", className)}>
      {/* Image thumbnail gallery with lightbox preview */}
      {images.length > 0 && (
        <div className="flex flex-wrap gap-2">
          {images.map((att, index) => {
            const url = resolveAttachmentUrl(att)!;
            return (
              <button
                key={`${att.name}-${index}`}
                type="button"
                aria-label={`${labels.previewImage}: ${att.name}`}
                onClick={() => setPreview({ name: att.name, url })}
                className="group relative h-28 w-28 sm:h-32 sm:w-40 overflow-hidden rounded-xl border border-border/70 bg-muted/50 transition-all hover:border-primary/45 hover:shadow-md focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-primary/50"
              >
                <img
                  src={url}
                  alt={att.name}
                  loading="lazy"
                  className="h-full w-full object-cover transition-transform duration-200 group-hover:scale-[1.03]"
                />
                <span className="pointer-events-none absolute inset-0 flex items-end justify-between bg-gradient-to-t from-black/55 via-transparent to-transparent p-2 opacity-0 transition-opacity group-hover:opacity-100">
                  <span className="truncate text-[11px] font-medium text-white">
                    {att.name}
                  </span>
                  <Maximize2
                    className="h-3.5 w-3.5 shrink-0 text-white/90"
                    aria-hidden="true"
                  />
                </span>
              </button>
            );
          })}
        </div>
      )}

      {/* Non-image file capsules */}
      {files.length > 0 && (
        <div className="flex flex-wrap gap-2">
          {files.map((att, index) => {
            const url = resolveAttachmentUrl(att);
            const size = formatFileSize(att.size_bytes ?? att.size);
            const hasText = Boolean(att.text && att.text.trim());
            const textOpen = openTextIndex === index;
            return (
              <div
                key={`${att.name}-${index}`}
                className="flex min-w-0 max-w-full flex-col gap-1.5"
              >
                <div className="inline-flex min-w-0 max-w-full items-center gap-2 rounded-full border border-border/75 bg-muted/50 px-3 py-1.5 text-xs transition-colors hover:bg-muted/80">
                  {hasText ? (
                    <FileText
                      className="h-3.5 w-3.5 shrink-0 text-primary"
                      aria-hidden="true"
                    />
                  ) : (
                    <Paperclip
                      className="h-3.5 w-3.5 shrink-0 text-muted-foreground"
                      aria-hidden="true"
                    />
                  )}
                  <span className="min-w-0 truncate font-medium text-foreground">
                    {att.name}
                  </span>
                  {att.mime_type && (
                    <Badge
                      variant="secondary"
                      className="h-4 shrink-0 rounded-full px-1.5 font-mono text-[10px] font-normal"
                    >
                      {att.mime_type}
                    </Badge>
                  )}
                  {size && (
                    <span className="shrink-0 text-[10px] tabular-nums text-muted-foreground">
                      {size}
                    </span>
                  )}
                  {hasText && (
                    <button
                      type="button"
                      onClick={() =>
                        setOpenTextIndex(textOpen ? null : index)
                      }
                      className="inline-flex h-5 shrink-0 items-center gap-0.5 rounded-full px-1.5 text-[10px] text-muted-foreground hover:bg-background/70 hover:text-foreground"
                    >
                      {textOpen ? (
                        <ChevronDown className="h-3 w-3" aria-hidden="true" />
                      ) : (
                        <ChevronRight className="h-3 w-3" aria-hidden="true" />
                      )}
                      {labels.filePreview}
                    </button>
                  )}
                  {url && isValidSafeHref(url) && (
                    <a
                      href={url}
                      target="_blank"
                      rel="noopener noreferrer"
                      download={att.name}
                      aria-label={`${labels.openAttachment}: ${att.name}`}
                      className="inline-flex h-5 w-5 shrink-0 items-center justify-center rounded-full text-muted-foreground hover:bg-background/70 hover:text-foreground"
                    >
                      <ExternalLink className="h-3 w-3" aria-hidden="true" />
                    </a>
                  )}
                </div>
                {hasText && textOpen && (
                  <pre className="max-h-48 min-w-0 max-w-full overflow-x-auto overflow-y-auto rounded-lg border border-border/60 bg-muted/40 p-2.5 font-mono text-xs leading-relaxed text-foreground">
                    <code>{att.text}</code>
                  </pre>
                )}
              </div>
            );
          })}
        </div>
      )}

      {/* Lightbox dialog */}
      <DialogRoot
        open={preview !== null}
        onOpenChange={(open) => {
          if (!open) setPreview(null);
        }}
      >
        <DialogContent className="max-w-4xl border-border/80 bg-background/95 p-3 backdrop-blur-md sm:p-4">
          {preview && (
            <>
              <DialogHeader className="flex flex-row items-center justify-between gap-3 space-y-0 pr-8">
                <DialogTitle className="truncate text-sm font-medium">
                  {preview.name}
                </DialogTitle>
                {isValidSafeHref(preview.url) && (
                  <a
                    href={preview.url}
                    download={preview.name}
                    target="_blank"
                    rel="noopener noreferrer"
                    className="inline-flex h-7 shrink-0 items-center gap-1.5 rounded-md border border-border px-2.5 text-xs font-medium text-muted-foreground transition-colors hover:bg-muted hover:text-foreground"
                  >
                    <Download className="h-3.5 w-3.5" aria-hidden="true" />
                    {labels.openAttachment}
                  </a>
                )}
              </DialogHeader>
              <div className="mt-2 flex max-h-[75vh] items-center justify-center overflow-auto rounded-lg bg-muted/30 p-2">
                <img
                  src={preview.url}
                  alt={preview.name}
                  className="max-h-[72vh] max-w-full rounded-md object-contain"
                />
              </div>
            </>
          )}
        </DialogContent>
      </DialogRoot>
    </div>
  );
}
