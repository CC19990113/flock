import React, { useCallback, useEffect, useLayoutEffect, useRef, useState } from "react";
import { createPortal } from "react-dom";
import { Check, ChevronDown, X } from "lucide-react";

export interface DropdownOption {
  value: string;
  label: string;
  description?: string;
  icon?: React.ReactNode;
}

interface MenuCoords {
  top?: number;
  bottom?: number;
  left: number;
  width: number;
  maxHeight: number;
  placement: "down" | "up";
}

function useDropdownMenu<T extends HTMLElement>(minMenuWidth = 180) {
  const [open, setOpen] = useState(false);
  const [coords, setCoords] = useState<MenuCoords | null>(null);
  const triggerRef = useRef<T | null>(null);
  const menuRef = useRef<HTMLDivElement | null>(null);

  const updatePosition = useCallback(() => {
    const el = triggerRef.current;
    if (!el) return;
    const rect = el.getBoundingClientRect();
    const spaceBelow = window.innerHeight - rect.bottom - 12;
    const spaceAbove = rect.top - 12;
    const menuWidth = Math.max(rect.width, minMenuWidth);
    const left = Math.max(8, Math.min(rect.left, window.innerWidth - menuWidth - 8));

    if (spaceBelow < 220 && spaceAbove > spaceBelow) {
      setCoords({
        bottom: window.innerHeight - rect.top + 4,
        left,
        width: menuWidth,
        maxHeight: Math.min(260, Math.max(120, spaceAbove)),
        placement: "up",
      });
    } else {
      setCoords({
        top: rect.bottom + 4,
        left,
        width: menuWidth,
        maxHeight: Math.min(260, Math.max(120, spaceBelow)),
        placement: "down",
      });
    }
  }, [minMenuWidth]);

  useLayoutEffect(() => {
    if (!open) {
      setCoords(null);
      return;
    }
    updatePosition();
  }, [open, updatePosition]);

  useEffect(() => {
    if (!open) return;

    const handleMouseDown = (ev: MouseEvent) => {
      const target = ev.target as Node | null;
      if (!target) return;
      if (triggerRef.current?.contains(target)) return;
      if (menuRef.current?.contains(target)) return;
      setOpen(false);
    };

    const handleKeyDown = (ev: KeyboardEvent) => {
      if (ev.key === "Escape") {
        setOpen(false);
      }
    };

    const handleScroll = (ev: Event) => {
      const target = ev.target as Node | null;
      if (target && menuRef.current?.contains(target)) return;
      updatePosition();
    };

    const handleResize = () => {
      updatePosition();
    };

    document.addEventListener("mousedown", handleMouseDown);
    document.addEventListener("keydown", handleKeyDown);
    window.addEventListener("scroll", handleScroll, true);
    window.addEventListener("resize", handleResize);
    return () => {
      document.removeEventListener("mousedown", handleMouseDown);
      document.removeEventListener("keydown", handleKeyDown);
      window.removeEventListener("scroll", handleScroll, true);
      window.removeEventListener("resize", handleResize);
    };
  }, [open, updatePosition]);

  return {
    open,
    setOpen,
    coords,
    triggerRef,
    menuRef,
  };
}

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
  const numericMinWidth = typeof minWidth === "number" ? minWidth : 160;
  const { open, setOpen, coords, triggerRef, menuRef } =
    useDropdownMenu<HTMLButtonElement>(numericMinWidth);

  const selectedOption = options.find((o) => o.value === value);

  return (
    <>
      <button
        ref={triggerRef}
        type="button"
        role="combobox"
        aria-expanded={open}
        aria-haspopup="listbox"
        aria-label={ariaLabel}
        disabled={disabled}
        className={`ui-dropdown-trigger ${size === "sm" ? "sm" : ""} ${open ? "open" : ""} ${
          className ?? ""
        }`}
        style={minWidth !== undefined ? { minWidth } : undefined}
        onClick={() => {
          if (!disabled) setOpen((prev) => !prev);
        }}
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
        <ChevronDown size={14} className="ui-dropdown-chevron" />
      </button>

      {open &&
        coords &&
        createPortal(
          <div
            ref={menuRef}
            role="listbox"
            aria-label={ariaLabel}
            className="ui-dropdown-menu"
            data-placement={coords.placement}
            style={{
              top: coords.top,
              bottom: coords.bottom,
              left: coords.left,
              width: coords.width,
              maxHeight: coords.maxHeight,
            }}
          >
            {options.map((opt) => {
              const selected = opt.value === value;
              return (
                <button
                  key={opt.value}
                  type="button"
                  role="option"
                  aria-selected={selected}
                  className={`ui-dropdown-option ${selected ? "selected" : ""}`}
                  onClick={() => {
                    onChange(opt.value);
                    setOpen(false);
                  }}
                >
                  <span className="ui-dropdown-opt-left">
                    {opt.icon}
                    <span className="ui-dropdown-opt-text">
                      <span className="ui-dropdown-opt-label">{opt.label}</span>
                      {opt.description && (
                        <span className="ui-dropdown-opt-desc">{opt.description}</span>
                      )}
                    </span>
                  </span>
                  {selected && <Check size={14} className="ui-dropdown-check" />}
                </button>
              );
            })}
          </div>,
          document.body
        )}
    </>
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
  disabled?: boolean;
  className?: string;
}

export const MultiSelectDropdown: React.FC<MultiSelectDropdownProps> = ({
  values,
  options,
  onChange,
  placeholder,
  emptyText,
  clearLabel = "Clear",
  ariaLabel,
  disabled = false,
  className,
}) => {
  const { open, setOpen, coords, triggerRef, menuRef } =
    useDropdownMenu<HTMLDivElement>(220);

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
    <>
      <div
        ref={triggerRef}
        role="combobox"
        tabIndex={disabled ? -1 : 0}
        aria-expanded={open}
        aria-haspopup="listbox"
        aria-label={ariaLabel}
        aria-disabled={disabled}
        className={`ui-dropdown-trigger multi ${open ? "open" : ""} ${
          disabled ? "disabled" : ""
        } ${className ?? ""}`}
        onClick={() => {
          if (!disabled) setOpen((prev) => !prev);
        }}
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

      {open &&
        coords &&
        createPortal(
          <div
            ref={menuRef}
            role="listbox"
            aria-multiselectable="true"
            aria-label={ariaLabel}
            className="ui-dropdown-menu"
            data-placement={coords.placement}
            style={{
              top: coords.top,
              bottom: coords.bottom,
              left: coords.left,
              width: coords.width,
              maxHeight: coords.maxHeight,
            }}
          >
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
          </div>,
          document.body
        )}
    </>
  );
};
