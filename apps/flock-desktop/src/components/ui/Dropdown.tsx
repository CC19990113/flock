import { useId, useLayoutEffect, useRef, useState, type AriaAttributes, type KeyboardEvent, type ReactNode } from "react";
import { Check, ChevronDown, X } from "lucide-react";
import { composing, guardActivation, ignoreKey } from "./keyboard";
import { Popover } from "radix-ui";
import { useUiMessages } from "./messages";

export interface DropdownOption {
  value: string;
  label: string;
  description?: string;
  icon?: ReactNode;
}

interface CommonProps extends Pick<AriaAttributes, "aria-invalid" | "aria-describedby"> {
  id?: string;
  options: readonly DropdownOption[];
  placeholder?: string;
  emptyText?: string;
  ariaLabel?: string;
  className?: string;
  disabled?: boolean;
}

export interface SelectDropdownProps extends CommonProps {
  value: string;
  onChange: (value: string) => void;
  size?: "md" | "sm";
  minWidth?: number | string;
}

export interface MultiSelectDropdownProps extends CommonProps {
  values: readonly string[];
  onChange: (values: string[]) => void;
  clearLabel?: string;
}

export function SelectDropdown(props: SelectDropdownProps) {
  return <Dropdown {...props} />;
}

export function MultiSelectDropdown(props: MultiSelectDropdownProps) {
  return <Dropdown {...props} />;
}

export function moveOption(key: string, current: number, count: number) {
  if (!count) return -1;
  if (key === "Home") return 0;
  if (key === "End") return count - 1;
  if (key === "ArrowUp" || key === "ArrowLeft") return current <= 0 ? count - 1 : current - 1;
  if (key === "ArrowDown" || key === "ArrowRight") return (current + 1) % count;
  return current;
}

function Dropdown(props: SelectDropdownProps | MultiSelectDropdownProps) {
  const t = useUiMessages();
  const { options, placeholder, disabled, className, ariaLabel } = props;
  const multi = "values" in props;
  const values = multi ? props.values : [props.value];
  const selected = options.findIndex(option => values.includes(option.value));
  const clear = multi ? props.clearLabel ?? t.clear : t.clear;
  const label = ariaLabel || placeholder || options[selected]?.label || t.choose;
  const trigger = useRef<HTMLButtonElement>(null);
  const id = useId();
  const [expanded, setExpanded] = useState(false);
  const [highlight, setHighlight] = useState<string>();
  const search = useRef({ text: "", time: 0 });
  const open = expanded && !disabled;
  const index = options.findIndex(option => option.value === highlight);
  const active = index >= 0 ? index : selected;
  const activeId = open && active >= 0 ? id + "-" + active : undefined;

  useLayoutEffect(() => {
    if (disabled) setExpanded(false);
  }, [disabled]);

  useLayoutEffect(() => {
    if (activeId) document.getElementById(activeId)?.scrollIntoView({ block: "nearest" });
  }, [activeId]);

  function changeOpen(next: boolean) {
    if (next && disabled) return;
    setExpanded(next);
    search.current.text = "";
    if (next) setHighlight(options[Math.max(selected, 0)]?.value);
  }

  function choose(value: string) {
    if (disabled) return;
    trigger.current?.focus({ preventScroll: true });
    if (multi) {
      props.onChange(values.includes(value) ? values.filter(v => v !== value) : [...values, value]);
    } else {
      changeOpen(false);
      if (props.value !== value) props.onChange(value);
    }
  }

  // Keep DOM focus on the combobox. Tab (including Shift+Tab) is native,
  // Escape belongs to the top Radix layer, arrows only move the active option.
  function onKeyDown(event: KeyboardEvent<HTMLButtonElement>) {
    guardActivation(event);
    if (ignoreKey(event) || event.metaKey || event.ctrlKey || event.altKey) return;
    const { key } = event;
    if (key === "Tab") {
      if (open) changeOpen(false);
      return;
    }
    const navigate = ["ArrowDown", "ArrowUp", "ArrowLeft", "ArrowRight", "Home", "End"].includes(key);
    const confirm = ["Enter", " ", "Space", "Spacebar"].includes(key);
    if (!navigate && !confirm && !(open && key === "Escape") && key.length !== 1) return;
    event.preventDefault();
    event.stopPropagation();

    if (key === "Escape") {
      if (!event.repeat) changeOpen(false);
    } else if (navigate) {
      const start = !open && selected >= 0 && key.startsWith("Arrow")
        ? selected : moveOption(key, open ? active : -1, options.length);
      changeOpen(true);
      setHighlight(options[start]?.value);
    } else if (confirm) {
      if (event.repeat) return;
      if (!open) changeOpen(true);
      else if (active >= 0) choose(options[active].value);
    } else {
      const now = event.timeStamp;
      const prefix = (now - search.current.time < 600 ? search.current.text : "") + key.toLowerCase();
      const match = options.find(item => item.label.toLowerCase().startsWith(prefix));
      if (match) {
        if (!open) changeOpen(true);
        setHighlight(match.value);
      }
      search.current = { text: prefix, time: now };
    }
  }

  const toggle = (
    <Popover.Trigger
      ref={trigger}
      id={props.id}
      type="button"
      role="combobox"
      aria-haspopup="listbox"
      aria-label={label}
      aria-describedby={props["aria-describedby"]}
      aria-invalid={props["aria-invalid"]}
      aria-activedescendant={activeId}
      disabled={disabled}
      onKeyDown={onKeyDown}
      className={`ui-dropdown-trigger ${multi ? "multi" : props.size ?? "md"} ${className ?? ""}`}
      style={!multi && props.minWidth !== undefined ? { minWidth: props.minWidth } : undefined}
    >
      {multi ? (
        <span className="ui-sr-only">
          {values.map(value => options.find(item => item.value === value)?.label ?? value).join(", ")}
        </span>
      ) : (
        <>
          <span className="ui-dropdown-value">
            {selected >= 0 ? (
              <>
                {options[selected].icon}
                <span className="ui-dropdown-value-label">{options[selected].label}</span>
              </>
            ) : <span className="ui-dropdown-placeholder">{placeholder || t.choose}</span>}
          </span>
          <ChevronDown size={14} aria-hidden="true" className="ui-dropdown-chevron" />
        </>
      )}
    </Popover.Trigger>
  );

  return (
    <Popover.Root open={open} onOpenChange={changeOpen}>
      {multi ? (
        <Popover.Anchor asChild>
          <div className="ui-multi">
            {toggle}
            <div className="ui-dropdown-chips">
              {!values.length && <span className="ui-dropdown-placeholder">{placeholder || t.choose}</span>}
              {values.map(value => {
                const item = options.find(option => option.value === value);
                const text = item?.label ?? value;
                return (
                  <span key={value} className="ui-dropdown-chip">
                    {item?.icon}
                    <span className="ui-dropdown-chip-label">{text}</span>
                    {item?.description && <span className="ui-dropdown-chip-desc">{item.description}</span>}
                    {!disabled && (
                      <button
                        type="button"
                        className="ui-dropdown-chip-remove"
                        aria-label={clear + " " + text}
                        onClick={() => choose(value)}
                      >
                        <X size={12} aria-hidden="true" />
                      </button>
                    )}
                  </span>
                );
              })}
            </div>
            <div className="ui-dropdown-right">
              {!!values.length && !disabled && (
                <button
                  type="button"
                  className="ui-dropdown-clear"
                  aria-label={clear}
                  onClick={() => {
                    trigger.current?.focus();
                    props.onChange([]);
                  }}
                >
                  <X size={14} aria-hidden="true" />
                </button>
              )}
              <ChevronDown size={14} aria-hidden="true" className="ui-dropdown-chevron" />
            </div>
          </div>
        </Popover.Anchor>
      ) : toggle}
      <Popover.Portal>
        <Popover.Content
          role="listbox"
          aria-label={label}
          aria-multiselectable={multi || undefined}
          align="start"
          sideOffset={4}
          collisionPadding={8}
          className="ui-dropdown-menu ui-popover-content"
          onOpenAutoFocus={event => {
            event.preventDefault();
            trigger.current?.focus({ preventScroll: true });
            if (activeId) document.getElementById(activeId)?.scrollIntoView({ block: "nearest" });
          }}
          onCloseAutoFocus={event => event.preventDefault()}
          onEscapeKeyDown={event => {
            if (event.defaultPrevented) return;
            event.preventDefault();
            event.stopPropagation();
            if (!event.repeat && !composing(event)) {
              changeOpen(false);
              trigger.current?.focus({ preventScroll: true });
            }
          }}
        >
          {!options.length && (
            <div role="option" aria-disabled="true" aria-selected="false" className="ui-dropdown-empty">
              {props.emptyText ?? t.noOptions}
            </div>
          )}
          {options.map((item, i) => {
            const checked = values.includes(item.value);
            return (
              <div
                key={item.value}
                id={id + "-" + i}
                role="option"
                aria-selected={checked}
                data-highlighted={i === active || undefined}
                className={`ui-dropdown-option ${checked ? "selected" : ""}`}
                onMouseDown={event => event.preventDefault()}
                onPointerMove={event => {
                  if (event.pointerType === "mouse") setHighlight(item.value);
                }}
                onClick={() => choose(item.value)}
              >
                <span className="ui-dropdown-opt-left">
                  {multi && (
                    <span className={`ui-dropdown-checkbox ${checked ? "checked" : ""}`} aria-hidden="true">
                      {checked && <Check size={11} strokeWidth={3} />}
                    </span>
                  )}
                  {item.icon}
                  <span className="ui-dropdown-opt-text">
                    <span className="ui-dropdown-opt-label">{item.label}</span>
                    {item.description && <span className="ui-dropdown-opt-desc">{item.description}</span>}
                  </span>
                </span>
                {!multi && checked && <Check className="ui-dropdown-check" size={14} aria-hidden="true" />}
              </div>
            );
          })}
        </Popover.Content>
      </Popover.Portal>
    </Popover.Root>
  );
}
