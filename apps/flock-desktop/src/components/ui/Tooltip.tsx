import React from "react";
import { Tooltip } from "radix-ui";

export const UiTooltipProvider: React.FC<{ children: React.ReactNode }> = ({
  children,
}) => (
  <Tooltip.Provider delayDuration={300} skipDelayDuration={150}>
    {children}
  </Tooltip.Provider>
);

interface UiTooltipProps {
  content?: React.ReactNode;
  side?: "top" | "bottom" | "left" | "right";
  children: React.ReactElement;
}

export const UiTooltip: React.FC<UiTooltipProps> = ({
  content,
  side = "top",
  children,
}) => {
  if (!content) {
    return children;
  }

  return (
    <Tooltip.Root>
      <Tooltip.Trigger asChild>{children}</Tooltip.Trigger>
      <Tooltip.Portal>
        <Tooltip.Content className="ui-tooltip" side={side} sideOffset={6}>
          {content}
          <Tooltip.Arrow className="ui-tooltip-arrow" width={9} height={5} />
        </Tooltip.Content>
      </Tooltip.Portal>
    </Tooltip.Root>
  );
};
