import { type ComponentProps } from "react";
import { ArrowDown } from "lucide-react";
import { Button } from "@heroui/react";
import {
  StickToBottom,
  useStickToBottomContext,
  type StickToBottomContext,
  type StickToBottomProps,
} from "use-stick-to-bottom";
import { cn } from "@/lib/utils";

export type ConversationProps = StickToBottomProps;

export function Conversation({
  className,
  resize = "smooth",
  initial = "instant",
  role = "log",
  ...props
}: ConversationProps) {
  return (
    <StickToBottom
      data-slot="ai-conversation"
      role={role}
      resize={resize}
      initial={initial}
      className={cn(
        "relative flex min-h-0 flex-1 flex-col overflow-hidden",
        className,
      )}
      {...props}
    />
  );
}

export type ConversationContentProps = ComponentProps<
  typeof StickToBottom.Content
>;

export function ConversationContent({
  className,
  scrollClassName,
  ...props
}: ConversationContentProps) {
  return (
    <StickToBottom.Content
      data-slot="ai-conversation-content"
      scrollClassName={cn(
        "min-h-0 flex-1 overflow-y-auto outline-none",
        scrollClassName,
      )}
      className={cn(
        "mx-auto flex w-full max-w-[800px] flex-col gap-3.5 px-4 pb-12 pt-3",
        className,
      )}
      {...props}
    />
  );
}

export interface ConversationScrollButtonProps {
  className?: string;
  label?: string;
  unreadCount?: number;
  onPress?: () => void;
}

export function ConversationScrollButton({
  className,
  label = "Scroll to bottom",
  unreadCount = 0,
  onPress,
}: ConversationScrollButtonProps) {
  const { isAtBottom, scrollToBottom } = useStickToBottomContext();

  if (isAtBottom) return null;

  return (
    <div
      data-slot="ai-conversation-scroll-button"
      className={cn(
        "m3-capsule-enter pointer-events-none absolute inset-x-0 bottom-3 z-10 flex justify-center",
        className,
      )}
    >
      <Button
        type="button"
        variant="secondary"
        size="sm"
        aria-label={label}
        onPress={() => {
          onPress?.();
          void scrollToBottom();
        }}
        className="pointer-events-auto h-8 gap-1.5 rounded-full border border-border/80 bg-popover/95 px-3.5 text-xs font-medium text-foreground shadow-md backdrop-blur-md"
      >
        <ArrowDown className="h-3.5 w-3.5 text-primary" aria-hidden="true" />
        <span>{label}</span>
        {unreadCount > 0 && (
          <span className="ml-0.5 inline-flex h-4 min-w-4 items-center justify-center rounded-full bg-gradient-to-r from-[#4f5ee8] to-[#7c3aed] px-1 text-[10px] font-semibold tabular-nums text-white">
            {unreadCount}
          </span>
        )}
      </Button>
    </div>
  );
}

export { useStickToBottomContext, type StickToBottomContext };
