import { useState, useEffect, useMemo } from "react";
import { useNavigate } from "react-router-dom";
import { CapturedRequest } from "@/stores/capture";
import { useStreamConnection, formatMessageType } from "@/stores/stream";
import { Tabs, TabsContent, TabsList, TabsTrigger } from "@/components/ui/tabs";
import { Badge } from "@/components/ui/badge";
import { Button } from "@/components/ui/button";
import { ScrollArea } from "@/components/ui/scroll-area";
import {
  DropdownMenu,
  DropdownMenuContent,
  DropdownMenuItem,
  DropdownMenuTrigger,
} from "@/components/ui/dropdown-menu";
import { X, Copy, Send, FileCode, Download, Terminal, Code, Radio, ArrowDown, ArrowUp, Zap, Eye, EyeOff } from "lucide-react";
import { useCaptureStore } from "@/stores/capture";
import { hasUnsavedReplayEdits, useReplayStore } from "@/stores/replay";
import { useDiscardConfirm } from "@/hooks/useDiscardConfirm";
import { useRequestBody, fetchUnredactedCaptureHeaders, type UnredactedCaptureHeaders } from "@/hooks/useProxy";
import { BodyPreview } from "@/components/capture/BodyPreview";
import { MatchedRulesDisplay } from "@/components/capture/MatchedRulesDisplay";
import { CookieDisplay } from "@/components/capture/CookieDisplay";
import { SimpleTimingDisplay, TimingWaterfall } from "@/components/capture/TimingWaterfall";
import { ErrorBanner } from "@/components/layout/ErrorBanner";
import { copyAsCurl, requestToFetch, exportToHar } from "@/lib/export";
import {
  cn,
  getStatusClass,
  getMethodClass,
  formatDuration,
  formatBytes,
} from "@/lib/utils";

interface RequestDetailProps {
  request: CapturedRequest;
}

function getHeaderValue(headers: Record<string, string> | null, name: string): string | null {
  if (!headers) return null;
  const entry = Object.entries(headers).find(([key]) => key.toLowerCase() === name.toLowerCase());
  return entry?.[1] ?? null;
}

export function RequestDetail({ request }: RequestDetailProps) {
  const navigate = useNavigate();
  const setSelected = useCaptureStore((state) => state.setSelected);
  const importFromCapture = useReplayStore((state) => state.importFromCapture);
  const { getRequestBody, getResponseBody } = useRequestBody(request.id);
  
  // Stream connection for SSE/WebSocket requests
  const streamConnection = useStreamConnection(request.id);
  const isStreamRequest = request.protocol === "websocket" || request.protocol === "sse";
  
  const [requestBody, setRequestBody] = useState<Uint8Array | null>(null);
  const [responseBody, setResponseBody] = useState<Uint8Array | null>(null);
  const [loadingRequest, setLoadingRequest] = useState(false);
  const [loadingResponse, setLoadingResponse] = useState(false);
  const [copied, setCopied] = useState<string | null>(null);
  const [activeTab, setActiveTab] = useState<string>(
    isStreamRequest ? "stream" : "overview"
  );
  const [showSensitive, setShowSensitive] = useState(false);
  const [unredactedEntry, setUnredactedEntry] = useState<{
    id: string;
    headers: UnredactedCaptureHeaders;
  } | null>(null);
  const unredactedHeaders =
    unredactedEntry?.id === request.id ? unredactedEntry.headers : null;
  const { confirmDiscard, discardDialog } = useDiscardConfirm(
    hasUnsavedReplayEdits,
    "The request open in Replay has unsaved edits that will be lost."
  );
  const [actionError, setActionError] = useState<{ id: string; message: string } | null>(null);

  const resolvedTab = activeTab === "stream" && !isStreamRequest ? "response" : activeTab;

  useEffect(() => {
    if (!showSensitive) return;
    let mounted = true;
    fetchUnredactedCaptureHeaders(request.id).then((result) => {
      if (mounted && result) {
        setUnredactedEntry({ id: request.id, headers: result });
      }
    });
    return () => {
      mounted = false;
    };
  }, [showSensitive, request.id, request.responseStatus]);

  // Load bodies when request changes or transitions from Pending -> completed
  useEffect(() => {
    let mounted = true;

    const loadBodies = async () => {
      setLoadingRequest(true);
      setLoadingResponse(true);

      try {
        const [reqBody, resBody] = await Promise.all([
          getRequestBody(),
          getResponseBody(),
        ]);

        if (mounted) {
          setRequestBody(reqBody ?? request.requestBody ?? null);
          setResponseBody(resBody ?? request.responseBody ?? null);
        }
      } finally {
        if (mounted) {
          setLoadingRequest(false);
          setLoadingResponse(false);
        }
      }
    };

    loadBodies();

    return () => {
      mounted = false;
    };
  }, [
    request.id,
    request.responseStatus,
    request.responseSize,
    request.requestBody,
    request.responseBody,
    getRequestBody,
    getResponseBody,
  ]);

  const showCopied = (type: string) => {
    setCopied(type);
    setTimeout(() => setCopied(null), 2000);
  };

  const copyUrl = () => {
    navigator.clipboard.writeText(request.url);
    showCopied('url');
  };

  const resolveRequestForExport = async (): Promise<CapturedRequest> => {
    const headers =
      unredactedHeaders ?? (await fetchUnredactedCaptureHeaders(request.id));
    if (headers) {
      setUnredactedEntry({ id: request.id, headers });
      return {
        ...request,
        requestHeaders: headers.requestHeaders ?? request.requestHeaders,
        responseHeaders: headers.responseHeaders ?? request.responseHeaders,
      };
    }
    return request;
  };

  const handleCopyAsCurl = async () => {
    const exportReq = await resolveRequestForExport();
    await copyAsCurl(exportReq, requestBody || undefined, { includeSensitive: true });
    showCopied('curl');
  };

  const handleCopyAsFetch = async () => {
    const exportReq = await resolveRequestForExport();
    const code = requestToFetch(exportReq, requestBody || undefined, {
      includeSensitive: true,
    });
    await navigator.clipboard.writeText(code);
    showCopied('fetch');
  };

  const handleExportHar = async () => {
    const bodies = new Map<string, Uint8Array>();
    if (requestBody) bodies.set(request.id, requestBody);
    
    const resBodies = new Map<string, Uint8Array>();
    if (responseBody) resBodies.set(request.id, responseBody);
    
    try {
      await exportToHar([request], bodies, resBodies);
    } catch (error) {
      setActionError({ id: request.id, message: `Failed to export HAR: ${error}` });
    }
  };

  const handleSendToReplay = async () => {
    try {
      const exportReq = await resolveRequestForExport();
      await importFromCapture({
        id: exportReq.id,
        method: exportReq.method,
        url: exportReq.url,
        path: exportReq.path,
        request_headers: exportReq.requestHeaders,
        // The backend has no body for requests imported from a HAR file
        body: exportReq.id.startsWith('har-') ? exportReq.requestBody : null,
      });
      navigate('/replay');
    } catch (error) {
      setActionError({ id: request.id, message: `Failed to send to Replay: ${error}` });
    }
  };

  // Format header name like Chrome DevTools: "content-type" → "Content-Type"
  const formatHeaderName = (name: string): string => {
    return name
      .split("-")
      .map((part) => part.charAt(0).toUpperCase() + part.slice(1).toLowerCase())
      .join("-");
  };

  const formatHeaders = (headers: Record<string, string>, options?: { skipCookies?: boolean }) => {
    return Object.entries(headers)
      .filter(([key]) => {
        if (options?.skipCookies) {
          const k = key.toLowerCase();
          return k !== "cookie" && k !== "set-cookie";
        }
        return true;
      })
      .map(([key, value]) => (
        <div key={key} className="flex gap-2 py-0.5 text-xs border-b border-border/30 last:border-0 font-mono">
          <span className="font-semibold min-w-[140px] shrink-0">{formatHeaderName(key)}:</span>
          <span className="break-all">{value}</span>
        </div>
      ));
  };

  const displayedRequestHeaders =
    showSensitive && unredactedHeaders?.requestHeaders
      ? unredactedHeaders.requestHeaders
      : request.requestHeaders;

  const displayedResponseHeaders =
    showSensitive && unredactedHeaders?.responseHeaders
      ? unredactedHeaders.responseHeaders
      : request.responseHeaders;

  const hasRedactedHeaders = useMemo(() => {
    const reqHas = Object.values(request.requestHeaders).some(
      (v) => v === "[redacted]"
    );
    const resHas = request.responseHeaders
      ? Object.values(request.responseHeaders).some((v) => v === "[redacted]")
      : false;
    return reqHas || resHas;
  }, [request.requestHeaders, request.responseHeaders]);

  // Extract cookie values from headers
  const requestCookie = useMemo(() => {
    const entry = Object.entries(displayedRequestHeaders).find(
      ([k]) => k.toLowerCase() === "cookie"
    );
    return entry?.[1] || null;
  }, [displayedRequestHeaders]);

  const responseCookies = useMemo(() => {
    if (!displayedResponseHeaders) return null;
    const entry = Object.entries(displayedResponseHeaders).find(
      ([k]) => k.toLowerCase() === "set-cookie"
    );
    return entry?.[1] || null;
  }, [displayedResponseHeaders]);

  return (
    <div className="flex h-full flex-col">
      {/* Header */}
      <div className="flex items-center justify-between border-b px-3 py-1.5">
        <div className="flex items-center gap-2 min-w-0">
          <span
            className={cn(
              "font-mono text-sm font-semibold",
              getMethodClass(request.method)
            )}
          >
            {request.method}
          </span>
          <span
            className={cn(
              "font-mono text-sm",
              getStatusClass(request.responseStatus ?? undefined)
            )}
          >
            {request.responseStatus ?? "Pending"}
          </span>
          <span className="text-sm text-muted-foreground truncate">
            {request.url}
          </span>
        </div>
        <div className="flex items-center gap-1 shrink-0">
          {/* Copy dropdown */}
          <DropdownMenu>
            <DropdownMenuTrigger asChild>
              <Button variant="ghost" size="icon-sm" title="Copy options">
                <Copy className="h-4 w-4" />
              </Button>
            </DropdownMenuTrigger>
            <DropdownMenuContent align="end">
              <DropdownMenuItem onClick={copyUrl}>
                <Copy className="h-4 w-4 mr-2" />
                Copy URL
                {copied === 'url' && <span className="ml-auto text-xs text-emerald-500">Copied!</span>}
              </DropdownMenuItem>
              <DropdownMenuItem onClick={handleCopyAsCurl}>
                <Terminal className="h-4 w-4 mr-2" />
                Copy as cURL
                {copied === 'curl' && <span className="ml-auto text-xs text-emerald-500">Copied!</span>}
              </DropdownMenuItem>
              <DropdownMenuItem onClick={handleCopyAsFetch}>
                <Code className="h-4 w-4 mr-2" />
                Copy as fetch()
                {copied === 'fetch' && <span className="ml-auto text-xs text-emerald-500">Copied!</span>}
              </DropdownMenuItem>
            </DropdownMenuContent>
          </DropdownMenu>

          {/* Export dropdown */}
          <DropdownMenu>
            <DropdownMenuTrigger asChild>
              <Button variant="ghost" size="icon-sm" title="Export options">
                <Download className="h-4 w-4" />
              </Button>
            </DropdownMenuTrigger>
            <DropdownMenuContent align="end">
              <DropdownMenuItem onClick={handleExportHar}>
                <FileCode className="h-4 w-4 mr-2" />
                Export as HAR
              </DropdownMenuItem>
            </DropdownMenuContent>
          </DropdownMenu>

          <Button
            variant="ghost"
            size="icon-sm"
            onClick={() => confirmDiscard(() => void handleSendToReplay())}
            title="Send to Replay"
          >
            <Send className="h-4 w-4" />
          </Button>
          <Button
            variant="ghost"
            size="icon-sm"
            onClick={() => setSelected(null)}
            title="Close"
          >
            <X className="h-4 w-4" />
          </Button>
        </div>
      </div>

      <ErrorBanner
        message={actionError?.id === request.id ? actionError.message : null}
        onDismiss={() => setActionError(null)}
      />

      {discardDialog}

      {/* Tabs */}
      <Tabs value={resolvedTab} onValueChange={setActiveTab} className="flex-1 flex flex-col overflow-hidden">
        <TabsList className="mx-3 mt-2 w-fit">
          <TabsTrigger value="overview">Overview</TabsTrigger>
          <TabsTrigger value="request">Request</TabsTrigger>
          <TabsTrigger value="response">Response</TabsTrigger>
          {isStreamRequest && (
            <TabsTrigger value="stream" className="flex items-center gap-1">
              <Radio className="h-3 w-3" />
              Stream
              {streamConnection && !streamConnection.isEnded && (
                <span className="w-1.5 h-1.5 rounded-full bg-emerald-500 animate-pulse" />
              )}
            </TabsTrigger>
          )}
          <TabsTrigger value="timing">Timing</TabsTrigger>
        </TabsList>

        <TabsContent value="overview" className="flex-1 overflow-hidden mt-0 px-3">
          <ScrollArea className="h-full">
            <div className="space-y-3 py-3">
              {request.error && (
                <section>
                  <h3 className="font-semibold mb-1.5 text-xs uppercase text-muted-foreground">Error</h3>
                  <div className="text-xs font-mono break-all bg-destructive/10 border border-destructive/20 text-destructive p-2 rounded">
                    {request.error}
                  </div>
                </section>
              )}

              {/* General Info */}
              <section>
                <h3 className="font-semibold mb-1.5 text-xs uppercase text-muted-foreground">General</h3>
                <div className="grid grid-cols-3 gap-2 text-xs bg-muted/30 p-2 rounded">
                  <div className="col-span-3">
                    <span className="text-muted-foreground">URL: </span>
                    <span className="break-all font-mono">{request.url}</span>
                  </div>
                  <div>
                    <span className="text-muted-foreground">Protocol: </span>
                    <span className="uppercase">{request.protocol}</span>
                  </div>
                  <div>
                    <span className="text-muted-foreground">Duration: </span>
                    <span>{request.durationMs !== null ? formatDuration(request.durationMs) : "-"}</span>
                  </div>
                  <div>
                    <span className="text-muted-foreground">Client: </span>
                    <span>{request.remoteAddr || "-"}</span>
                  </div>
                  <div>
                    <span className="text-muted-foreground">Request: </span>
                    <span>{formatBytes(request.requestSize)}</span>
                  </div>
                  <div>
                    <span className="text-muted-foreground">Response: </span>
                    <span>{request.responseSize !== null ? formatBytes(request.responseSize) : "-"}</span>
                  </div>
                  <div>
                    <span className="text-muted-foreground">Type: </span>
                    <span className="truncate">{request.contentType || "-"}</span>
                  </div>
                </div>
              </section>

              {/* TLS Info */}
              {request.tlsInfo && (
                <section>
                  <h3 className="font-semibold mb-1.5 text-xs uppercase text-muted-foreground">TLS</h3>
                  <div className="grid grid-cols-2 gap-2 text-xs bg-muted/30 p-2 rounded">
                    <div>
                      <span className="text-muted-foreground">Version: </span>
                      <span>{request.tlsInfo.version}</span>
                    </div>
                    <div>
                      <span className="text-muted-foreground">Cipher: </span>
                      <span>{request.tlsInfo.cipher || "-"}</span>
                    </div>
                  </div>
                </section>
              )}

              {/* Matched Rules */}
              {request.matchedRules.length > 0 && (
                <section>
                  <h3 className="font-semibold mb-1.5 text-xs uppercase text-muted-foreground flex items-center gap-1">
                    <Zap className="h-3 w-3 text-muted-foreground" />
                    Matched Rules ({request.matchedRules.length})
                  </h3>
                  <MatchedRulesDisplay rules={request.matchedRules} />
                </section>
              )}
            </div>
          </ScrollArea>
        </TabsContent>

        <TabsContent value="request" className="flex-1 overflow-hidden mt-0 px-3">
          <ScrollArea className="h-full">
            <div className="space-y-3 py-3">
              <section>
                <div className="flex items-center justify-between mb-1.5">
                  <h3 className="font-semibold text-xs uppercase text-muted-foreground">
                    Headers ({Object.keys(displayedRequestHeaders).length})
                  </h3>
                  {hasRedactedHeaders && (
                    <Button
                      type="button"
                      variant="ghost"
                      size="sm"
                      className="h-6 px-2 text-[11px] gap-1 text-muted-foreground"
                      onClick={() => setShowSensitive((prev) => !prev)}
                    >
                      {showSensitive ? (
                        <>
                          <EyeOff className="h-3 w-3" />
                          Hide sensitive
                        </>
                      ) : (
                        <>
                          <Eye className="h-3 w-3" />
                          Show sensitive
                        </>
                      )}
                    </Button>
                  )}
                </div>
                <div className="rounded border p-2 bg-muted/30">
                  {Object.keys(displayedRequestHeaders).length > 0 ? (
                    formatHeaders(displayedRequestHeaders, { skipCookies: true })
                  ) : (
                    <span className="text-muted-foreground italic text-xs">No headers</span>
                  )}
                </div>
              </section>

              {/* Request Cookies */}
              {requestCookie && (
                <section>
                  <h3 className="font-semibold mb-1.5 text-xs uppercase text-muted-foreground">
                    Cookies
                  </h3>
                  {requestCookie === "[redacted]" ? (
                    <div className="rounded border p-2 bg-muted/30 text-xs text-muted-foreground italic">
                      Cookies are masked by default. Click &ldquo;Show sensitive&rdquo; above to inspect cookie values.
                    </div>
                  ) : (
                    <CookieDisplay cookies={requestCookie} type="cookie" />
                  )}
                </section>
              )}

              <section>
                <h3 className="font-semibold mb-1.5 text-xs uppercase text-muted-foreground">Body</h3>
                <div className="rounded border overflow-hidden">
                  <BodyPreview
                    body={requestBody}
                    contentType={getHeaderValue(request.requestHeaders, "content-type")}
                    loading={loadingRequest}
                    className="min-h-[150px]"
                  />
                </div>
              </section>
            </div>
          </ScrollArea>
        </TabsContent>

        <TabsContent value="response" className="flex-1 overflow-hidden mt-0 px-3">
          <ScrollArea className="h-full">
            <div className="space-y-3 py-3">
              <section>
                <div className="flex items-center justify-between mb-1.5">
                  <h3 className="font-semibold text-xs uppercase text-muted-foreground">
                    Headers ({displayedResponseHeaders ? Object.keys(displayedResponseHeaders).length : 0})
                  </h3>
                  {hasRedactedHeaders && (
                    <Button
                      type="button"
                      variant="ghost"
                      size="sm"
                      className="h-6 px-2 text-[11px] gap-1 text-muted-foreground"
                      onClick={() => setShowSensitive((prev) => !prev)}
                    >
                      {showSensitive ? (
                        <>
                          <EyeOff className="h-3 w-3" />
                          Hide sensitive
                        </>
                      ) : (
                        <>
                          <Eye className="h-3 w-3" />
                          Show sensitive
                        </>
                      )}
                    </Button>
                  )}
                </div>
                <div className="rounded border p-2 bg-muted/30">
                  {displayedResponseHeaders ? (
                    Object.keys(displayedResponseHeaders).length > 0 ? (
                      formatHeaders(displayedResponseHeaders, { skipCookies: true })
                    ) : (
                      <span className="text-muted-foreground italic text-xs">No headers</span>
                    )
                  ) : (
                    <span className="text-muted-foreground italic text-xs">No response yet</span>
                  )}
                </div>
              </section>

              {/* Response Set-Cookies */}
              {responseCookies && (
                <section>
                  <h3 className="font-semibold mb-1.5 text-xs uppercase text-muted-foreground">
                    Set-Cookie
                  </h3>
                  {responseCookies === "[redacted]" ? (
                    <div className="rounded border p-2 bg-muted/30 text-xs text-muted-foreground italic">
                      Set-Cookie values are masked by default. Click &ldquo;Show sensitive&rdquo; above to inspect them.
                    </div>
                  ) : (
                    <CookieDisplay cookies={responseCookies} type="set-cookie" />
                  )}
                </section>
              )}

              <section>
                <h3 className="font-semibold mb-1.5 text-xs uppercase text-muted-foreground">Body</h3>
                <div className="rounded border overflow-hidden">
                  <BodyPreview
                    body={responseBody}
                    contentType={getHeaderValue(request.responseHeaders, "content-type") ?? request.contentType}
                    loading={loadingResponse}
                    className="min-h-[150px]"
                  />
                </div>
              </section>
            </div>
          </ScrollArea>
        </TabsContent>

        {/* Stream Tab - for SSE/WebSocket */}
        {isStreamRequest && (
          <TabsContent value="stream" className="flex-1 overflow-hidden mt-0 px-3">
            <div className="h-full flex flex-col">
              {/* Stream Stats */}
              {streamConnection && (
                <div className="flex items-center gap-4 text-xs py-2 border-b mb-2">
                  <div className="flex items-center gap-1">
                    <span className="text-muted-foreground">Messages:</span>
                    <span className="font-medium">{streamConnection.messageCount}</span>
                  </div>
                  <div className="flex items-center gap-1">
                    <span className="text-muted-foreground">Bytes:</span>
                    <span className="font-medium">{formatBytes(streamConnection.totalBytes)}</span>
                  </div>
                  {streamConnection.durationMs !== null && (
                    <div className="flex items-center gap-1">
                      <span className="text-muted-foreground">Duration:</span>
                      <span className="font-medium">{formatDuration(streamConnection.durationMs)}</span>
                    </div>
                  )}
                  <div className="flex items-center gap-1">
                    <span className={cn(
                      "w-2 h-2 rounded-full",
                      streamConnection.isEnded ? "bg-zinc-400" : "bg-emerald-500 animate-pulse"
                    )} />
                    <span className="text-muted-foreground">
                      {streamConnection.isEnded ? "Ended" : "Live"}
                    </span>
                  </div>
                  {streamConnection.closeReason && (
                    <div className="flex items-center gap-1 text-muted-foreground">
                      <span>Reason: {streamConnection.closeReason}</span>
                    </div>
                  )}
                </div>
              )}

              {/* Message List */}
              <ScrollArea className="flex-1">
                <div className="space-y-1 py-2">
                  {streamConnection && streamConnection.messages.length > 0 ? (
                    streamConnection.messages.map((msg) => (
                      <div
                        key={msg.id}
                        className={cn(
                          "flex items-start gap-2 p-2 rounded text-xs font-mono border-l-2 bg-muted/30",
                          msg.direction === "inbound"
                            ? "border-blue-500"
                            : "border-emerald-500"
                        )}
                      >
                        {/* Direction indicator */}
                        <div className={cn(
                          "shrink-0 p-1 rounded",
                          msg.direction === "inbound"
                            ? "text-blue-600 dark:text-blue-400"
                            : "text-emerald-600 dark:text-emerald-400"
                        )}>
                          {msg.direction === "inbound" ? (
                            <ArrowDown className="h-3 w-3" />
                          ) : (
                            <ArrowUp className="h-3 w-3" />
                          )}
                        </div>
                        
                        {/* Message content */}
                        <div className="flex-1 min-w-0">
                          <div className="flex items-center gap-2 mb-1">
                            <Badge variant="outline" className="text-[10px] py-0 h-4">
                              {formatMessageType(msg.messageType)}
                            </Badge>
                            <span className="text-muted-foreground text-[10px]">
                              {new Date(msg.timestamp).toLocaleTimeString()}
                            </span>
                            <span className="text-muted-foreground text-[10px]">
                              {formatBytes(msg.size)}
                            </span>
                          </div>
                          <pre className="whitespace-pre-wrap break-all text-[11px] leading-relaxed">
                            {msg.isBase64 ? (
                              <span className="text-muted-foreground italic">
                                [Binary data - {formatBytes(msg.size)}]
                              </span>
                            ) : (
                              msg.data
                            )}
                          </pre>
                        </div>
                      </div>
                    ))
                  ) : (
                    <div className="text-center text-muted-foreground py-8">
                      {isStreamRequest ? (
                        <>
                          <Radio className="h-8 w-8 mx-auto mb-2 opacity-50" />
                          <p>Waiting for stream messages...</p>
                          <p className="text-xs mt-1">
                            {request.protocol === "websocket"
                              ? "WebSocket frames will appear here"
                              : "SSE events will appear here"}
                          </p>
                        </>
                      ) : (
                        <p>No stream data for this request</p>
                      )}
                    </div>
                  )}
                </div>
              </ScrollArea>
            </div>
          </TabsContent>
        )}

        <TabsContent value="timing" className="flex-1 overflow-hidden mt-0 px-3">
          <ScrollArea className="h-full">
            <div className="py-3">
              {request.timing && (request.timing.totalMs != null || request.durationMs !== null) ? (
                <TimingWaterfall
                  timing={{
                    ruleMatch: request.timing.ruleMatchMs ?? undefined,
                    connect: request.timing.connectMs ?? undefined,
                    wait: request.timing.waitMs ?? undefined,
                    receive: request.timing.receiveMs ?? undefined,
                    total: Math.max(request.timing.totalMs ?? request.durationMs ?? 0, 0.01),
                    connectionReused: request.timing.connectionReused ?? null,
                  }}
                />
              ) : request.durationMs !== null ? (
                <SimpleTimingDisplay durationMs={request.durationMs} />
              ) : (
                <p className="text-muted-foreground text-sm">
                  Timing information not available yet.
                </p>
              )}
            </div>
          </ScrollArea>
        </TabsContent>
      </Tabs>
    </div>
  );
}
