import { useEffect, useState } from "react";
import {
  Bug,
  Info,
  WifiOff,
  Copy,
  Check,
} from "lucide-react";
import { Button } from "@/components/ui/button";
import { ScrollArea } from "@/components/ui/scroll-area";
import { Tabs, TabsContent, TabsList, TabsTrigger } from "@/components/ui/tabs";
import { PageHeader } from "@/components/layout/PageHeader";
import { PanelEmptyState } from "@/components/layout/PanelEmptyState";
import { WorkspaceSidebar } from "@/components/layout/WorkspaceSidebar";
import {
  useDebugStore,
  DebugSession,
  setupDebugListeners,
  cleanupDebugListeners,
} from "@/stores/debug";
import { cn } from "@/lib/utils";
import { PageDataPanel } from "./PageDataPanel";

export function DebugPage() {
  const {
    status,
    sessions,
    selectedSessionId,
    selectSession,
    error,
  } = useDebugStore();

  // Initialize and sync with rules
  useEffect(() => {
    let active = true;

    const refresh = async () => {
      const { fetchStatus, fetchSessions } = useDebugStore.getState();
      const currentStatus = await fetchStatus();
      if (!active || !currentStatus.is_running) {
        return;
      }
      await fetchSessions();
    };

    void (async () => {
      const { syncWithRules } = useDebugStore.getState();
      await syncWithRules();
      if (active) {
        await refresh();
      }
    })();

    void setupDebugListeners();

    const interval = setInterval(() => {
      void refresh();
    }, 2000);

    return () => {
      active = false;
      clearInterval(interval);
      cleanupDebugListeners();
    };
  }, []);

  return (
    <div className="flex h-full flex-col">
      {/* Unified page header */}
      <PageHeader
        icon={Bug}
        title="DevTools"
        subtitle={
          <>
            <div className="flex items-center gap-1.5 text-xs text-muted-foreground">
              <span className={cn("h-2 w-2 rounded-full", status.is_running ? "bg-emerald-500" : "bg-muted-foreground/30")} />
              <span>{status.is_running ? `Running on port ${status.port}` : "Not running"}</span>
            </div>
            <div className="flex items-center gap-1.5 text-xs text-muted-foreground">
              <span className="font-medium text-foreground">{status.session_count}</span>
              <span>sessions</span>
            </div>
          </>
        }
      >
        {!status.is_running && (
          <div className="text-xs text-muted-foreground">
            Add a <code className="px-1 py-0.5 bg-muted rounded font-mono">debug://</code> rule to enable
          </div>
        )}
      </PageHeader>

      {error && (
        <div className="border-b border-destructive/30 bg-destructive/10 px-3 py-2 text-xs text-destructive">
          {error}
        </div>
      )}

      {/* Main content */}
      <div className="flex flex-1 overflow-hidden">
        <WorkspaceSidebar title="Connected Pages">
          <ScrollArea className="h-full">
            {sessions.length > 0 && (
              <div className="p-2 space-y-0.5">
                <button
                  className={cn(
                    "w-full text-left px-2.5 py-2 rounded-md text-xs transition-colors",
                    selectedSessionId === null
                      ? "bg-primary/10 text-primary font-medium"
                      : "text-muted-foreground hover:bg-muted hover:text-foreground"
                  )}
                  onClick={() => selectSession(null)}
                >
                  All Sessions
                </button>
                {sessions.map((session) => (
                  <SessionItem
                    key={session.id}
                    session={session}
                    isSelected={selectedSessionId === session.id}
                    onClick={() => selectSession(session.id)}
                  />
                ))}
              </div>
            )}
          </ScrollArea>

          {sessions.length === 0 && (
            <PanelEmptyState
              icon={WifiOff}
              title={status.is_running ? "Waiting for connections" : "No debug sessions"}
              description={status.is_running ? undefined : "Add a debug:// rule to start"}
              compact
              className="pointer-events-none absolute inset-0"
            />
          )}
        </WorkspaceSidebar>

        {/* DevTools panel */}
        <div className="flex-1 flex flex-col min-w-0 bg-background/65">
          {sessions.length === 0 ? (
            <DevToolsPanel sessions={sessions} selectedSessionId={selectedSessionId} status={status} />
          ) : (
            <Tabs defaultValue="devtools" className="flex min-h-0 flex-1 flex-col">
              <TabsList className="mx-3 my-2 w-fit">
                <TabsTrigger value="devtools">Connect</TabsTrigger>
                <TabsTrigger value="console">Console</TabsTrigger>
                <TabsTrigger value="errors">Errors</TabsTrigger>
                <TabsTrigger value="network">Network</TabsTrigger>
              </TabsList>
              <TabsContent value="devtools" className="mt-0 min-h-0 flex-1 border-t">
                <DevToolsPanel sessions={sessions} selectedSessionId={selectedSessionId} status={status} />
              </TabsContent>
              {(["console", "errors", "network"] as const).map((kind) => (
                <TabsContent
                  key={kind}
                  value={kind}
                  className="mt-0 min-h-0 flex-1 border-t data-[state=active]:flex data-[state=active]:flex-col"
                >
                  <PageDataPanel kind={kind} />
                </TabsContent>
              ))}
            </Tabs>
          )}
        </div>
      </div>
    </div>
  );
}

// Session item component
function SessionItem({
  session,
  isSelected,
  onClick,
}: {
  session: DebugSession;
  isSelected: boolean;
  onClick: () => void;
}) {
  const hostname = getHostname(session.url);

  return (
    <button
      className={cn(
        "w-full text-left px-2.5 py-2 rounded-md text-xs transition-all group",
        isSelected 
          ? "bg-primary/10 text-primary" 
          : "text-muted-foreground hover:bg-muted hover:text-foreground"
      )}
      onClick={onClick}
    >
      <div className="flex items-center gap-2 mb-0.5">
        <span className={cn(
          "h-1.5 w-1.5 rounded-full flex-shrink-0 transition-colors",
          session.is_connected ? "bg-emerald-500" : "bg-zinc-300 dark:bg-zinc-700"
        )} />
        <span className="truncate font-medium flex-1">{session.title || hostname}</span>
      </div>
      <div className="pl-3.5 truncate opacity-70 text-[10px]">
        {hostname}
      </div>
    </button>
  );
}

// DevTools panel component - provides access to Chrome DevTools via CDP
function DevToolsPanel({
  sessions,
  selectedSessionId,
  status,
}: {
  sessions: DebugSession[];
  selectedSessionId: string | null;
  status: { is_running: boolean; port: number };
}) {
  const [copiedUrl, setCopiedUrl] = useState<string | null>(null);

  const cdpSessions = sessions.filter(s => s.cdp_enabled && s.is_connected);

  const copyToClipboard = (url: string) => {
    navigator.clipboard.writeText(url);
    setCopiedUrl(url);
    setTimeout(() => setCopiedUrl(null), 2000);
  };

  // Generate Chrome DevTools URL
  const getDevToolsUrl = (session: DebugSession) => {
    // Chrome DevTools can connect to our WebSocket endpoint
    // Format: devtools://devtools/bundled/inspector.html?ws=HOST:PORT/devtools/page/PAGE_ID
    const wsUrl = session.webSocketDebuggerUrl.replace('ws://', '');
    return `devtools://devtools/bundled/inspector.html?ws=${wsUrl}`;
  };

  if (!status.is_running) {
    return (
      <PanelEmptyState
        icon={Bug}
        title="Debug Server Not Running"
        description={(
          <>
            Add a <code className="px-1 py-0.5 bg-muted rounded font-mono text-xs">debug://</code>{' '}
            rule{' '}
            to any rule group to automatically start the debug server.
          </>
        )}
      >
        <div className="mt-6 text-xs text-muted-foreground">
          <p className="text-[10px] font-medium mb-1.5 uppercase tracking-wider">Example Rule</p>
          <code className="text-xs font-mono">example.com debug://mypage</code>
        </div>
      </PanelEmptyState>
    );
  }

  if (cdpSessions.length === 0) {
    return (
      <PanelEmptyState
        icon={Bug}
        title="Waiting for Connections"
        description={(
          <>
            The debug server is running. Visit a page that matches your{' '}
            <code className="px-1 py-0.5 bg-muted rounded font-mono text-xs mx-1">debug://</code>{' '}
            rule to connect.
          </>
        )}
      >
        <div className="mt-6 text-xs text-muted-foreground">
          <p className="text-[10px] font-medium mb-1.5 uppercase tracking-wider">Server Status</p>
          <div className="flex items-center justify-center gap-2">
            <span className="h-2 w-2 rounded-full bg-emerald-500" />
            <code className="text-xs font-mono">localhost:{status.port}</code>
          </div>
        </div>
      </PanelEmptyState>
    );
  }

  return (
    <div className="h-full p-6 overflow-auto">
      <div className="max-w-3xl mx-auto">
        <div className="mb-6">
          <h3 className="text-lg font-semibold mb-1">Chrome DevTools Connections</h3>
          <p className="text-sm text-muted-foreground">
            Connect to these pages using Chrome DevTools or compatible CDP clients.
          </p>
        </div>

        <div className="divide-y">
          {cdpSessions.map((session) => {
            const devToolsUrl = getDevToolsUrl(session);
            const hostname = getHostname(session.url);
            
            return (
              <div 
                key={session.id}
                className="group py-4 first:pt-0"
              >
                <div className="flex items-start justify-between gap-4 mb-4">
                  <div className="min-w-0 flex-1">
                    <div className="flex items-center gap-2 mb-1">
                      <span className="h-2.5 w-2.5 rounded-full bg-emerald-500" />
                      <span className={cn(
                        "font-semibold text-sm truncate",
                        selectedSessionId === session.id && "text-primary"
                      )}>
                        {session.title || hostname}
                      </span>
                    </div>
                    <p className="text-xs text-muted-foreground truncate pl-4.5">
                      {session.url}
                    </p>
                  </div>
                </div>

                <div className="grid gap-3">
                  {/* DevTools URL */}
                  <div>
                    <label className="text-[10px] font-medium text-muted-foreground uppercase tracking-wider mb-1.5 block">
                      DevTools URL (Paste in Chrome)
                    </label>
                    <div className="flex items-center gap-2">
                      <code className="flex-1 text-[11px] bg-background border px-2 py-1.5 rounded truncate font-mono text-muted-foreground">
                        {devToolsUrl}
                      </code>
                      <Button
                        variant="outline"
                        size="icon"
                        className="h-7 w-7 shrink-0"
                        onClick={() => copyToClipboard(devToolsUrl)}
                      >
                        {copiedUrl === devToolsUrl ? (
                          <Check className="h-3.5 w-3.5 text-emerald-500" />
                        ) : (
                          <Copy className="h-3.5 w-3.5" />
                        )}
                      </Button>
                    </div>
                  </div>

                  {/* WebSocket URL */}
                  <div>
                    <label className="text-[10px] font-medium text-muted-foreground uppercase tracking-wider mb-1.5 block">
                      WebSocket URL (For Clients)
                    </label>
                    <div className="flex items-center gap-2">
                      <code className="flex-1 text-[11px] bg-background border px-2 py-1.5 rounded truncate font-mono text-muted-foreground">
                        {session.webSocketDebuggerUrl}
                      </code>
                      <Button
                        variant="outline"
                        size="icon"
                        className="h-7 w-7 shrink-0"
                        onClick={() => copyToClipboard(session.webSocketDebuggerUrl)}
                      >
                        {copiedUrl === session.webSocketDebuggerUrl ? (
                          <Check className="h-3.5 w-3.5 text-emerald-500" />
                        ) : (
                          <Copy className="h-3.5 w-3.5" />
                        )}
                      </Button>
                    </div>
                  </div>
                </div>
              </div>
            );
          })}
        </div>

        <div className="mt-8">
          <div className="flex gap-2">
            <Info className="h-4 w-4 text-muted-foreground flex-shrink-0 mt-0.5" />
            <div className="space-y-2">
              <h4 className="font-medium text-sm">Connection Instructions</h4>
              <ol className="text-xs text-muted-foreground space-y-1.5 list-decimal list-inside">
                <li>Copy the <strong>DevTools URL</strong> from a session above</li>
                <li>Open a new tab in Chrome or Edge</li>
                <li>Paste the URL into the address bar and press Enter</li>
                <li>The full DevTools interface will open, connected to the remote page</li>
              </ol>
            </div>
          </div>
        </div>
      </div>
    </div>
  );
}

function getHostname(url: string): string {
  try {
    return new URL(url).hostname || url;
  } catch {
    return url;
  }
}
