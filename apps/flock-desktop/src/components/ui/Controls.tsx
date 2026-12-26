import { cloneElement, isValidElement, useId, type AriaAttributes, type KeyboardEvent } from "react";
import { CheckCircle2, CircleAlert, Info, TriangleAlert } from "lucide-react";
import { RadioGroup, Tabs as RadixTabs } from "radix-ui";
import type {
  BadgeProps, ButtonProps, FieldProps, IconButtonProps, SegmentedProps, TabsProps, ToolbarProps,
} from "./index";

// React 19 passes ref alongside the native attributes.
export function Button({
  variant = "default", busy = false, type = "button", disabled, className, ...props
}: ButtonProps) {
  return (
    <button
      {...props}
      type={type}
      className={`ui-button ${className ?? ""}`}
      data-variant={variant}
      aria-busy={busy || props["aria-busy"]}
      disabled={disabled || busy}
    />
  );
}

export function IconButton({ className, ...props }: IconButtonProps) {
  if (!props["aria-label"]?.trim() && !props["aria-labelledby"]?.trim()) {
    throw new TypeError("IconButton requires aria-label or aria-labelledby");
  }
  return <Button {...props} className={`ui-icon-button ${className ?? ""}`} />;
}

export function Field({ label, htmlFor, hint, error, children }: FieldProps) {
  const id = useId();
  const hasError = error != null && error !== false;
  const hintId = hint != null ? id + "-hint" : undefined;
  const errorId = hasError ? id + "-error" : undefined;
  let control = children;
  if (isValidElement<AriaAttributes & { id?: string }>(children)) {
    const describedBy = [children.props["aria-describedby"], hintId, errorId].filter(Boolean).join(" ");
    control = cloneElement(children, {
      id: htmlFor,
      "aria-describedby": describedBy || undefined,
      "aria-invalid": hasError || children.props["aria-invalid"],
    });
  }
  return (
    <div className="ui-field">
      <label htmlFor={htmlFor}>{label}</label>
      {control}
      {hintId && <div className="ui-hint" id={hintId}>{hint}</div>}
      {errorId && <div className="ui-error" role="alert" id={errorId}>{error}</div>}
    </div>
  );
}

const badgeIcons = { neutral: null, info: Info, success: CheckCircle2, warning: TriangleAlert, danger: CircleAlert };

export function Badge({ tone = "neutral", className, children, ...props }: BadgeProps) {
  const Icon = badgeIcons[tone];
  return (
    <span {...props} className={`ui-badge ${className ?? ""}`} data-tone={tone}>
      {Icon && <Icon aria-hidden="true" size={14} />}
      {children}
    </span>
  );
}

export function Segmented<Value extends string>({
  value, onValueChange, items, ...label
}: SegmentedProps<Value>) {
  return (
    <RadioGroup.Root
      {...label}
      className="ui-segmented"
      orientation="horizontal"
      value={value}
      onValueChange={next => onValueChange(next as Value)}
    >
      {items.map(item => (
        <RadioGroup.Item key={item.value} value={item.value} disabled={item.disabled}>
          {item.label}
        </RadioGroup.Item>
      ))}
    </RadioGroup.Root>
  );
}

export function Tabs<Value extends string>({ value, onValueChange, items, ...label }: TabsProps<Value>) {
  return (
    <RadixTabs.Root
      className="ui-tabs"
      value={value}
      onValueChange={next => onValueChange(next as Value)}
    >
      <RadixTabs.List {...label} className="ui-tab-list">
        {items.map(item => (
          <RadixTabs.Trigger key={item.value} value={item.value} disabled={item.disabled}>
            {item.label}
          </RadixTabs.Trigger>
        ))}
      </RadixTabs.List>
      {items.map(item => (
        <RadixTabs.Content className="ui-tab-panel" key={item.value} value={item.value}>
          {item.panel}
        </RadixTabs.Content>
      ))}
    </RadixTabs.Root>
  );
}

/** Text fields, comboboxes and other composite widgets retain their own keys. */
function moveToolbarFocus(event: KeyboardEvent<HTMLDivElement>) {
  if (event.defaultPrevented || event.altKey || event.ctrlKey || event.metaKey || event.shiftKey) return;
  if (!["ArrowLeft", "ArrowRight", "Home", "End"].includes(event.key)) return;
  const parent = event.currentTarget;
  const buttons = Array.from(parent.querySelectorAll<HTMLElement>(
    "button:not([disabled]):not([role]), [role=button]:not([aria-disabled=true]), a[href]"
  )).filter(el => el.closest('[role="toolbar"]') === parent && el.tabIndex >= 0 && el.getClientRects().length);
  const index = buttons.findIndex(el => el === event.target);
  if (index < 0) return;
  event.preventDefault();
  const last = buttons.length - 1;
  const delta = event.key === "ArrowRight" ? 1 : -1;
  const next = event.key === "Home" ? 0 : event.key === "End" ? last :
    (index + delta + buttons.length) % buttons.length;
  buttons[next].focus();
}

export function Toolbar({ className, onKeyDown, ...props }: ToolbarProps) {
  return (
    <div
      {...props}
      role="toolbar"
      className={`ui-toolbar ${className ?? ""}`}
      onKeyDown={event => {
        onKeyDown?.(event);
        moveToolbarFocus(event);
      }}
    />
  );
}
