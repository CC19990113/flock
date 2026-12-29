import { AlertCircle, FileText, Loader2, RotateCcw, X } from "lucide-react";
import { cn } from "@/lib/utils";
import type { ComposerV2Messages } from "./messages";
import { formatFileSize, type ComposerAttachmentItem } from "./model";

export interface AttachmentTrayProps {
  items: readonly ComposerAttachmentItem[];
  messages: ComposerV2Messages;
  disabled?: boolean;
  onRemove: (localId: string) => void;
  onRetry?: (localId: string) => void;
}

export function AttachmentTray({
  items,
  messages,
  disabled = false,
  onRemove,
  onRetry,
}: AttachmentTrayProps) {
  if (items.length === 0) return null;

  return (
    <div
      className="flex flex-wrap items-center gap-2 px-3 pt-2.5 pb-1"
      aria-label="Attachments"
    >
      {items.map((item) => {
        const isUploading = item.status === "uploading";
        const isError = item.status === "error";
        const preview = item.isImage ? (item.uploaded?.preview_url ?? item.previewUrl) : undefined;

        if (item.isImage && preview) {
          return (
            <div
              key={item.localId}
              className={cn(
                "group relative h-14 w-14 shrink-0 overflow-hidden rounded-lg bg-muted",
                isError && "ring-1 ring-destructive/70",
              )}
              title={item.error ? `${item.name} — ${item.error}` : item.name}
            >
              <img
                src={preview}
                alt={item.name}
                className={cn(
                  "h-full w-full object-cover transition-opacity",
                  isUploading && "opacity-60",
                )}
              />
              {isUploading && (
                <div className="absolute inset-0 flex flex-col items-center justify-center bg-background/55 backdrop-blur-[1px]">
                  <Loader2 className="h-3.5 w-3.5 animate-spin text-primary" aria-hidden="true" />
                  <span className="mt-0.5 text-[9px] font-medium text-foreground">
                    {item.progress > 0 ? `${Math.round(item.progress)}%` : "…"}
                  </span>
                </div>
              )}
              {isError && (
                <div className="absolute inset-0 flex items-center justify-center bg-destructive/20">
                  {onRetry && item.file ? (
                    <button
                      type="button"
                      onClick={() => onRetry(item.localId)}
                      disabled={disabled}
                      aria-label={`${messages.retryUpload}: ${item.name}`}
                      className="flex h-6 w-6 items-center justify-center rounded-full bg-background/90 text-destructive shadow-sm hover:bg-background"
                    >
                      <RotateCcw className="h-3 w-3" aria-hidden="true" />
                    </button>
                  ) : (
                    <AlertCircle className="h-4 w-4 text-destructive" aria-hidden="true" />
                  )}
                </div>
              )}
              <button
                type="button"
                onClick={() => onRemove(item.localId)}
                disabled={disabled}
                aria-label={`${messages.removeAttachment}: ${item.name}`}
                className={cn(
                  "absolute right-1 top-1 flex h-4 w-4 items-center justify-center rounded-full",
                  "bg-background/85 text-foreground shadow-sm transition-opacity",
                  "opacity-90 hover:bg-background focus-visible:opacity-100 sm:opacity-0 sm:group-hover:opacity-100",
                )}
              >
                <X className="h-2.5 w-2.5" aria-hidden="true" />
              </button>
            </div>
          );
        }

        return (
          <div
            key={item.localId}
            className={cn(
              "group relative flex h-9 max-w-[220px] items-center gap-2 overflow-hidden rounded-lg px-2.5 text-xs",
              isError
                ? "bg-destructive/10 text-destructive"
                : "bg-secondary/75 text-foreground",
            )}
            title={item.error ? `${item.name} — ${item.error}` : item.name}
          >
            {isUploading ? (
              <Loader2 className="h-3.5 w-3.5 shrink-0 animate-spin text-primary" aria-hidden="true" />
            ) : isError ? (
              <AlertCircle className="h-3.5 w-3.5 shrink-0 text-destructive" aria-hidden="true" />
            ) : (
              <FileText className="h-3.5 w-3.5 shrink-0 text-muted-foreground" aria-hidden="true" />
            )}

            <div className="min-w-0 flex-1">
              <div className="truncate font-medium leading-tight">{item.name}</div>
              <div className="truncate text-[10px] leading-tight text-muted-foreground">
                {isUploading
                  ? `${messages.uploading}${item.progress > 0 ? ` ${Math.round(item.progress)}%` : ""}`
                  : isError
                    ? item.error || messages.uploadFailed
                    : formatFileSize(item.sizeBytes)}
              </div>
            </div>

            {isError && onRetry && item.file && (
              <button
                type="button"
                onClick={() => onRetry(item.localId)}
                disabled={disabled}
                aria-label={`${messages.retryUpload}: ${item.name}`}
                className="shrink-0 rounded p-0.5 text-destructive hover:bg-destructive/15"
              >
                <RotateCcw className="h-3 w-3" aria-hidden="true" />
              </button>
            )}

            <button
              type="button"
              onClick={() => onRemove(item.localId)}
              disabled={disabled}
              aria-label={`${messages.removeAttachment}: ${item.name}`}
              className="shrink-0 rounded p-0.5 text-muted-foreground hover:bg-background/60 hover:text-foreground"
            >
              <X className="h-3 w-3" aria-hidden="true" />
            </button>

            {isUploading && (
              <div className="pointer-events-none absolute inset-x-0 bottom-0 h-[2px] bg-primary/15">
                <div
                  className="h-full bg-gradient-to-r from-[#4f5ee8] to-[#a855f7] transition-all duration-150"
                  style={{ width: `${Math.max(12, Math.min(100, item.progress || 25))}%` }}
                />
              </div>
            )}
          </div>
        );
      })}
    </div>
  );
}
