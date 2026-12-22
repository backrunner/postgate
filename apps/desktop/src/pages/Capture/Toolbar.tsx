import { Play, Pause, Trash2, Filter, Search, X, Download, Upload, Square, Copy, Check, AlertCircle, XCircle, Activity } from "lucide-react";
import { Button } from "@/components/ui/button";
import { Input } from "@/components/ui/input";
import { Badge } from "@/components/ui/badge";
import { Separator } from "@/components/ui/separator";
import {
  Popover,
  PopoverContent,
  PopoverTrigger,
} from "@/components/ui/popover";
import {
  DropdownMenu,
  DropdownMenuContent,
  DropdownMenuItem,
  DropdownMenuTrigger,
} from "@/components/ui/dropdown-menu";
import { useCaptureStore, useRequests } from "@/stores/capture";
import { selectAllowLan, useProxyStore } from "@/stores/proxy";
import { useProxy, fetchRequestBodyBytes, fetchResponseBodyBytes } from "@/hooks/useProxy";
import { useState, useCallback, useEffect } from "react";
import { invoke } from "@tauri-apps/api/core";
import { exportToHar, importFromHar } from "@/lib/export";
import { ErrorBanner } from "@/components/layout/ErrorBanner";

interface NetworkAddress {
  ip: string;
  name: string;
  is_default: boolean;
}

export function Toolbar() {
  // Narrow selectors to avoid subscribing this toolbar to EVERY field of
  // the capture / proxy stores. Without them, every `queueRequest` batch
  // flush (which mutates `requestMap`) would re-render the toolbar and
  // its children, compounding with the list below on busy capture.
  const isPaused = useCaptureStore((state) => state.isPaused);
  const togglePause = useCaptureStore((state) => state.togglePause);
  const clearHistory = useCaptureStore((state) => state.clearHistory);
  const filter = useCaptureStore((state) => state.filter);
  const setFilter = useCaptureStore((state) => state.setFilter);
  const resetFilter = useCaptureStore((state) => state.resetFilter);
  const addRequests = useCaptureStore((state) => state.addRequests);
  const requests = useRequests();
  const status = useProxyStore((state) => state.status);
  const config = useProxyStore((state) => state.config);
  const allowLan = useProxyStore(selectAllowLan);
  const proxyError = useProxyStore((state) => state.error);
  const setError = useProxyStore((state) => state.setError);
  const { startProxy, stopProxy } = useProxy();
  const [showFilters, setShowFilters] = useState(false);
  const [isImporting, setIsImporting] = useState(false);
  const [isExporting, setIsExporting] = useState(false);
  const [harError, setHarError] = useState<string | null>(null);
  const [addresses, setAddresses] = useState<NetworkAddress[]>([]);
  const [addressesOpen, setAddressesOpen] = useState(false);
  const [copiedIp, setCopiedIp] = useState<string | null>(null);

  const isRunning = status === "running";
  const isTransitioning = status === "starting" || status === "stopping";

  // The computer's addresses change when it joins another network.
  useEffect(() => {
    invoke<NetworkAddress[]>("get_local_ip")
      .then(setAddresses)
      .catch(() => setAddresses([{ ip: "127.0.0.1", name: "Localhost", is_default: false }]));
  }, [addressesOpen, allowLan]);

  // Only show addresses that the proxy listens on.
  const proxyAddresses = addresses.filter((a) => allowLan || a.ip === "127.0.0.1");
  const displayAddresses = proxyAddresses.length > 0
    ? proxyAddresses
    : [{ ip: "127.0.0.1", name: "Localhost", is_default: false }];
  const defaultAddr = displayAddresses.find((a) => a.is_default) ?? displayAddresses[0];
  const displayIp = defaultAddr?.ip || "127.0.0.1";

  const handleToggleProxy = async () => {
    if (isRunning) {
      await stopProxy().catch(() => {});
    } else if (status === "stopped" || status === "error") {
      await startProxy().catch(() => {});
    }
  };

  const handleCopy = useCallback(async (ip: string) => {
    const url = `${ip}:${config.port}`;
    try {
      await navigator.clipboard.writeText(url);
      setCopiedIp(ip);
      setTimeout(() => setCopiedIp(null), 1500);
    } catch {
      // fallback
    }
  }, [config.port]);

  const handleImport = useCallback(async () => {
    setIsImporting(true);
    setHarError(null);
    try {
      const importedRequests = await importFromHar();
      if (importedRequests.length > 0) {
        addRequests(importedRequests);
      }
    } catch (error) {
      setHarError(error instanceof Error ? error.message : String(error));
    } finally {
      setIsImporting(false);
    }
  }, [addRequests]);

  const handleExportAllHar = useCallback(async () => {
    if (requests.length === 0 || isExporting) return;
    setIsExporting(true);
    setHarError(null);
    try {
      const reqBodies = new Map<string, Uint8Array>();
      const resBodies = new Map<string, Uint8Array>();
      const CONCURRENCY = 16;
      for (let i = 0; i < requests.length; i += CONCURRENCY) {
        const batch = requests.slice(i, i + CONCURRENCY);
        await Promise.all(
          batch.map(async (req) => {
            const reqBody =
              req.requestBody ??
              (req.requestSize > 0 ? await fetchRequestBodyBytes(req.id) : null);
            if (reqBody && reqBody.length > 0) {
              reqBodies.set(req.id, reqBody);
            }
            const resBody =
              req.responseBody ??
              ((req.responseSize ?? 0) > 0 ? await fetchResponseBodyBytes(req.id) : null);
            if (resBody && resBody.length > 0) {
              resBodies.set(req.id, resBody);
            }
          })
        );
      }
      await exportToHar(requests, reqBodies, resBodies);
    } catch (error) {
      setHarError(`Failed to export HAR: ${error}`);
    } finally {
      setIsExporting(false);
    }
  }, [requests, isExporting]);

  const hasActiveFilters =
    filter.search ||
    filter.methods.length > 0 ||
    filter.statusCodes.length > 0 ||
    filter.contentTypes.length > 0 ||
    filter.hosts.length > 0 ||
    filter.hasRules !== null ||
    filter.protocols.length > 0;

  return (
    <div className="flex flex-col border-b bg-muted/10">
      {/* Proxy Error Banner */}
      {status === "error" && proxyError && (
        <div className="flex items-center gap-2 px-3 py-2 bg-destructive/10 border-b border-destructive/20 text-destructive animate-in slide-in-from-top-1 duration-200">
          <AlertCircle className="h-3.5 w-3.5 shrink-0" />
          <span className="text-xs font-medium flex-1 truncate">{proxyError}</span>
          <Button
            variant="ghost"
            size="icon"
            className="h-5 w-5 shrink-0 text-destructive hover:text-destructive hover:bg-destructive/20"
            onClick={() => setError(null)}
          >
            <XCircle className="h-3.5 w-3.5" />
          </Button>
        </div>
      )}
      <ErrorBanner message={harError} onDismiss={() => setHarError(null)} />
      <div className="flex h-12 items-center gap-2 px-4">
        {/* Page identity — matches PageHeader treatment on other pages */}
        <div className="flex items-center gap-2 shrink-0">
          <Activity className="h-4 w-4 text-muted-foreground" />
          <h1 className="text-sm font-semibold">Capture</h1>
        </div>

        <Separator orientation="vertical" className="h-5 mx-1" />

        {/* Proxy Start/Stop */}
        <Button
          variant="outline"
          size="sm"
          onClick={handleToggleProxy}
          disabled={isTransitioning}
          title={isRunning ? "Stop proxy server" : "Start proxy server"}
          className="h-7 px-3 text-xs font-medium transition-all"
        >
          {isRunning ? (
            <>
              <Square className="mr-1.5 h-3 w-3" />
              Stop
            </>
          ) : (
            <>
              <Play className="mr-1.5 h-3 w-3" />
              Start
            </>
          )}
        </Button>

        {/* Capture Pause/Resume (does not stop proxy listener) */}
        <Button
          variant={isPaused ? "secondary" : "ghost"}
          size="sm"
          onClick={togglePause}
          title={isPaused ? "Resume live capture" : "Pause live capture"}
          className="h-7 px-2.5 text-xs font-medium transition-all"
        >
          {isPaused ? (
            <>
              <Play className="mr-1.5 h-3 w-3 text-amber-500" />
              Resume
            </>
          ) : (
            <>
              <Pause className="mr-1.5 h-3 w-3" />
              Pause
            </>
          )}
        </Button>

        {/* Proxy Address with Popover */}
        <Popover open={addressesOpen} onOpenChange={setAddressesOpen}>
          <PopoverTrigger asChild>
            <button
              className="flex items-center gap-1 rounded-md border px-2 py-1 text-xs font-mono text-muted-foreground hover:text-foreground hover:bg-muted/50 transition-colors cursor-pointer select-none"
            >
              {displayIp}:{config.port}
            </button>
          </PopoverTrigger>
          <PopoverContent align="start" className="w-auto min-w-[260px] p-2">
            <div className="space-y-1">
              <div className="px-2 py-1.5 text-[10px] font-semibold text-muted-foreground uppercase tracking-wider">
                Proxy Addresses
              </div>
              {displayAddresses.map((addr) => (
                <button
                  key={addr.ip}
                  onClick={() => handleCopy(addr.ip)}
                  className="flex items-center justify-between w-full rounded-md px-2 py-1.5 text-xs hover:bg-muted/80 transition-colors group"
                >
                  <div className="flex items-center gap-2 min-w-0">
                    <code className="font-mono font-medium text-foreground">
                      {addr.ip}:{config.port}
                    </code>
                    {addr.is_default && (
                      <Badge variant="secondary" className="h-4 px-1 text-[9px] leading-none shrink-0">
                        default
                      </Badge>
                    )}
                    <span className="text-[10px] text-muted-foreground truncate">
                      {addr.name}
                    </span>
                  </div>
                  <div className="ml-2 shrink-0">
                    {copiedIp === addr.ip ? (
                      <Check className="h-3 w-3 text-green-500" />
                    ) : (
                      <Copy className="h-3 w-3 opacity-0 group-hover:opacity-50 transition-opacity" />
                    )}
                  </div>
                </button>
              ))}
              {allowLan && defaultAddr && (
                <p className="max-w-[280px] px-2 py-1.5 text-[10px] text-muted-foreground">
                  To set up another device, open http://{displayIp}:{config.port} on it while the
                  proxy is running.
                </p>
              )}
            </div>
          </PopoverContent>
        </Popover>

        <Separator orientation="vertical" className="h-5 mx-1" />

        {/* Clear */}
        <Button
          variant="ghost"
          size="sm"
          onClick={() => void clearHistory()}
          title="Clear all requests"
          className="h-7 px-2 text-muted-foreground hover:text-destructive"
        >
          <Trash2 className="h-3.5 w-3.5" />
        </Button>

        <Separator orientation="vertical" className="h-5 mx-1" />

        {/* Search */}
        <div className="relative flex-1 max-w-md group">
          <Search className="absolute left-2.5 top-1/2 h-3.5 w-3.5 -translate-y-1/2 text-muted-foreground group-focus-within:text-foreground transition-colors" />
          <Input
            placeholder="Filter by URL, host, path..."
            value={filter.search}
            onChange={(e) => setFilter({ search: e.target.value })}
            className="h-7 pl-8 text-xs bg-background/50 border-muted-foreground/20 focus-visible:ring-primary/20 transition-all focus-visible:bg-background"
          />
          {filter.search && (
            <Button
              variant="ghost"
              size="icon"
              className="absolute right-1 top-1/2 h-5 w-5 -translate-y-1/2 hover:bg-transparent"
              onClick={() => setFilter({ search: "" })}
            >
              <X className="h-3 w-3 text-muted-foreground hover:text-foreground" />
            </Button>
          )}
        </div>

        {/* Filter Toggle */}
        <Button
          variant={showFilters ? "secondary" : "outline"}
          size="sm"
          onClick={() => setShowFilters(!showFilters)}
          className="h-7 gap-1.5 text-xs"
        >
          <Filter className="h-3.5 w-3.5" />
          Filters
          {hasActiveFilters && (
            <Badge variant="secondary" className="ml-0.5 h-4 min-w-4 px-1 rounded-sm text-[9px] leading-none justify-center">
              {
                [
                  filter.methods.length,
                  filter.statusCodes.length,
                  filter.contentTypes.length,
                  filter.hosts.length,
                  filter.protocols.length,
                  filter.hasRules !== null ? 1 : 0,
                ].reduce((a, b) => a + b, 0)
              }
            </Badge>
          )}
        </Button>

        {hasActiveFilters && (
          <Button
            variant="ghost"
            size="sm"
            onClick={resetFilter}
            className="h-7 px-2 text-xs text-muted-foreground hover:text-foreground"
          >
            Clear
          </Button>
        )}

        <div className="flex-1" />

        {/* Import */}
        <Button
          variant="ghost"
          size="sm"
          className="h-7 gap-1.5 text-xs text-muted-foreground"
          onClick={handleImport}
          disabled={isImporting}
        >
          <Upload className="h-3.5 w-3.5" />
          {isImporting ? "Importing..." : "Import"}
        </Button>

        {/* Export */}
        <DropdownMenu>
          <DropdownMenuTrigger asChild>
            <Button
              variant="ghost"
              size="sm"
              className="h-7 gap-1.5 text-xs text-muted-foreground"
              disabled={requests.length === 0 || isExporting}
            >
              <Download className="h-3.5 w-3.5" />
              {isExporting ? "Exporting..." : "Export"}
            </Button>
          </DropdownMenuTrigger>
          <DropdownMenuContent align="end">
            <DropdownMenuItem onClick={() => void handleExportAllHar()} className="text-xs">
              Export all as HAR ({requests.length})
            </DropdownMenuItem>
          </DropdownMenuContent>
        </DropdownMenu>

        <Separator orientation="vertical" className="h-5 mx-1" />

        {/* Request count */}
        <div className="flex items-center gap-1.5 text-xs text-muted-foreground font-mono">
          <span className="font-semibold text-foreground">{requests.length.toLocaleString()}</span> reqs
          {isPaused && <span className="text-amber-500 font-medium px-1 py-0.5 bg-amber-500/10 rounded text-[10px]">PAUSED</span>}
        </div>
      </div>

      {/* Filter Panel */}
      {showFilters && (
        <div className="flex flex-wrap items-center gap-4 border-t px-4 py-3 bg-muted/20 animate-in slide-in-from-top-1 duration-200">
          {/* Method filters */}
          <div className="flex items-center gap-2">
            <span className="text-[10px] font-semibold text-muted-foreground uppercase tracking-wider">Method</span>
            <div className="flex gap-1">
              {["GET", "POST", "PUT", "PATCH", "DELETE"].map((method) => (
                <Button
                  key={method}
                  variant={filter.methods.includes(method) ? "secondary" : "ghost"}
                  size="sm"
                  className="h-6 px-2 text-[10px] font-mono border border-transparent data-[state=active]:border-border hover:bg-muted/50"
                  onClick={() => {
                    const methods = filter.methods.includes(method)
                      ? filter.methods.filter((m) => m !== method)
                      : [...filter.methods, method];
                    setFilter({ methods });
                  }}
                >
                  {method}
                </Button>
              ))}
            </div>
          </div>

          <Separator orientation="vertical" className="h-6" />

          {/* Status code filters */}
          <div className="flex items-center gap-2">
            <span className="text-[10px] font-semibold text-muted-foreground uppercase tracking-wider">Status</span>
            <div className="flex gap-1">
              {["2xx", "3xx", "4xx", "5xx"].map((status) => (
                <Button
                  key={status}
                  variant={filter.statusCodes.includes(status) ? "secondary" : "ghost"}
                  size="sm"
                  className="h-6 px-2 text-[10px] font-mono border border-transparent data-[state=active]:border-border hover:bg-muted/50"
                  onClick={() => {
                    const statusCodes = filter.statusCodes.includes(status)
                      ? filter.statusCodes.filter((s) => s !== status)
                      : [...filter.statusCodes, status];
                    setFilter({ statusCodes });
                  }}
                >
                  {status}
                </Button>
              ))}
            </div>
          </div>

          <Separator orientation="vertical" className="h-6" />

          {/* Content type filters */}
          <div className="flex items-center gap-2">
            <span className="text-[10px] font-semibold text-muted-foreground uppercase tracking-wider">Type</span>
            <div className="flex gap-1">
              {["json", "html", "js", "css", "image"].map((type) => (
                <Button
                  key={type}
                  variant={filter.contentTypes.includes(type) ? "secondary" : "ghost"}
                  size="sm"
                  className="h-6 px-2 text-[10px] font-mono border border-transparent data-[state=active]:border-border hover:bg-muted/50"
                  onClick={() => {
                    const contentTypes = filter.contentTypes.includes(type)
                      ? filter.contentTypes.filter((t) => t !== type)
                      : [...filter.contentTypes, type];
                    setFilter({ contentTypes });
                  }}
                >
                  {type}
                </Button>
              ))}
            </div>
          </div>
        </div>
      )}
    </div>
  );
}
