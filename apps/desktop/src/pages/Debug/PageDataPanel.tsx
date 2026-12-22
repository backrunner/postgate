import { useEffect, useLayoutEffect, useRef, useState, type ReactNode } from "react";
import { useVirtualizer } from "@tanstack/react-virtual";
import { AlertCircle, Globe, Search, Terminal, Trash2, type LucideIcon } from "lucide-react";
import { Button } from "@/components/ui/button";
import { Input } from "@/components/ui/input";
import { PanelEmptyState } from "@/components/layout/PanelEmptyState";
import {
  useDebugStore,
  type ConsoleArg,
  type ConsoleLevel,
  type ConsoleLog,
  type PageError,
  type PageNetworkRequest,
} from "@/stores/debug";
import { cn, formatDuration, getMethodClass, getStatusClass } from "@/lib/utils";

const POLL_INTERVAL_MS = 2000;
const ROW_HEIGHT = 28;

export type PageDataKind = "console" | "errors" | "network";

/** Console, errors or network requests of the selected debug session. */
export function PageDataPanel({ kind }: { kind: PageDataKind }) {
  const sessionId = useDebugStore((state) => state.selectedSessionId);

  // The backend does not push page data, so poll what is on screen
  useEffect(() => {
    const load = () => {
      const { fetchLogs, fetchErrors, fetchNetworkRequests } = useDebugStore.getState();
      if (kind === "console") void fetchLogs(sessionId ?? undefined);
      else if (sessionId && kind === "errors") void fetchErrors(sessionId);
      else if (sessionId && kind === "network") void fetchNetworkRequests(sessionId);
    };
    load();
    const interval = setInterval(load, POLL_INTERVAL_MS);
    return () => clearInterval(interval);
  }, [kind, sessionId]);

  if (kind === "console") return <ConsolePanel sessionId={sessionId} />;
  if (!sessionId) {
    return (
      <PanelEmptyState
        icon={kind === "errors" ? AlertCircle : Globe}
        title="Select a page"
        description={`Pick a connected page to see its ${kind === "errors" ? "errors" : "network requests"}.`}
        compact
      />
    );
  }
  return kind === "errors" ? <ErrorsPanel /> : <NetworkPanel />;
}

const LEVELS: ConsoleLevel[] = ["error", "warn", "info", "log", "debug"];

const LEVEL_CLASS: Partial<Record<ConsoleLevel, string>> = {
  error: "text-red-600 dark:text-red-400",
  warn: "text-amber-600 dark:text-amber-400",
  info: "text-blue-600 dark:text-blue-400",
  debug: "text-muted-foreground",
  trace: "text-muted-foreground",
};

function ConsolePanel({ sessionId }: { sessionId: string | null }) {
  const logs = useDebugStore((state) => state.filteredLogs);
  const total = useDebugStore((state) => state.logs.length);
  const levelFilter = useDebugStore((state) => state.levelFilter);
  const searchFilter = useDebugStore((state) => state.searchFilter);
  const setLevelFilter = useDebugStore((state) => state.setLevelFilter);
  const setSearchFilter = useDebugStore((state) => state.setSearchFilter);
  const clearLogs = useDebugStore((state) => state.clearLogs);

  return (
    <div className="flex h-full flex-col">
      <div className="flex shrink-0 items-center gap-2 border-b px-3 py-1.5">
        <div className="relative w-56">
          <Search className="absolute left-2 top-1/2 h-3 w-3 -translate-y-1/2 text-muted-foreground" />
          <Input
            placeholder="Filter..."
            value={searchFilter}
            onChange={(e) => setSearchFilter(e.target.value)}
            className="h-7 pl-7 text-xs"
          />
        </div>
        <div className="flex gap-1">
          {LEVELS.map((level) => (
            <Button
              key={level}
              variant={levelFilter.includes(level) ? "secondary" : "ghost"}
              size="sm"
              className="h-6 px-2 text-[10px] font-mono"
              onClick={() =>
                setLevelFilter(
                  levelFilter.includes(level)
                    ? levelFilter.filter((l) => l !== level)
                    : [...levelFilter, level]
                )
              }
            >
              {level}
            </Button>
          ))}
        </div>
        <div className="flex-1" />
        <Button
          variant="ghost"
          size="sm"
          className="h-7 px-2 text-muted-foreground hover:text-destructive"
          onClick={() => void clearLogs(sessionId ?? undefined)}
          disabled={total === 0}
          title="Clear console"
          aria-label="Clear console"
        >
          <Trash2 className="h-3.5 w-3.5" />
        </Button>
      </div>
      <Rows
        items={logs}
        icon={Terminal}
        emptyTitle={total > 0 ? "No matching messages" : "No console messages"}
        followEnd
        renderSummary={(log: ConsoleLog) => (
          <>
            <span className={cn("w-10 shrink-0", LEVEL_CLASS[log.level])}>{log.level}</span>
            <span className={cn("flex-1 truncate", LEVEL_CLASS[log.level])}>
              {log.args.map(formatArg).join(" ")}
            </span>
          </>
        )}
        renderDetail={(log: ConsoleLog) =>
          [
            log.args.map(formatArg).join(" "),
            formatSource(log),
            log.stack_trace,
          ].filter(Boolean).join("\n")
        }
      />
    </div>
  );
}

function ErrorsPanel() {
  const errors = useDebugStore((state) => state.errors);
  return (
    <Rows
      items={errors}
      icon={AlertCircle}
      emptyTitle="No errors"
      renderSummary={(error: PageError) => (
        <>
          <span className="w-16 shrink-0 text-muted-foreground">{error.error_type}</span>
          <span className="flex-1 truncate text-red-600 dark:text-red-400">{error.message}</span>
        </>
      )}
      renderDetail={(error: PageError) =>
        [error.message, formatSource(error), error.stack].filter(Boolean).join("\n")
      }
    />
  );
}

function NetworkPanel() {
  const requests = useDebugStore((state) => state.networkRequests);
  return (
    <Rows
      items={requests}
      icon={Globe}
      emptyTitle="No network requests"
      renderSummary={(request: PageNetworkRequest) => (
        <>
          <span className={cn("w-12 shrink-0 font-semibold", getMethodClass(request.method))}>
            {request.method}
          </span>
          <span className={cn("w-8 shrink-0", getStatusClass(request.status ?? undefined))}>
            {request.status || "-"}
          </span>
          <span className="flex-1 truncate">{request.url}</span>
          <span className="shrink-0 text-muted-foreground">
            {request.duration_ms !== null ? formatDuration(request.duration_ms) : "-"}
          </span>
        </>
      )}
      renderDetail={(request: PageNetworkRequest) =>
        [
          `${request.method} ${request.url}`,
          formatHeaders("Request headers", request.request_headers),
          request.request_body && `Request body\n${request.request_body}`,
          formatHeaders("Response headers", request.response_headers),
          request.response_body && `Response body\n${request.response_body}`,
        ].filter(Boolean).join("\n\n")
      }
    />
  );
}

interface RowsProps<T> {
  items: T[];
  icon: LucideIcon;
  emptyTitle: string;
  /** Keep the newest row in view while the user is at the end of the list. */
  followEnd?: boolean;
  renderSummary: (item: T) => ReactNode;
  renderDetail: (item: T) => string;
}

/** Virtualised list of one-line rows; clicking a row shows its details. */
function Rows<T extends { id: string; timestamp: number }>({
  items,
  icon,
  emptyTitle,
  followEnd = false,
  renderSummary,
  renderDetail,
}: RowsProps<T>) {
  const scrollRef = useRef<HTMLDivElement>(null);
  const atEndRef = useRef(true);
  const [expandedId, setExpandedId] = useState<string | null>(null);

  // eslint-disable-next-line react-hooks/incompatible-library -- same as RequestList: TanStack Virtual manages its own state
  const virtualizer = useVirtualizer({
    count: items.length,
    getScrollElement: () => scrollRef.current,
    estimateSize: () => ROW_HEIGHT,
    getItemKey: (index) => items[index].id,
    overscan: 10,
  });

  const lastId = items[items.length - 1]?.id;
  useLayoutEffect(() => {
    if (followEnd && atEndRef.current && items.length > 0) {
      virtualizer.scrollToIndex(items.length - 1, { align: "end" });
    }
  }, [followEnd, items.length, lastId, virtualizer]);

  if (items.length === 0) {
    return <PanelEmptyState icon={icon} title={emptyTitle} compact />;
  }

  return (
    <div
      ref={scrollRef}
      className="min-h-0 flex-1 overflow-auto"
      onScroll={(e) => {
        const el = e.currentTarget;
        atEndRef.current = el.scrollHeight - el.scrollTop - el.clientHeight < ROW_HEIGHT;
      }}
    >
      <div className="relative w-full" style={{ height: virtualizer.getTotalSize() }}>
        {virtualizer.getVirtualItems().map((row) => {
          const item = items[row.index];
          const expanded = expandedId === item.id;
          return (
            <div
              key={row.key}
              ref={virtualizer.measureElement}
              data-index={row.index}
              className="absolute left-0 top-0 w-full border-b border-border/40 text-xs font-mono"
              style={{ transform: `translateY(${row.start}px)` }}
            >
              <button
                className="flex h-7 w-full items-center gap-2 px-3 text-left hover:bg-muted/50"
                onClick={() => setExpandedId(expanded ? null : item.id)}
                aria-expanded={expanded}
              >
                <span className="shrink-0 text-[10px] text-muted-foreground">
                  {new Date(item.timestamp).toLocaleTimeString()}
                </span>
                {renderSummary(item)}
              </button>
              {expanded && (
                <pre className="max-h-96 overflow-auto whitespace-pre-wrap break-all bg-muted/30 px-3 py-2 text-[11px]">
                  {renderDetail(item)}
                </pre>
              )}
            </div>
          );
        })}
      </div>
    </div>
  );
}

function formatSource(item: Pick<ConsoleLog, "source_url" | "line_number" | "column_number">): string {
  if (!item.source_url) return "";
  return `at ${[item.source_url, item.line_number, item.column_number].filter((v) => v !== null).join(":")}`;
}

function formatHeaders(title: string, headers: Record<string, string> | null): string {
  const entries = Object.entries(headers ?? {});
  if (entries.length === 0) return "";
  return `${title}\n${entries.map(([name, value]) => `${name}: ${value}`).join("\n")}`;
}

function formatArg(arg: ConsoleArg): string {
  switch (arg.type) {
    case "null":
    case "undefined":
      return arg.type;
    case "circular":
      return "[Circular]";
    case "array":
      return `[${(arg.value as ConsoleArg[]).map(formatArg).join(", ")}]`;
    case "object":
      return JSON.stringify(arg.value);
    case "error": {
      const { name, message, stack } = arg.value as { name: string; message: string; stack?: string | null };
      // Some engines leave the message out of the stack
      return stack?.includes(message) ? stack : [`${name}: ${message}`, stack].filter(Boolean).join("\n");
    }
    case "element": {
      const { tag, id, classes } = arg.value as { tag: string; id?: string | null; classes: string[] };
      return `<${tag.toLowerCase()}${id ? `#${id}` : ""}${classes.map((c) => `.${c}`).join("")}>`;
    }
    default:
      return String(arg.value);
  }
}
