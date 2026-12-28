import React, { useLayoutEffect, useMemo, useRef, useState } from "react";
import { createPortal } from "react-dom";
import { AlertTriangle } from "lucide-react";
import { toolToFormData, type ToolDefinition } from "@/types/mcp";

type SourceKind = "Code" | "Documentation" | "Websites";

interface ToolSource {
  kind: SourceKind;
  name: string;
}

interface ToolSourcesSummaryProps {
  tool: ToolDefinition;
  websiteOptions?: string[];
  groupOptions?: string[];
}

const POPOVER_WIDTH = 280;
const POPOVER_GAP = 6;
const VIEWPORT_MARGIN = 8;
const SOURCE_KINDS: SourceKind[] = ["Code", "Documentation", "Websites"];

const collectToolSources = (
  tool: ToolDefinition,
  websiteOptions: string[],
  groupOptions: string[],
): ToolSource[] => {
  const formData = toolToFormData(tool, websiteOptions, groupOptions);
  const sources: ToolSource[] = [];
  const add = (kind: SourceKind, values: Set<string>) => {
    const seen = new Set<string>();
    for (const name of values) {
      if (!name || seen.has(name)) continue;
      seen.add(name);
      sources.push({ kind, name });
    }
  };
  add("Code", formData.selectedRepos);
  add("Documentation", formData.selectedGroups);
  add("Websites", formData.selectedWebsites);
  return sources;
};

const ToolSourcesSummary: React.FC<ToolSourcesSummaryProps> = ({
  tool,
  websiteOptions = [],
  groupOptions = [],
}) => {
  const sources = useMemo(
    () => collectToolSources(tool, websiteOptions, groupOptions),
    [tool, websiteOptions, groupOptions],
  );
  const [open, setOpen] = useState(false);
  const [position, setPosition] = useState({ top: 0, left: 0 });
  const triggerRef = useRef<HTMLButtonElement>(null);
  const tooltipRef = useRef<HTMLDivElement>(null);

  const showPopover = () => {
    const rect = triggerRef.current?.getBoundingClientRect();
    if (rect) {
      const maxLeft = Math.max(
        VIEWPORT_MARGIN,
        window.innerWidth - POPOVER_WIDTH - VIEWPORT_MARGIN,
      );
      setPosition({
        top: rect.bottom + POPOVER_GAP,
        left: Math.min(Math.max(VIEWPORT_MARGIN, rect.left), maxLeft),
      });
    }
    setOpen(true);
  };

  const hidePopover = () => setOpen(false);

  useLayoutEffect(() => {
    if (!open) return;
    const trigger = triggerRef.current;
    const tooltip = tooltipRef.current;
    if (!trigger || !tooltip) return;

    const triggerRect = trigger.getBoundingClientRect();
    const tooltipRect = tooltip.getBoundingClientRect();
    const viewportWidth = window.innerWidth;
    const viewportHeight = window.innerHeight;
    const maxLeft = Math.max(
      VIEWPORT_MARGIN,
      viewportWidth - POPOVER_WIDTH - VIEWPORT_MARGIN,
    );
    const left = Math.min(Math.max(VIEWPORT_MARGIN, triggerRect.left), maxLeft);
    const height = tooltipRect.height;
    const below = triggerRect.bottom + POPOVER_GAP;
    const above = triggerRect.top - POPOVER_GAP - height;
    const fitsBelow = below + height <= viewportHeight - VIEWPORT_MARGIN;
    const fitsAbove = above >= VIEWPORT_MARGIN;

    let top = below;
    if (!fitsBelow) {
      if (fitsAbove) {
        top = above;
      } else {
        const spaceAbove =
          triggerRect.top - POPOVER_GAP - VIEWPORT_MARGIN;
        const spaceBelow =
          viewportHeight - triggerRect.bottom - POPOVER_GAP - VIEWPORT_MARGIN;
        top = spaceAbove > spaceBelow ? above : below;
      }
    }
    const maxTop = Math.max(
      VIEWPORT_MARGIN,
      viewportHeight - height - VIEWPORT_MARGIN,
    );
    top = Math.min(Math.max(top, VIEWPORT_MARGIN), maxTop);
    setPosition((prev) =>
      prev.top === top && prev.left === left ? prev : { top, left },
    );
  }, [open, sources]);

  const first = sources[0];
  const remaining = sources.length - 1;
  const summary = first
    ? remaining > 0
      ? `${first.name} +${remaining}`
      : first.name
    : "No data sources";

  const popoverContent = first ? (
    <div className="space-y-2">
      {SOURCE_KINDS.map((kind) => {
        const names = sources.filter((source) => source.kind === kind).map((source) => source.name);
        if (names.length === 0) return null;
        return (
          <div key={kind}>
            <p className="mb-1 font-semibold text-foreground">{kind}</p>
            <ul className="space-y-0.5">
              {names.map((name) => (
                <li key={name} className="break-words text-muted-foreground">
                  {name}
                </li>
              ))}
            </ul>
          </div>
        );
      })}
    </div>
  ) : (
    <p className="text-muted-foreground">
      No code repositories, documentation groups, or websites are selected for this tool.
    </p>
  );

  return (
    <>
      <button
        ref={triggerRef}
        type="button"
        aria-label={first ? `Data sources: ${summary}` : "No data sources selected"}
        onMouseEnter={showPopover}
        onMouseLeave={hidePopover}
        onFocus={showPopover}
        onBlur={hidePopover}
        onClick={showPopover}
        onKeyDown={(event) => {
          if (event.key === "Escape") hidePopover();
        }}
        className={
          first
            ? "inline-flex max-w-[260px] items-center rounded px-1 py-0.5 text-xs text-muted-foreground hover:bg-muted/50 hover:text-foreground focus:outline-none focus-visible:ring-2 focus-visible:ring-brand-cyan/50"
            : "inline-flex items-center gap-1 rounded px-1 py-0.5 text-xs text-warning hover:bg-warning/10 focus:outline-none focus-visible:ring-2 focus-visible:ring-warning/50"
        }
      >
        {first ? (
          <span className="truncate">{summary}</span>
        ) : (
          <>
            <AlertTriangle size={14} className="shrink-0" aria-hidden="true" />
            <span>No data sources</span>
          </>
        )}
      </button>
      {open &&
        typeof document !== "undefined" &&
        createPortal(
          <div
            ref={tooltipRef}
            role="tooltip"
            style={{
              position: "fixed",
              top: position.top,
              left: position.left,
              width: POPOVER_WIDTH,
            }}
            className="pointer-events-none z-50 rounded-md border border-border bg-card p-3 text-xs text-card-foreground shadow-lg"
          >
            {popoverContent}
          </div>,
          document.body,
        )}
    </>
  );
};

export default ToolSourcesSummary;
