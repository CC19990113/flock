import React, { useState } from "react";
import { Check, ChevronDown, X } from "lucide-react";
import { Popover, Select } from "radix-ui";

export interface DropdownOption {
  value: string;
  label: string;
  description?: string;
  icon?: React.ReactNode;
}

const EMPTY_SENTINEL = "__flock_empty__";

const toRadixValue = (val: string) => (val === "" ? EMPTY_SENTINEL : val);
const fromRadixValue = (val: string) => (val === EMPTY_SENTINEL ? "" : val);

interface SelectDropdownProps {
  value: string;
  options: DropdownOption[];
  onChange: (value: string) => void;
  placeholder?: string;
  ariaLabel?: string;
  size?: "md" | "sm";
  minWidth?: number | string;
  className?: string;
  disabled?: boolean;
}

export const SelectDropdown: React.FC<SelectDropdownProps> = ({
  value,
  options,
  onChange,
  placeholder,
  ariaLabel,
  size = "md",
  minWidth,
  className,
  disabled = false,
}) => {
  const selectedOption = options.find((o) => o.value === value);

  return (
    <Select.Root
      value={selectedOption ? toRadixValue(selectedOption.value) : undefined}
      onValueChange={(next) => onChange(fromRadixValue(next))}
      disabled={disabled}
    >
      <Select.Trigger
        aria-label={ariaLabel}
        className={`ui-dropdown-trigger ${size === "sm" ? "sm" : ""} ${
          className ?? ""
        }`}
        style={minWidth !== undefined ? { minWidth } : undefined}
      >
        <span className="ui-dropdown-value">
          {selectedOption ? (
            <>
              {selectedOption.icon}
              <span className="ui-dropdown-value-label">{selectedOption.label}</span>
            </>
          ) : (
            <span className="ui-dropdown-placeholder">{placeholder ?? ""}</span>
          )}
        </span>
        <Select.Icon asChild>
          <ChevronDown size={14} className="ui-dropdown-chevron" />
        </Select.Icon>
      </Select.Trigger>

      <Select.Portal>
        <Select.Content
          position="popper"
          sideOffset={4}
          collisionPadding={8}
          className="ui-dropdown-menu ui-select-content"
          style={{ minWidth: "var(--radix-select-trigger-width)" }}
        >
          <Select.Viewport className="ui-select-viewport">
            {options.map((opt) => (
              <Select.Item
                key={opt.value}
                value={toRadixValue(opt.value)}
                className="ui-dropdown-option"
              >
                <span className="ui-dropdown-opt-left">
                  {opt.icon}
                  <span className="ui-dropdown-opt-text">
                    <Select.ItemText>{opt.label}</Select.ItemText>
                    {opt.description && (
                      <span className="ui-dropdown-opt-desc">{opt.description}</span>
                    )}
                  </span>
                </span>
                <Select.ItemIndicator asChild>
                  <Check size={14} className="ui-dropdown-check" />
                </Select.ItemIndicator>
              </Select.Item>
            ))}
          </Select.Viewport>
        </Select.Content>
      </Select.Portal>
    </Select.Root>
  );
};

interface MultiSelectDropdownProps {
  values: string[];
  options: DropdownOption[];
  onChange: (values: string[]) => void;
  placeholder?: string;
  emptyText?: string;
  clearLabel?: string;
  ariaLabel?: string;
  className?: string;
  disabled?: boolean;
}

export const MultiSelectDropdown: React.FC<MultiSelectDropdownProps> = ({
  values,
  options,
  onChange,
  placeholder,
  emptyText,
  clearLabel = "Clear",
  ariaLabel,
  className,
  disabled = false,
}) => {
  const [open, setOpen] = useState(false);

  const toggleValue = (val: string) => {
    if (values.includes(val)) {
      onChange(values.filter((v) => v !== val));
    } else {
      onChange([...values, val]);
    }
  };

  const removeValue = (val: string) => {
    onChange(values.filter((v) => v !== val));
  };

  return (
    <Popover.Root
      open={open}
      onOpenChange={(next) => {
        if (!disabled) setOpen(next);
      }}
    >
      <Popover.Trigger asChild>
        <div
          role="combobox"
          tabIndex={disabled ? -1 : 0}
          aria-expanded={open}
          aria-haspopup="listbox"
          aria-label={ariaLabel}
          aria-disabled={disabled}
          className={`ui-dropdown-trigger multi ${open ? "open" : ""} ${
            disabled ? "disabled" : ""
          } ${className ?? ""}`}
          onKeyDown={(e) => {
            if (disabled) return;
            if (e.key === "Enter" || e.key === " ") {
              e.preventDefault();
              setOpen((prev) => !prev);
            }
          }}
        >
          <div className="ui-dropdown-chips">
            {values.length === 0 ? (
              <span className="ui-dropdown-placeholder">{placeholder ?? ""}</span>
            ) : (
              values.map((val) => {
                const matched = options.find((o) => o.value === val);
                const label = matched?.label ?? val;
                return (
                  <span key={val} className="ui-dropdown-chip">
                    {matched?.icon}
                    <span className="ui-dropdown-chip-label">{label}</span>
                    {matched?.description && (
                      <span className="ui-dropdown-chip-desc">{matched.description}</span>
                    )}
                    {!disabled && (
                      <button
                        type="button"
                        className="ui-dropdown-chip-remove"
                        aria-label={`${clearLabel} ${label}`}
                        onClick={(e) => {
                          e.stopPropagation();
                          removeValue(val);
                        }}
                      >
                        <X size={11} />
                      </button>
                    )}
                  </span>
                );
              })
            )}
          </div>

          <div className="ui-dropdown-right">
            {values.length > 0 && !disabled && (
              <button
                type="button"
                className="ui-dropdown-clear"
                title={clearLabel}
                aria-label={clearLabel}
                onClick={(e) => {
                  e.stopPropagation();
                  onChange([]);
                }}
              >
                <X size={13} />
              </button>
            )}
            <ChevronDown size={14} className="ui-dropdown-chevron" />
          </div>
        </div>
      </Popover.Trigger>

      <Popover.Portal>
        <Popover.Content
          align="start"
          sideOffset={4}
          collisionPadding={8}
          className="ui-dropdown-menu ui-popover-content"
          style={{ width: "var(--radix-popover-trigger-width)" }}
        >
          <div role="listbox" aria-multiselectable="true" aria-label={ariaLabel} className="ui-select-viewport">
            {options.length === 0 ? (
              <div className="ui-dropdown-empty">{emptyText ?? "—"}</div>
            ) : (
              options.map((opt) => {
                const selected = values.includes(opt.value);
                return (
                  <button
                    key={opt.value}
                    type="button"
                    role="option"
                    aria-selected={selected}
                    className={`ui-dropdown-option ${selected ? "selected" : ""}`}
                    onClick={() => toggleValue(opt.value)}
                  >
                    <span className="ui-dropdown-opt-left">
                      <span
                        className={`ui-dropdown-checkbox ${selected ? "checked" : ""}`}
                        aria-hidden="true"
                      >
                        {selected && <Check size={11} strokeWidth={3} />}
                      </span>
                      {opt.icon}
                      <span className="ui-dropdown-opt-text">
                        <span className="ui-dropdown-opt-label">{opt.label}</span>
                        {opt.description && (
                          <span className="ui-dropdown-opt-desc">{opt.description}</span>
                        )}
                      </span>
                    </span>
                  </button>
                );
              })
            )}
          </div>
        </Popover.Content>
      </Popover.Portal>
    </Popover.Root>
  );
};
