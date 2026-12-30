import type { ComponentProps, ComponentPropsWithRef, Key, ReactNode, RefObject } from "react";
import type { Resource } from "../../contracts/desktop";
import type { PeerAvatarProps } from "./PeerIdentity";
import type { ConfirmDialog } from "./AlertDialog";
import type { ModalDialog } from "./Dialog";
import type { UiSwitch } from "./Switch";
import type { UiTooltip } from "./Tooltip";

/* Legacy compatibility exports (removed in Wave 2 after migration) */
export { Badge, Button, Field, IconButton, Segmented, Tabs, Toolbar } from "./Controls";
export { AsyncState, CodeBlock, DataTable, ProgressBar } from "./Data";
export { SplitPane } from "./SplitPane";
export {
  Dialog, Drawer, ModalDialog,
  DialogRoot, DialogTrigger, DialogPortal, DialogClose,
  DialogOverlay, DialogContent, DialogHeader, DialogFooter,
  DialogTitle, DialogDescription,
} from "./Dialog";
export { ConfirmDialog } from "./AlertDialog";
export { Collapsible, CollapsibleRoot, CollapsibleTrigger, CollapsibleContent } from "./Collapsible";
export { Switch, UiSwitch } from "./Switch";
export {
  Tooltip, TooltipTrigger, TooltipContent, TooltipProvider,
  UiTooltip, UiTooltipProvider,
} from "./Tooltip";
export { PeerAvatar, PeerIdentity, type PeerAvatarProps } from "./PeerIdentity";
export {
  MultiSelectDropdown, SelectDropdown, type DropdownOption,
  type MultiSelectDropdownProps, type SelectDropdownProps,
} from "./Dropdown";

/* Authentic shadcn/ui exports (non-colliding; button/badge/tabs also live at ./button, ./badge, ./tabs) */
export { buttonVariants } from "./button";
export { badgeVariants } from "./badge";
export { Input } from "./input";
export { Textarea } from "./textarea";
export {
  Card, CardHeader, CardFooter, CardTitle, CardAction, CardDescription, CardContent,
} from "./card";
export { Separator } from "./separator";
export { Skeleton } from "./skeleton";
export { Avatar, AvatarImage, AvatarFallback } from "./avatar";
export { ScrollArea, ScrollBar } from "./scroll-area";
export { TabsList, TabsTrigger, TabsContent } from "./tabs";
export { Popover, PopoverTrigger, PopoverContent, PopoverAnchor } from "./popover";
export {
  DropdownMenu, DropdownMenuPortal, DropdownMenuTrigger, DropdownMenuContent,
  DropdownMenuGroup, DropdownMenuLabel, DropdownMenuItem, DropdownMenuCheckboxItem,
  DropdownMenuRadioGroup, DropdownMenuRadioItem, DropdownMenuSeparator,
  DropdownMenuShortcut, DropdownMenuSub, DropdownMenuSubTrigger, DropdownMenuSubContent,
} from "./dropdown-menu";
export {
  Select, SelectContent, SelectGroup, SelectItem, SelectLabel,
  SelectScrollDownButton, SelectScrollUpButton, SelectSeparator, SelectTrigger, SelectValue,
} from "./select";
export {
  AlertDialog, AlertDialogPortal, AlertDialogOverlay, AlertDialogTrigger,
  AlertDialogContent, AlertDialogHeader, AlertDialogFooter, AlertDialogTitle,
  AlertDialogDescription, AlertDialogAction, AlertDialogCancel,
} from "./alert-dialog";
export {
  Command, CommandDialog, CommandInput, CommandList, CommandEmpty,
  CommandGroup, CommandItem, CommandShortcut, CommandSeparator,
} from "./command";

type AccessibleName = { "aria-label": string } | { "aria-labelledby": string };

export type ButtonProps = ComponentPropsWithRef<"button"> & {
  variant?: "default" | "primary" | "danger" | "ghost";
  busy?: boolean;
};

export type IconButtonProps = ButtonProps & AccessibleName;

export interface FieldProps {
  label: ReactNode;
  htmlFor: string;
  hint?: ReactNode;
  error?: ReactNode;
  children: ReactNode;
}

export type BadgeProps = ComponentPropsWithRef<"span"> & {
  tone?: "neutral" | "info" | "success" | "warning" | "danger";
};

export interface Choice<Value extends string> {
  value: Value;
  label: ReactNode;
  disabled?: boolean;
}

type SelectionProps<Value extends string> = AccessibleName & {
  value: Value;
  onValueChange: (value: Value) => void;
};

export type SegmentedProps<Value extends string = string> = SelectionProps<Value> & {
  items: readonly Choice<Value>[];
};

export type TabsProps<Value extends string = string> = SelectionProps<Value> & {
  items: readonly (Choice<Value> & { panel: ReactNode })[];
};

export type ToolbarProps = ComponentPropsWithRef<"div"> & AccessibleName;

export type Pane = "primary" | "secondary" | "detail";

export interface SplitPaneProps {
  primary: ReactNode;
  secondary: ReactNode;
  detail?: ReactNode;
  activePane?: Pane;
  onPaneChange?: (pane: Pane) => void;
  labels?: Partial<Record<Pane, string>>;
  busy?: boolean;
}

export interface DialogProps {
  open: boolean;
  onOpenChange: (open: boolean) => void;
  title: ReactNode;
  busy?: boolean;
  returnFocusRef?: RefObject<HTMLElement | null>;
  children: ReactNode;
  footer?: ReactNode;
}

export type DrawerProps = DialogProps;

export interface DataTableProps<Row> {
  caption: ReactNode;
  columns: readonly {
    id: string;
    header: ReactNode;
    cell: (row: Row) => ReactNode;
  }[];
  rows: readonly Row[];
  rowKey: (row: Row) => Key;
}

export interface AsyncStateProps<T> {
  resource: Resource<T>;
  children: (data: T) => ReactNode;
  empty?: ReactNode;
}

export type ProgressBarProps = AccessibleName & {
  /** null when the total is unknown. */
  value: number | null;
  max?: number;
};

export interface CodeBlockProps {
  code: string;
  language?: string;
}

export type PeerIdentityProps = PeerAvatarProps & {
  name?: ReactNode;
  detail?: ReactNode;
};

export type ConfirmDialogProps = ComponentProps<typeof ConfirmDialog>;
export type ModalDialogProps = ComponentProps<typeof ModalDialog>;
export type UiSwitchProps = ComponentProps<typeof UiSwitch>;
export type UiTooltipProps = ComponentProps<typeof UiTooltip>;
