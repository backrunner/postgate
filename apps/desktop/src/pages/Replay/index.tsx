import { useEffect, useState, useMemo } from "react";
import { 
  Send, 
  FolderPlus, 
  FilePlus, 
  ChevronRight, 
  ChevronDown,
  Folder,
  MoreHorizontal,
  Trash2,
  Copy,
  Pencil,
  FolderInput,
  Loader2,
  Play,
  Save,
  X,
  Plus,
  Search,
  ArrowRight,
  Clock,
  Database,
  WrapText
} from "lucide-react";
import { Button } from "@/components/ui/button";
import { Input } from "@/components/ui/input";
import { Badge } from "@/components/ui/badge";
import { Tabs, TabsContent, TabsList, TabsTrigger } from "@/components/ui/tabs";
import { ScrollArea } from "@/components/ui/scroll-area";
import { Separator } from "@/components/ui/separator";
import {
  DropdownMenu,
  DropdownMenuContent,
  DropdownMenuItem,
  DropdownMenuTrigger,
  DropdownMenuSeparator,
  DropdownMenuSub,
  DropdownMenuSubContent,
  DropdownMenuSubTrigger,
} from "@/components/ui/dropdown-menu";
import {
  AlertDialog,
  AlertDialogAction,
  AlertDialogCancel,
  AlertDialogContent,
  AlertDialogDescription,
  AlertDialogFooter,
  AlertDialogHeader,
  AlertDialogTitle,
} from "@/components/ui/alert-dialog";
import {
  Dialog,
  DialogContent,
  DialogFooter,
  DialogHeader,
  DialogTitle,
} from "@/components/ui/dialog";
import {
  Select,
  SelectContent,
  SelectItem,
  SelectTrigger,
  SelectValue,
} from "@/components/ui/select";
import {
  hasUnsavedReplayEdits,
  useReplayStore,
  Collection,
  SavedRequest,
  CollectionNode,
  KeyValuePair,
  FormDataField,
  RequestBody,
  RequestHistory,
} from "@/stores/replay";
import { ErrorBanner } from "@/components/layout/ErrorBanner";
import { PageHeader } from "@/components/layout/PageHeader";
import { PanelEmptyState } from "@/components/layout/PanelEmptyState";
import { WorkspaceSidebar } from "@/components/layout/WorkspaceSidebar";
import { useDiscardConfirm } from "@/hooks/useDiscardConfirm";
import { parseJsonLossless, RawNumber } from "@/lib/json";
import { cn, getMethodClass, getStatusClass, formatDuration, formatBytes } from "@/lib/utils";

/** What the rename dialog is editing. */
type RenameTarget =
  | { kind: "request"; request: SavedRequest }
  | { kind: "collection"; collection: Collection };

export function ReplayPage() {
  const {
    tree,
    collections,
    selectedRequest,
    currentRequest,
    response,
    history,
    isLoading,
    isExecuting,
    error,
    actionError,
    fetchTree,
    fetchHistory,
    createCollection,
    updateCollection,
    deleteCollection,
    selectRequest,
    createRequest,
    updateRequest,
    renameRequest,
    deleteRequest,
    duplicateRequest,
    moveRequest,
    clearHistory,
    updateCurrentRequest,
    executeRequest,
    loadHistoryItem,
  } = useReplayStore();

  const [newCollectionName, setNewCollectionName] = useState("");
  const [showNewCollection, setShowNewCollection] = useState(false);
  const [expandedCollections, setExpandedCollections] = useState<Set<string>>(new Set());
  const [filter, setFilter] = useState("");
  const [responseTab, setResponseTab] = useState<"response" | "history">("response");

  const [renameTarget, setRenameTarget] = useState<RenameTarget | null>(null);
  const [renameInput, setRenameInput] = useState("");
  const [renameError, setRenameError] = useState<string | null>(null);
  const [collectionToDelete, setCollectionToDelete] = useState<Collection | null>(null);
  const [confirmClearHistory, setConfirmClearHistory] = useState(false);
  const { confirmDiscard, discardDialog } = useDiscardConfirm(hasUnsavedReplayEdits);

  /** Run a store action and show its failure in the error banner. */
  const attempt = async (label: string, action: () => Promise<unknown>) => {
    try {
      await action();
      return true;
    } catch (e) {
      useReplayStore.setState({ actionError: `${label}: ${e}` });
      return false;
    }
  };

  // Filter history for current request
  const currentHistory = useMemo(() => {
    if (!selectedRequest?.id) return history;
    return history.filter(h => h.saved_request_id === selectedRequest.id);
  }, [history, selectedRequest]);

  useEffect(() => {
    fetchTree();
    fetchHistory();
  }, [fetchTree, fetchHistory]);

  const toggleCollection = (id: string) => {
    const next = new Set(expandedCollections);
    if (next.has(id)) {
      next.delete(id);
    } else {
      next.add(id);
    }
    setExpandedCollections(next);
  };

  const handleCreateCollection = async () => {
    if (!newCollectionName.trim()) return;
    const created = await attempt("Failed to create collection", () =>
      createCollection(newCollectionName.trim())
    );
    if (!created) return;
    setNewCollectionName("");
    setShowNewCollection(false);
  };

  const handleNewRequest = (collectionId?: string) =>
    confirmDiscard(() =>
      void attempt("Failed to create request", () =>
        createRequest({
          name: "New Request",
          method: "GET",
          url: "",
        }, collectionId || undefined)
      )
    );

  const handleSave = () =>
    attempt("Failed to save request", () =>
      currentRequest.id ? updateRequest(currentRequest) : createRequest(currentRequest)
    );

  const handleSelect = (request: SavedRequest) => {
    if (request.id === selectedRequest?.id) return;
    confirmDiscard(() => selectRequest(request));
  };

  const handleDelete = (id: string) =>
    void attempt("Failed to delete request", () => deleteRequest(id));

  const handleDuplicate = (id: string) =>
    confirmDiscard(() =>
      void attempt("Failed to duplicate request", () => duplicateRequest(id))
    );

  const handleMove = (id: string, collectionId: string | null) =>
    void attempt("Failed to move request", () => moveRequest(id, collectionId));

  const openRename = (target: RenameTarget) => {
    setRenameTarget(target);
    setRenameInput(target.kind === "request" ? target.request.name : target.collection.name);
    setRenameError(null);
  };

  const handleRename = async () => {
    const name = renameInput.trim();
    if (!renameTarget || !name) return;
    try {
      if (renameTarget.kind === "request") {
        await renameRequest(renameTarget.request, name);
      } else {
        await updateCollection(renameTarget.collection.id, name);
      }
      setRenameTarget(null);
    } catch (e) {
      setRenameError(String(e));
    }
  };

  const collectionTreeIsEmpty = !isLoading && !!tree &&
    tree.root_requests.length === 0 && tree.collections.length === 0;

  const normalizedFilter = filter.trim().toLowerCase();

  const filteredTree = useMemo(() => {
    if (!tree) return null;
    if (!normalizedFilter) return tree;

    const matchesRequest = (req: SavedRequest) =>
      req.name.toLowerCase().includes(normalizedFilter) ||
      req.url.toLowerCase().includes(normalizedFilter) ||
      req.method.toLowerCase().includes(normalizedFilter);

    const filterNode = (node: CollectionNode): CollectionNode | null => {
      const collectionMatches = node.collection.name
        .toLowerCase()
        .includes(normalizedFilter);
      if (collectionMatches) {
        return node;
      }
      const matchingRequests = node.requests.filter(matchesRequest);
      const matchingChildren = node.children
        .map(filterNode)
        .filter((child): child is CollectionNode => child !== null);
      if (matchingRequests.length === 0 && matchingChildren.length === 0) {
        return null;
      }
      return {
        ...node,
        requests: matchingRequests,
        children: matchingChildren,
      };
    };

    return {
      root_requests: tree.root_requests.filter(matchesRequest),
      collections: tree.collections
        .map(filterNode)
        .filter((child): child is CollectionNode => child !== null),
    };
  }, [tree, normalizedFilter]);

  const effectiveExpanded = useMemo(() => {
    if (!normalizedFilter || !filteredTree) return expandedCollections;
    const allIds = new Set(expandedCollections);
    const collectIds = (nodes: CollectionNode[]) => {
      for (const n of nodes) {
        allIds.add(n.collection.id);
        collectIds(n.children);
      }
    };
    collectIds(filteredTree.collections);
    return allIds;
  }, [normalizedFilter, filteredTree, expandedCollections]);

  return (
    <div className="flex h-full flex-col">
      {/* Unified page header */}
      <PageHeader icon={Send} title="Replay" />

      <ErrorBanner
        message={actionError}
        onDismiss={() => useReplayStore.setState({ actionError: null })}
      />

      <div className="flex flex-1 overflow-hidden">
      <WorkspaceSidebar
        title="Collections"
        actions={(
          <>
            <Button 
              variant="ghost" 
              size="icon" 
              className="h-7 w-7"
              title="New Collection"
              aria-label="New collection"
              onClick={() => setShowNewCollection(true)}
            >
              <FolderPlus className="h-3.5 w-3.5" />
            </Button>
            <Button 
              variant="ghost" 
              size="icon" 
              className="h-7 w-7"
              title="New Request"
              aria-label="New request"
              onClick={() => handleNewRequest()}
            >
              <FilePlus className="h-3.5 w-3.5" />
            </Button>
          </>
        )}
        toolbar={(
          <div className="relative">
            <Search className="absolute left-2 top-1/2 h-3 w-3 -translate-y-1/2 text-muted-foreground" />
            <Input 
              placeholder="Filter..." 
              value={filter}
              onChange={(e) => setFilter(e.target.value)}
              className="h-7 bg-background/80 pl-7 text-xs"
            />
          </div>
        )}
      >
        <div className="flex h-full min-h-0 flex-col">
          {showNewCollection && (
            <div className="relative z-10 shrink-0 animate-in border-b bg-background/70 p-2 slide-in-from-top-2 duration-200">
              <div className="flex items-center gap-1.5">
                <Folder className="h-3.5 w-3.5 shrink-0 text-muted-foreground" />
                <Input
                  value={newCollectionName}
                  onChange={(e) => setNewCollectionName(e.target.value)}
                  placeholder="Collection Name"
                  className="h-7 min-w-0 flex-1 text-xs"
                  onKeyDown={(e) => e.key === "Enter" && handleCreateCollection()}
                  autoFocus
                />
                <Button size="icon" variant="ghost" className="h-7 w-7 shrink-0" onClick={handleCreateCollection} aria-label="Create collection">
                  <Plus className="h-3.5 w-3.5" />
                </Button>
                <Button size="icon" variant="ghost" className="h-7 w-7 shrink-0" onClick={() => setShowNewCollection(false)} aria-label="Cancel">
                  <X className="h-3.5 w-3.5" />
                </Button>
              </div>
            </div>
          )}

          <ScrollArea className="min-h-0 flex-1">
          {isLoading ? (
            <div className="flex items-center justify-center p-8">
              <Loader2 className="h-4 w-4 animate-spin text-muted-foreground" />
            </div>
          ) : filteredTree && !collectionTreeIsEmpty ? (
            <div className="p-2 space-y-0.5">
              {/* Root requests */}
              {filteredTree.root_requests.map((request) => (
                <RequestItem
                  key={request.id}
                  request={request}
                  isSelected={selectedRequest?.id === request.id}
                  collections={collections}
                  onSelect={() => handleSelect(request)}
                  onRename={() => openRename({ kind: "request", request })}
                  onMove={(collectionId) => handleMove(request.id, collectionId)}
                  onDelete={() => handleDelete(request.id)}
                  onDuplicate={() => handleDuplicate(request.id)}
                />
              ))}
              
              {/* Collections */}
              {filteredTree.collections.map((node) => (
                <CollectionItem
                  key={node.collection.id}
                  node={node}
                  selectedId={selectedRequest?.id}
                  expanded={effectiveExpanded}
                  onToggle={toggleCollection}
                  collections={collections}
                  onSelect={handleSelect}
                  onRename={openRename}
                  onMove={handleMove}
                  onDelete={handleDelete}
                  onDuplicate={handleDuplicate}
                  onDeleteCollection={setCollectionToDelete}
                  onNewRequest={handleNewRequest}
                />
              ))}
              {normalizedFilter &&
                filteredTree.root_requests.length === 0 &&
                filteredTree.collections.length === 0 && (
                  <div className="p-4 text-center text-xs text-muted-foreground">
                    No matching requests or collections
                  </div>
                )}
            </div>
          ) : null}
          </ScrollArea>

          {collectionTreeIsEmpty && (
            <PanelEmptyState
              icon={Database}
              title="No collections yet"
              compact
              className="pointer-events-none absolute inset-0"
            />
          )}
        </div>
      </WorkspaceSidebar>

      {/* Main Content */}
      <div className="flex-1 flex flex-col min-w-0">
        {currentRequest.id || currentRequest.url ? (
          <>
            {/* URL Bar */}
            <div className="h-12 border-b flex items-center px-4 gap-3 bg-background">
              <div className="flex-1 flex items-center gap-2">
                <Select
                  value={currentRequest.method}
                  onValueChange={(value) => updateCurrentRequest({ method: value })}
                >
                  <SelectTrigger
                    className={cn(
                      "h-8 w-[100px] px-3 text-xs font-mono font-bold",
                      getMethodClass(currentRequest.method)
                    )}
                  >
                    <SelectValue />
                  </SelectTrigger>
                  <SelectContent>
                    {["GET", "POST", "PUT", "PATCH", "DELETE", "HEAD", "OPTIONS"].map((m) => (
                      <SelectItem key={m} value={m} className={cn("text-xs font-mono font-bold", getMethodClass(m))}>
                        {m}
                      </SelectItem>
                    ))}
                  </SelectContent>
                </Select>
                
                <div className="flex-1 relative">
                  <Input
                    value={currentRequest.url}
                    onChange={(e) => updateCurrentRequest({ url: e.target.value })}
                    onKeyDown={(e) => {
                      if (e.key === "Enter" && currentRequest.url.trim() && !isExecuting) {
                        void executeRequest();
                      }
                    }}
                    placeholder="https://api.example.com/endpoint"
                    className="h-8 font-mono text-xs border-muted-foreground/20 focus-visible:ring-primary/20"
                  />
                </div>
              </div>

              <div className="flex items-center gap-2">
                <Button 
                  onClick={executeRequest} 
                  disabled={isExecuting || !currentRequest.url.trim()}
                  className="h-8 px-4 text-xs font-medium gap-1.5"
                >
                  {isExecuting ? (
                    <Loader2 className="h-3.5 w-3.5 animate-spin" />
                  ) : (
                    <Play className="h-3.5 w-3.5 fill-current" />
                  )}
                  Send
                </Button>
                <Separator orientation="vertical" className="h-6" />
                <Button 
                  variant="outline"
                  size="sm" 
                  onClick={handleSave}
                  className="h-8 px-3 text-xs gap-1.5"
                >
                  <Save className="h-3.5 w-3.5" />
                  Save
                </Button>
              </div>
            </div>

            {/* Request/Response Split */}
            <div className="flex-1 flex overflow-hidden">
              {/* Request Panel */}
              <div className="flex-1 border-r overflow-hidden flex flex-col bg-background">
                <Tabs defaultValue="params" className="flex-1 flex flex-col">
                  <div className="border-b px-4 bg-muted/5">
                    <TabsList className="h-9 p-0 bg-transparent gap-4">
                      <TabsTrigger 
                        value="params" 
                        className="h-full rounded-none border-b-2 border-transparent px-2 pb-2 pt-1.5 text-xs data-[state=active]:border-primary data-[state=active]:bg-transparent data-[state=active]:shadow-none font-medium text-muted-foreground data-[state=active]:text-foreground"
                      >
                        Params
                      </TabsTrigger>
                      <TabsTrigger 
                        value="headers"
                        className="h-full rounded-none border-b-2 border-transparent px-2 pb-2 pt-1.5 text-xs data-[state=active]:border-primary data-[state=active]:bg-transparent data-[state=active]:shadow-none font-medium text-muted-foreground data-[state=active]:text-foreground"
                      >
                        Headers
                      </TabsTrigger>
                      <TabsTrigger 
                        value="body"
                        className="h-full rounded-none border-b-2 border-transparent px-2 pb-2 pt-1.5 text-xs data-[state=active]:border-primary data-[state=active]:bg-transparent data-[state=active]:shadow-none font-medium text-muted-foreground data-[state=active]:text-foreground"
                      >
                        Body
                      </TabsTrigger>
                    </TabsList>
                  </div>

                  <TabsContent value="params" className="flex-1 overflow-auto m-0 p-4">
                    <KeyValueEditor
                      items={currentRequest.query_params}
                      onChange={(query_params) => updateCurrentRequest({ query_params })}
                      placeholder="Add query parameter"
                      showDescription
                    />
                  </TabsContent>

                  <TabsContent value="headers" className="flex-1 overflow-auto m-0 p-4">
                    <KeyValueEditor
                      items={currentRequest.headers}
                      onChange={(headers) => updateCurrentRequest({ headers })}
                      placeholder="Add header"
                      showDescription
                    />
                  </TabsContent>

                  <TabsContent value="body" className="flex-1 overflow-auto m-0 p-4">
                    <BodyEditor
                      body={currentRequest.body}
                      onChange={(body) => updateCurrentRequest({ body })}
                    />
                  </TabsContent>
                </Tabs>
              </div>

              {/* Response Panel */}
              <div className="flex-1 overflow-hidden flex flex-col bg-muted/5">
                {/* Panel Header with Response/History toggle */}
                <div className="h-10 border-b px-4 flex items-center justify-between bg-muted/10">
                  <div className="flex items-center gap-4">
                    <button
                      onClick={() => setResponseTab("response")}
                      className={cn(
                        "text-xs font-semibold uppercase tracking-wider transition-colors",
                        responseTab === "response" ? "text-foreground" : "text-muted-foreground hover:text-foreground"
                      )}
                    >
                      Response
                    </button>
                    <button
                      onClick={() => setResponseTab("history")}
                      className={cn(
                        "text-xs font-semibold uppercase tracking-wider transition-colors flex items-center gap-1.5",
                        responseTab === "history" ? "text-foreground" : "text-muted-foreground hover:text-foreground"
                      )}
                    >
                      <Clock className="h-3 w-3" />
                      History
                      {currentHistory.length > 0 && (
                        <Badge variant="secondary" className="h-4 min-w-4 px-1 text-[9px]">
                          {currentHistory.length}
                        </Badge>
                      )}
                    </button>
                  </div>
                  {responseTab === "history" && history.length > 0 && (
                    <Button
                      variant="ghost"
                      size="sm"
                      className="h-6 px-2 gap-1 text-[11px] text-muted-foreground hover:text-destructive"
                      onClick={() => setConfirmClearHistory(true)}
                    >
                      <Trash2 className="h-3 w-3" />
                      Clear
                    </Button>
                  )}
                  {responseTab === "response" && response && (
                    <div className="flex items-center gap-3 text-xs">
                      <Badge variant="outline" className={cn("rounded-sm px-1.5 py-0.5", getStatusClass(response.status))}>
                        {response.status} {response.statusText}
                      </Badge>
                      <div className="flex items-center gap-1.5 text-muted-foreground">
                        <Clock className="h-3 w-3" />
                        <span>{formatDuration(response.durationMs)}</span>
                      </div>
                      <div className="flex items-center gap-1.5 text-muted-foreground">
                        <ArrowRight className="h-3 w-3" />
                        <span>{formatBytes(response.bodySize)}</span>
                      </div>
                    </div>
                  )}
                </div>

                {responseTab === "response" ? (
                  <ScrollArea className="flex-1">
                    {error ? (
                      <div className="p-6">
                        <div className="rounded-md bg-destructive/10 p-4 border border-destructive/20">
                          <div className="flex items-center gap-2 text-destructive mb-2">
                            <X className="h-4 w-4" />
                            <h4 className="text-sm font-semibold">Request Failed</h4>
                          </div>
                          <p className="text-xs text-destructive/80 font-mono">{error}</p>
                        </div>
                      </div>
                    ) : response ? (
                      <Tabs defaultValue="body" className="flex-1">
                        <div className="border-b px-4 bg-background/50">
                          <TabsList className="h-8 p-0 bg-transparent gap-4">
                            <TabsTrigger 
                              value="body"
                              className="h-full rounded-none border-b-2 border-transparent px-2 text-xs data-[state=active]:border-primary data-[state=active]:bg-transparent data-[state=active]:shadow-none font-medium text-muted-foreground data-[state=active]:text-foreground"
                            >
                              Body
                            </TabsTrigger>
                            <TabsTrigger 
                              value="headers"
                              className="h-full rounded-none border-b-2 border-transparent px-2 text-xs data-[state=active]:border-primary data-[state=active]:bg-transparent data-[state=active]:shadow-none font-medium text-muted-foreground data-[state=active]:text-foreground"
                            >
                              Headers
                            </TabsTrigger>
                          </TabsList>
                        </div>

                        <TabsContent value="body" className="m-0 p-0 relative group">
                          <div className="absolute top-2 right-2 opacity-0 group-hover:opacity-100 transition-opacity z-10 flex gap-1">
                            <Button 
                              variant="secondary" 
                              size="sm" 
                              className="h-6 text-[10px] gap-1 shadow-sm"
                              onClick={() => navigator.clipboard.writeText(response.body ?? "")}
                            >
                              <Copy className="h-3 w-3" />
                              Copy
                            </Button>
                          </div>
                          <ResponseBodyView 
                            body={response.body} 
                            contentType={response.contentType} 
                            bodyIsBase64={response.bodyIsBase64}
                          />
                        </TabsContent>

                        <TabsContent value="headers" className="m-0 p-4">
                          <div className="grid gap-2">
                            {Object.entries(response.headers).map(([key, value]) => (
                              <div key={key} className="flex gap-3 text-xs border-b border-border/40 pb-1.5 last:border-0">
                                <span className="font-semibold text-muted-foreground min-w-[120px] shrink-0">{key}</span>
                                <span className="break-all font-mono text-foreground/80">{value}</span>
                              </div>
                            ))}
                          </div>
                        </TabsContent>
                      </Tabs>
                    ) : (
                      <PanelEmptyState
                        icon={Send}
                        title="Ready to send request"
                        description="Enter URL and method to start"
                        className="min-h-[300px] h-[calc(100vh-200px)]"
                      />
                    )}
                  </ScrollArea>
                ) : (
                  <HistoryPanel 
                    history={currentHistory} 
                    onSelect={(item) => confirmDiscard(() => loadHistoryItem(item))}
                  />
                )}
              </div>
            </div>
          </>
        ) : (
          <PanelEmptyState
            icon={Send}
            title="Request Replay"
            description="Send and save HTTP requests."
            action={(
              <div className="flex items-center justify-center gap-3">
                <Button onClick={() => handleNewRequest()} className="gap-2">
                  <FilePlus className="h-4 w-4" />
                  Create Request
                </Button>
                <Button variant="outline" onClick={() => setShowNewCollection(true)} className="gap-2">
                  <FolderPlus className="h-4 w-4" />
                  New Collection
                </Button>
              </div>
            )}
            className="flex-1 bg-muted/5"
          />
        )}
      </div>
      </div>

      {discardDialog}

      {/* Rename request / collection */}
      <Dialog open={!!renameTarget} onOpenChange={(open) => !open && setRenameTarget(null)}>
        <DialogContent className="sm:max-w-[400px]" aria-describedby={undefined}>
          <DialogHeader>
            <DialogTitle>
              {renameTarget?.kind === "collection" ? "Rename Collection" : "Rename Request"}
            </DialogTitle>
          </DialogHeader>
          <div className="py-4">
            <Input
              value={renameInput}
              onChange={(e) => setRenameInput(e.target.value)}
              onKeyDown={(e) => e.key === "Enter" && void handleRename()}
              autoFocus
            />
            {renameError && <p className="mt-2 text-xs text-destructive break-all">{renameError}</p>}
          </div>
          <DialogFooter>
            <Button variant="outline" onClick={() => setRenameTarget(null)}>
              Cancel
            </Button>
            <Button onClick={() => void handleRename()} disabled={!renameInput.trim()}>
              Rename
            </Button>
          </DialogFooter>
        </DialogContent>
      </Dialog>

      <AlertDialog
        open={!!collectionToDelete}
        onOpenChange={(open) => !open && setCollectionToDelete(null)}
      >
        <AlertDialogContent>
          <AlertDialogHeader>
            <AlertDialogTitle>Delete Collection</AlertDialogTitle>
            <AlertDialogDescription>
              Delete "{collectionToDelete?.name}" and every request and sub-collection in it?
              This action cannot be undone.
            </AlertDialogDescription>
          </AlertDialogHeader>
          <AlertDialogFooter>
            <AlertDialogCancel>Cancel</AlertDialogCancel>
            <AlertDialogAction
              onClick={() => {
                const id = collectionToDelete?.id;
                if (id) void attempt("Failed to delete collection", () => deleteCollection(id));
              }}
              className="bg-destructive text-destructive-foreground hover:bg-destructive/90"
            >
              Delete
            </AlertDialogAction>
          </AlertDialogFooter>
        </AlertDialogContent>
      </AlertDialog>

      <AlertDialog open={confirmClearHistory} onOpenChange={setConfirmClearHistory}>
        <AlertDialogContent>
          <AlertDialogHeader>
            <AlertDialogTitle>Clear History</AlertDialogTitle>
            <AlertDialogDescription>
              Delete the replay history of all requests? This action cannot be undone.
            </AlertDialogDescription>
          </AlertDialogHeader>
          <AlertDialogFooter>
            <AlertDialogCancel>Cancel</AlertDialogCancel>
            <AlertDialogAction
              onClick={() => void attempt("Failed to clear history", clearHistory)}
              className="bg-destructive text-destructive-foreground hover:bg-destructive/90"
            >
              Clear
            </AlertDialogAction>
          </AlertDialogFooter>
        </AlertDialogContent>
      </AlertDialog>
    </div>
  );
}

// Collection Tree Item
interface CollectionItemProps {
  node: CollectionNode;
  selectedId?: string;
  expanded: Set<string>;
  onToggle: (id: string) => void;
  collections: Collection[];
  onSelect: (request: SavedRequest) => void;
  onRename: (target: RenameTarget) => void;
  onMove: (id: string, collectionId: string | null) => void;
  onDelete: (id: string) => void;
  onDuplicate: (id: string) => void;
  onDeleteCollection: (collection: Collection) => void;
  onNewRequest: (collectionId: string) => void;
  depth?: number;
}

function CollectionItem({
  node,
  selectedId,
  expanded,
  onToggle,
  collections,
  onSelect,
  onRename,
  onMove,
  onDelete,
  onDuplicate,
  onDeleteCollection,
  onNewRequest,
  depth = 0,
}: CollectionItemProps) {
  const isExpanded = expanded.has(node.collection.id);

  return (
    <div>
      <div 
        className="flex items-center gap-1.5 py-1.5 px-2 rounded-md hover:bg-muted/60 cursor-pointer group transition-colors select-none"
        style={{ paddingLeft: depth * 12 + 8 }}
      >
        <button 
          onClick={(e) => { e.stopPropagation(); onToggle(node.collection.id); }}
          className="p-0.5 hover:bg-muted rounded-sm transition-colors text-muted-foreground"
        >
          {isExpanded ? <ChevronDown className="h-3 w-3" /> : <ChevronRight className="h-3 w-3" />}
        </button>
        <div
          className="flex flex-1 min-w-0 items-center gap-1.5"
          onClick={() => onToggle(node.collection.id)}
        >
          <Folder className="h-3.5 w-3.5 shrink-0 text-muted-foreground" />
          <span className="text-xs font-medium flex-1 truncate text-foreground/80">{node.collection.name}</span>
        </div>
        
        <DropdownMenu>
          <DropdownMenuTrigger asChild>
            <Button variant="ghost" size="icon" className="opacity-0 group-hover:opacity-100 h-5 w-5 hover:bg-muted">
              <MoreHorizontal className="h-3 w-3" />
            </Button>
          </DropdownMenuTrigger>
          <DropdownMenuContent align="end" className="w-40">
            <DropdownMenuItem onClick={() => onNewRequest(node.collection.id)}>
              <FilePlus className="h-3.5 w-3.5 mr-2" />
              New Request
            </DropdownMenuItem>
            <DropdownMenuItem onClick={() => onRename({ kind: "collection", collection: node.collection })}>
              <Pencil className="h-3.5 w-3.5 mr-2" />
              Rename
            </DropdownMenuItem>
            <DropdownMenuSeparator />
            <DropdownMenuItem onClick={() => onDeleteCollection(node.collection)} className="text-destructive focus:text-destructive">
              <Trash2 className="h-3.5 w-3.5 mr-2" />
              Delete
            </DropdownMenuItem>
          </DropdownMenuContent>
        </DropdownMenu>
      </div>

      {isExpanded && (
        <div>
          {node.requests.map((request) => (
            <RequestItem
              key={request.id}
              request={request}
              isSelected={selectedId === request.id}
              collections={collections}
              onSelect={() => onSelect(request)}
              onRename={() => onRename({ kind: "request", request })}
              onMove={(collectionId) => onMove(request.id, collectionId)}
              onDelete={() => onDelete(request.id)}
              onDuplicate={() => onDuplicate(request.id)}
              depth={depth + 1}
            />
          ))}
          {node.children.map((child) => (
            <CollectionItem
              key={child.collection.id}
              node={child}
              selectedId={selectedId}
              expanded={expanded}
              onToggle={onToggle}
              collections={collections}
              onSelect={onSelect}
              onRename={onRename}
              onMove={onMove}
              onDelete={onDelete}
              onDuplicate={onDuplicate}
              onDeleteCollection={onDeleteCollection}
              onNewRequest={onNewRequest}
              depth={depth + 1}
            />
          ))}
        </div>
      )}
    </div>
  );
}

// Request Item
interface RequestItemProps {
  request: SavedRequest;
  isSelected: boolean;
  collections: Collection[];
  onSelect: () => void;
  onRename: () => void;
  onMove: (collectionId: string | null) => void;
  onDelete: () => void;
  onDuplicate: () => void;
  depth?: number;
}

function RequestItem({
  request,
  isSelected,
  collections,
  onSelect,
  onRename,
  onMove,
  onDelete,
  onDuplicate,
  depth = 0,
}: RequestItemProps) {
  return (
    <div
      className={cn(
        "flex items-center gap-2 py-1.5 px-2 rounded-md cursor-pointer group transition-colors select-none",
        isSelected ? "bg-primary/10 text-primary font-medium" : "hover:bg-muted/60 text-muted-foreground"
      )}
      style={{ paddingLeft: depth * 12 + 20 }}
      onClick={onSelect}
    >
      <span className={cn("text-[9px] font-mono font-bold uppercase w-8 shrink-0", 
        request.method === "GET" ? "text-blue-500" :
        request.method === "POST" ? "text-green-500" :
        request.method === "PUT" ? "text-orange-500" :
        request.method === "DELETE" ? "text-red-500" : "text-muted-foreground"
      )}>
        {request.method.substring(0, 4)}
      </span>
      <span className="text-xs flex-1 truncate">{request.name}</span>
      
      <DropdownMenu>
        <DropdownMenuTrigger asChild onClick={(e) => e.stopPropagation()}>
          <Button variant="ghost" size="icon" className="opacity-0 group-hover:opacity-100 h-5 w-5 hover:bg-background/50">
            <MoreHorizontal className="h-3 w-3" />
          </Button>
        </DropdownMenuTrigger>
        <DropdownMenuContent align="end" className="w-40">
          <DropdownMenuItem onClick={(e) => { e.stopPropagation(); onDuplicate(); }}>
            <Copy className="h-3.5 w-3.5 mr-2" />
            Duplicate
          </DropdownMenuItem>
          <DropdownMenuItem onClick={(e) => { e.stopPropagation(); onRename(); }}>
            <Pencil className="h-3.5 w-3.5 mr-2" />
            Rename
          </DropdownMenuItem>
          {(collections.length > 0 || request.collection_id) && (
            <DropdownMenuSub>
              <DropdownMenuSubTrigger onClick={(e) => e.stopPropagation()}>
                <FolderInput className="h-3.5 w-3.5 mr-2" />
                Move to
              </DropdownMenuSubTrigger>
              <DropdownMenuSubContent
                className="max-h-64 overflow-y-auto"
                onClick={(e) => e.stopPropagation()}
              >
                <DropdownMenuItem
                  disabled={!request.collection_id}
                  onClick={() => onMove(null)}
                >
                  No collection
                </DropdownMenuItem>
                {collections.map((collection) => (
                  <DropdownMenuItem
                    key={collection.id}
                    disabled={collection.id === request.collection_id}
                    onClick={() => onMove(collection.id)}
                  >
                    {collection.name}
                  </DropdownMenuItem>
                ))}
              </DropdownMenuSubContent>
            </DropdownMenuSub>
          )}
          <DropdownMenuSeparator />
          <DropdownMenuItem onClick={(e) => { e.stopPropagation(); onDelete(); }} className="text-destructive focus:text-destructive">
            <Trash2 className="h-3.5 w-3.5 mr-2" />
            Delete
          </DropdownMenuItem>
        </DropdownMenuContent>
      </DropdownMenu>
    </div>
  );
}

// Key-Value Editor (Postman-style)
interface KeyValueEditorProps {
  items: KeyValuePair[];
  onChange: (items: KeyValuePair[]) => void;
  placeholder?: string;
  showDescription?: boolean;
}

function KeyValueEditor({ items, onChange, placeholder, showDescription = false }: KeyValueEditorProps) {
  const addItem = () => {
    onChange([...items, { key: "", value: "", enabled: true, description: "" }]);
  };

  const updateItem = (index: number, updates: Partial<KeyValuePair>) => {
    const next = [...items];
    next[index] = { ...next[index], ...updates };
    onChange(next);
  };

  const removeItem = (index: number) => {
    onChange(items.filter((_, i) => i !== index));
  };

  const toggleAll = (enabled: boolean) => {
    onChange(items.map(item => ({ ...item, enabled })));
  };

  const removeAll = () => {
    onChange([]);
  };

  const enabledCount = items.filter(i => i.enabled).length;

  return (
    <div className="space-y-0">
      {/* Header row */}
      <div className="flex items-center gap-2 px-2 py-1.5 bg-muted/30 rounded-t border border-b-0 text-xs font-medium text-muted-foreground">
        <div className="w-5 flex items-center justify-center">
          <input
            type="checkbox"
            checked={items.length > 0 && enabledCount === items.length}
            ref={(el) => {
              if (el) el.indeterminate = enabledCount > 0 && enabledCount < items.length;
            }}
            onChange={(e) => toggleAll(e.target.checked)}
            className="h-3.5 w-3.5 rounded border-muted-foreground/30 text-primary focus:ring-primary/20"
            disabled={items.length === 0}
          />
        </div>
        <div className="flex-1 min-w-[100px]">Key</div>
        <div className="flex-1 min-w-[100px]">Value</div>
        {showDescription && <div className="flex-1 min-w-[80px]">Description</div>}
        <div className="w-8 flex items-center justify-center">
          {items.length > 0 && (
            <Button
              variant="ghost"
              size="icon"
              onClick={removeAll}
              className="h-5 w-5 hover:text-destructive"
              title="Remove all"
            >
              <Trash2 className="h-3 w-3" />
            </Button>
          )}
        </div>
      </div>
      
      {/* Items */}
      <div className="border border-t-0 rounded-b divide-y divide-border/50">
        {items.map((item, index) => (
          <div 
            key={index} 
            className={cn(
              "flex items-center gap-2 px-2 py-1 group transition-colors",
              !item.enabled && "bg-muted/20"
            )}
          >
            <div className="w-5 flex items-center justify-center">
              <input
                type="checkbox"
                checked={item.enabled}
                onChange={(e) => updateItem(index, { enabled: e.target.checked })}
                className="h-3.5 w-3.5 rounded border-muted-foreground/30 text-primary focus:ring-primary/20"
              />
            </div>
            <input
              value={item.key}
              onChange={(e) => updateItem(index, { key: e.target.value })}
              placeholder="Key"
              className={cn(
                "flex-1 min-w-[100px] h-7 px-2 text-xs font-mono bg-transparent border-0 focus:ring-1 focus:ring-primary/30 rounded",
                !item.enabled && "opacity-50"
              )}
            />
            <input
              value={item.value}
              onChange={(e) => updateItem(index, { value: e.target.value })}
              placeholder="Value"
              className={cn(
                "flex-1 min-w-[100px] h-7 px-2 text-xs font-mono bg-transparent border-0 focus:ring-1 focus:ring-primary/30 rounded",
                !item.enabled && "opacity-50"
              )}
            />
            {showDescription && (
              <input
                value={item.description || ""}
                onChange={(e) => updateItem(index, { description: e.target.value })}
                placeholder="Description"
                className={cn(
                  "flex-1 min-w-[80px] h-7 px-2 text-xs bg-transparent border-0 focus:ring-1 focus:ring-primary/30 rounded text-muted-foreground",
                  !item.enabled && "opacity-50"
                )}
              />
            )}
            <div className="w-8 flex items-center justify-center">
              <Button 
                variant="ghost" 
                size="icon" 
                onClick={() => removeItem(index)}
                className="h-6 w-6 opacity-0 group-hover:opacity-100 transition-opacity hover:text-destructive hover:bg-destructive/10"
              >
                <Trash2 className="h-3 w-3" />
              </Button>
            </div>
          </div>
        ))}
        
        {/* Add row */}
        <div 
          className="flex items-center gap-2 px-2 py-1 cursor-pointer hover:bg-muted/30 transition-colors"
          onClick={addItem}
        >
          <div className="w-5 flex items-center justify-center">
            <Plus className="h-3 w-3 text-muted-foreground" />
          </div>
          <span className="text-xs text-muted-foreground">
            {placeholder || "Add new parameter"}
          </span>
        </div>
      </div>
      
      {/* Stats */}
      {items.length > 0 && (
        <div className="flex items-center gap-2 px-2 pt-2 text-[10px] text-muted-foreground">
          <span>{items.length} parameter{items.length !== 1 ? "s" : ""}</span>
          {enabledCount !== items.length && (
            <span>({enabledCount} enabled)</span>
          )}
        </div>
      )}
    </div>
  );
}

// Body Editor
interface BodyEditorProps {
  body: RequestBody;
  onChange: (body: RequestBody) => void;
}

function BodyEditor({ body, onChange }: BodyEditorProps) {
  const bodyType = body.type;
  const bodyTypes = [
    "none",
    "raw",
    "json",
    "form-data",
    "x-www-form-urlencoded",
    "binary",
  ] as const;

  return (
    <div className="space-y-4">
      <div className="flex flex-wrap gap-1 p-1 bg-muted/20 rounded-md w-full">
        {bodyTypes.map((type) => (
          <Button
            key={type}
            variant={bodyType === type ? "secondary" : "ghost"}
            size="sm"
            className="h-7 text-xs px-3"
            onClick={() => {
              if (type === "none") {
                onChange({ type: "none" });
              } else if (type === "raw") {
                onChange({ type: "raw", content: "", contentType: "text/plain" });
              } else if (type === "json") {
                onChange({ type: "json", content: "{}" });
              } else if (type === "form-data") {
                onChange({ type: "form-data", fields: [] });
              } else if (type === "x-www-form-urlencoded") {
                onChange({ type: "x-www-form-urlencoded", fields: [] });
              } else if (type === "binary") {
                onChange({ type: "binary" });
              }
            }}
          >
            {type === "x-www-form-urlencoded"
              ? "URL Encoded"
              : type === "form-data"
                ? "Form Data"
                : type.charAt(0).toUpperCase() + type.slice(1)}
          </Button>
        ))}
      </div>

      <div className="border rounded-md min-h-[200px] relative bg-background">
        {body.type === "raw" && (
          <div>
            <div className="border-b p-2">
              <Input
                value={body.contentType}
                onChange={(e) => onChange({ ...body, contentType: e.target.value })}
                placeholder="text/plain"
                className="h-7 text-xs font-mono"
                aria-label="Raw body content type"
              />
            </div>
            <textarea
              value={body.content}
              onChange={(e) => onChange({ ...body, content: e.target.value })}
              placeholder="Raw body content"
              className="w-full min-h-[200px] p-3 text-xs font-mono bg-transparent border-none resize-y focus:ring-0 outline-none"
            />
          </div>
        )}

        {body.type === "json" && (
          <textarea
            value={body.content}
            onChange={(e) => onChange({ ...body, content: e.target.value })}
            placeholder='{"key": "value"}'
            className="w-full h-full min-h-[200px] p-3 text-xs font-mono bg-transparent border-none resize-y focus:ring-0 outline-none"
          />
        )}

        {body.type === "x-www-form-urlencoded" && (
          <div className="p-4">
            <KeyValueEditor
              items={body.fields}
              onChange={(fields) => onChange({ ...body, fields })}
              placeholder="Add Form Field"
            />
          </div>
        )}

        {body.type === "form-data" && (
          <FormDataEditor
            fields={body.fields}
            onChange={(fields) => onChange({ ...body, fields })}
          />
        )}

        {body.type === "binary" && (
          <BinaryBodyEditor body={body} onChange={onChange} />
        )}

        {body.type === "none" && (
          <div className="flex flex-col items-center justify-center min-h-[200px] text-muted-foreground/50">
            <p className="text-xs">This request does not have a body</p>
          </div>
        )}
      </div>
    </div>
  );
}

function FormDataEditor({
  fields,
  onChange,
}: {
  fields: FormDataField[];
  onChange: (fields: FormDataField[]) => void;
}) {
  const updateField = (index: number, update: Partial<FormDataField>) => {
    const next = [...fields];
    next[index] = { ...next[index], ...update };
    onChange(next);
  };

  const selectFile = async (index: number, file: File | undefined) => {
    if (!file) return;
    updateField(index, {
      type: "file",
      value: await fileToBase64(file),
      fileName: file.name,
      contentType: file.type || "application/octet-stream",
    });
  };

  return (
    <div className="p-3 space-y-2">
      {fields.map((field, index) => (
        <div key={index} className="grid grid-cols-[20px_84px_minmax(100px,1fr)_minmax(120px,1.4fr)_28px] items-center gap-2">
          <input
            type="checkbox"
            checked={field.enabled}
            onChange={(e) => updateField(index, { enabled: e.target.checked })}
            aria-label={`Enable form field ${index + 1}`}
          />
          <Select
            value={field.type}
            onValueChange={(type: "text" | "file") => updateField(index, {
              type,
              value: "",
              fileName: undefined,
              contentType: undefined,
            })}
          >
            <SelectTrigger className="h-7 text-xs"><SelectValue /></SelectTrigger>
            <SelectContent>
              <SelectItem value="text">Text</SelectItem>
              <SelectItem value="file">File</SelectItem>
            </SelectContent>
          </Select>
          <Input
            value={field.key}
            onChange={(e) => updateField(index, { key: e.target.value })}
            placeholder="Key"
            className="h-7 text-xs"
          />
          {field.type === "text" ? (
            <Input
              value={field.value}
              onChange={(e) => updateField(index, { value: e.target.value })}
              placeholder="Value"
              className="h-7 text-xs"
            />
          ) : (
            <label className="flex h-7 cursor-pointer items-center truncate rounded border px-2 text-xs text-muted-foreground hover:bg-muted/50">
              <input
                type="file"
                className="sr-only"
                onChange={(e) => void selectFile(index, e.target.files?.[0])}
              />
              {field.fileName || "Choose file"}
            </label>
          )}
          <Button
            variant="ghost"
            size="icon"
            className="h-7 w-7"
            onClick={() => onChange(fields.filter((_, fieldIndex) => fieldIndex !== index))}
            title="Remove field"
          >
            <Trash2 className="h-3.5 w-3.5" />
          </Button>
        </div>
      ))}
      <Button
        variant="outline"
        size="sm"
        className="h-7 text-xs gap-1.5"
        onClick={() => onChange([
          ...fields,
          { key: "", value: "", type: "text", enabled: true },
        ])}
      >
        <Plus className="h-3.5 w-3.5" />
        Add field
      </Button>
    </div>
  );
}

function BinaryBodyEditor({
  body,
  onChange,
}: {
  body: Extract<RequestBody, { type: "binary" }>;
  onChange: (body: RequestBody) => void;
}) {
  const size = body.data ? Math.floor((body.data.length * 3) / 4) : 0;

  return (
    <div className="flex min-h-[200px] flex-col items-center justify-center gap-3 p-6 text-center">
      <label className="cursor-pointer rounded border bg-background px-3 py-2 text-xs hover:bg-muted/50">
        <input
          type="file"
          className="sr-only"
          onChange={async (e) => {
            const file = e.target.files?.[0];
            if (!file) return;
            onChange({
              type: "binary",
              fileName: file.name,
              data: await fileToBase64(file),
            });
          }}
        />
        Choose binary file
      </label>
      {body.fileName && (
        <div className="text-xs text-muted-foreground">
          <span className="font-medium text-foreground">{body.fileName}</span>
          {size > 0 && <span> · {formatBytes(size)}</span>}
        </div>
      )}
    </div>
  );
}

async function fileToBase64(file: File): Promise<string> {
  const bytes = new Uint8Array(await file.arrayBuffer());
  const chunkSize = 0x8000;
  let binary = "";
  for (let offset = 0; offset < bytes.length; offset += chunkSize) {
    binary += String.fromCharCode(...bytes.subarray(offset, offset + chunkSize));
  }
  return btoa(binary);
}

// Response Body View with syntax highlighting
interface ResponseBodyViewProps {
  body: string | null;
  contentType: string | null;
  bodyIsBase64?: boolean;
}

function ResponseBodyView({ body, contentType, bodyIsBase64 = false }: ResponseBodyViewProps) {
  const [wordWrap, setWordWrap] = useState(true);

  const { isJson, highlighted } = useMemo(() => {
    if (!body) {
      return { isJson: false, highlighted: "" };
    }

    const normalizedContentType = contentType?.toLowerCase() || "";
    const trimmed = body.trim();
    const isJsonContent = !bodyIsBase64 && (
      normalizedContentType.includes("json") ||
      trimmed.startsWith("{") ||
      trimmed.startsWith("[")
    );

    let html: string;
    if (isJsonContent) {
      try {
        const parsed = parseJsonLossless(body);
        html = highlightJson(parsed, 0);
      } catch {
        // Not valid JSON, show as-is
        html = escapeHtml(body);
      }
    } else {
      html = escapeHtml(body);
    }

    return { isJson: isJsonContent, highlighted: html };
  }, [body, bodyIsBase64, contentType]);

  if (!body) {
    return (
      <div className="flex items-center justify-center min-h-[200px] text-muted-foreground italic text-sm">
        (empty response)
      </div>
    );
  }

  return (
    <div className="relative">
      {bodyIsBase64 && (
        <div className="border-b bg-muted/30 px-4 py-2 text-[11px] text-muted-foreground">
          Binary response shown as Base64.
        </div>
      )}
      <div className="absolute top-2 right-12 z-10">
        <Button
          variant="ghost"
          size="sm"
          className="h-6 w-6 p-0"
          onClick={() => setWordWrap(!wordWrap)}
          title={wordWrap ? "Disable word wrap" : "Enable word wrap"}
        >
          <WrapText className={cn("h-3 w-3", wordWrap && "text-primary")} />
        </Button>
      </div>
      <pre 
        className={cn(
          "text-[11px] font-mono p-4 overflow-auto min-h-[200px] max-h-[60vh] bg-background/50",
          wordWrap && "whitespace-pre-wrap break-all"
        )}
      >
        {isJson ? (
          <code dangerouslySetInnerHTML={{ __html: highlighted }} />
        ) : (
          body
        )}
      </pre>
    </div>
  );
}

// JSON syntax highlighting
function highlightJson(value: unknown, indent: number): string {
  const spaces = "  ".repeat(indent);

  if (value === null) {
    return `<span class="text-orange-500">null</span>`;
  }

  if (typeof value === "boolean") {
    return `<span class="text-orange-500">${value}</span>`;
  }

  if (typeof value === "number") {
    return `<span class="text-emerald-500">${value}</span>`;
  }

  if (value instanceof RawNumber) {
    return `<span class="text-emerald-500">${value.source}</span>`;
  }

  if (typeof value === "string") {
    const escaped = escapeHtml(JSON.stringify(value));
    if (value.match(/^https?:\/\//)) {
      return `<span class="text-sky-500">${escaped}</span>`;
    }
    return `<span class="text-amber-500">${escaped}</span>`;
  }

  if (Array.isArray(value)) {
    if (value.length === 0) {
      return "[]";
    }
    const items = value.map((item) => `${spaces}  ${highlightJson(item, indent + 1)}`);
    return `[\n${items.join(",\n")}\n${spaces}]`;
  }

  if (typeof value === "object") {
    const entries = Object.entries(value as Record<string, unknown>);
    if (entries.length === 0) {
      return "{}";
    }
    const items = entries.map(([key, val]) => {
      return `${spaces}  <span class="text-purple-500">${escapeHtml(JSON.stringify(key))}</span>: ${highlightJson(val, indent + 1)}`;
    });
    return `{\n${items.join(",\n")}\n${spaces}}`;
  }

  return String(value);
}

function escapeHtml(text: string): string {
  return text
    .replace(/&/g, "&amp;")
    .replace(/</g, "&lt;")
    .replace(/>/g, "&gt;")
    .replace(/"/g, "&quot;")
    .replace(/'/g, "&#039;");
}

// History Panel Component
interface HistoryPanelProps {
  history: RequestHistory[];
  onSelect: (item: RequestHistory) => void;
}

function HistoryPanel({ history, onSelect }: HistoryPanelProps) {
  const [selectedHistoryId, setSelectedHistoryId] = useState<string | null>(null);
  const selectedItem = history.find(h => h.id === selectedHistoryId);

  const formatDate = (timestamp: number) => {
    const date = new Date(timestamp);
    const now = new Date();
    const isToday = date.toDateString() === now.toDateString();
    
    if (isToday) {
      return date.toLocaleTimeString([], { hour: '2-digit', minute: '2-digit', second: '2-digit' });
    }
    return date.toLocaleDateString([], { month: 'short', day: 'numeric' }) + ' ' + 
           date.toLocaleTimeString([], { hour: '2-digit', minute: '2-digit' });
  };

  if (history.length === 0) {
    return (
      <PanelEmptyState
        icon={Clock}
        title="No history yet"
        description="Send a request to see its history here"
        className="min-h-[300px] h-[calc(100vh-200px)]"
      />
    );
  }

  return (
    <div className="flex h-full">
      {/* History List */}
      <div className="w-72 border-r flex flex-col">
        <ScrollArea className="flex-1">
          <div className="p-2 space-y-1">
            {history.map((item) => (
              <div
                key={item.id}
                onClick={() => setSelectedHistoryId(item.id)}
                className={cn(
                  "p-2 rounded-md cursor-pointer transition-colors",
                  selectedHistoryId === item.id
                    ? "bg-primary/10 border border-primary/20"
                    : "hover:bg-muted/50"
                )}
              >
                <div className="flex items-center justify-between mb-1">
                  <div className="flex items-center gap-2">
                    <span className={cn("text-[9px] font-mono font-bold", getMethodClass(item.request.method))}>
                      {item.request.method}
                    </span>
                    {item.response && (
                      <Badge 
                        variant="outline" 
                        className={cn("h-4 px-1 text-[9px]", getStatusClass(item.response.status))}
                      >
                        {item.response.status}
                      </Badge>
                    )}
                    {item.error && (
                      <Badge variant="destructive" className="h-4 px-1 text-[9px]">
                        Error
                      </Badge>
                    )}
                  </div>
                  <span className="text-[10px] text-muted-foreground">
                    {formatDate(item.executed_at)}
                  </span>
                </div>
                <div className="text-xs text-muted-foreground truncate font-mono">
                  {item.request.url}
                </div>
                {item.response && (
                  <div className="flex items-center gap-2 mt-1 text-[10px] text-muted-foreground">
                    <span>{formatDuration(item.response.durationMs)}</span>
                    <span>{formatBytes(item.response.bodySize)}</span>
                  </div>
                )}
              </div>
            ))}
          </div>
        </ScrollArea>
      </div>

      {/* History Detail */}
      <div className="flex-1 overflow-hidden">
        {selectedItem ? (
          <div className="h-full flex flex-col">
            <div className="p-3 border-b bg-muted/5 flex items-center justify-between">
              <div className="flex items-center gap-2">
                <span className={cn("text-xs font-mono font-bold", getMethodClass(selectedItem.request.method))}>
                  {selectedItem.request.method}
                </span>
                <span className="text-xs font-mono text-muted-foreground truncate max-w-[300px]">
                  {selectedItem.request.url}
                </span>
              </div>
              <Button
                variant="outline"
                size="sm"
                className="h-7 text-xs gap-1.5"
                onClick={() => onSelect(selectedItem)}
              >
                <Play className="h-3 w-3" />
                Load this request
              </Button>
            </div>
            
            <ScrollArea className="flex-1">
              <Tabs defaultValue="response" className="flex-1">
                <div className="border-b px-4 bg-background/50">
                  <TabsList className="h-8 p-0 bg-transparent gap-4">
                    <TabsTrigger 
                      value="response"
                      className="h-full rounded-none border-b-2 border-transparent px-2 text-xs data-[state=active]:border-primary data-[state=active]:bg-transparent data-[state=active]:shadow-none font-medium text-muted-foreground data-[state=active]:text-foreground"
                    >
                      Response
                    </TabsTrigger>
                    <TabsTrigger 
                      value="request"
                      className="h-full rounded-none border-b-2 border-transparent px-2 text-xs data-[state=active]:border-primary data-[state=active]:bg-transparent data-[state=active]:shadow-none font-medium text-muted-foreground data-[state=active]:text-foreground"
                    >
                      Request
                    </TabsTrigger>
                  </TabsList>
                </div>

                <TabsContent value="response" className="m-0">
                  {selectedItem.error ? (
                    <div className="p-4">
                      <div className="rounded-md bg-destructive/10 p-4 border border-destructive/20">
                        <div className="flex items-center gap-2 text-destructive mb-2">
                          <X className="h-4 w-4" />
                          <h4 className="text-sm font-semibold">Request Failed</h4>
                        </div>
                        <p className="text-xs text-destructive/80 font-mono">{selectedItem.error}</p>
                      </div>
                    </div>
                  ) : selectedItem.response ? (
                    <div>
                      <div className="p-3 border-b bg-muted/5">
                        <div className="flex items-center gap-3 text-xs">
                          <Badge variant="outline" className={cn("rounded-sm px-1.5 py-0.5", getStatusClass(selectedItem.response.status))}>
                            {selectedItem.response.status} {selectedItem.response.statusText}
                          </Badge>
                          <div className="flex items-center gap-1.5 text-muted-foreground">
                            <Clock className="h-3 w-3" />
                            <span>{formatDuration(selectedItem.response.durationMs)}</span>
                          </div>
                          <div className="flex items-center gap-1.5 text-muted-foreground">
                            <ArrowRight className="h-3 w-3" />
                            <span>{formatBytes(selectedItem.response.bodySize)}</span>
                          </div>
                        </div>
                      </div>
                      <ResponseBodyView 
                        body={selectedItem.response.body} 
                        contentType={selectedItem.response.contentType} 
                        bodyIsBase64={selectedItem.response.bodyIsBase64}
                      />
                    </div>
                  ) : (
                    <div className="p-4 text-center text-muted-foreground text-sm">
                      No response data
                    </div>
                  )}
                </TabsContent>

                <TabsContent value="request" className="m-0 p-4">
                  <div className="space-y-4">
                    {/* Headers */}
                    {selectedItem.request.headers.length > 0 && (
                      <div>
                        <h4 className="text-xs font-semibold text-muted-foreground mb-2">Headers</h4>
                        <div className="grid gap-1 text-xs">
                          {selectedItem.request.headers.filter(h => h.enabled).map((header, i) => (
                            <div key={i} className="flex gap-2 font-mono">
                              <span className="text-purple-500">{header.key}:</span>
                              <span className="text-muted-foreground">{header.value}</span>
                            </div>
                          ))}
                        </div>
                      </div>
                    )}
                    
                    {/* Query Params */}
                    {selectedItem.request.query_params.length > 0 && (
                      <div>
                        <h4 className="text-xs font-semibold text-muted-foreground mb-2">Query Parameters</h4>
                        <div className="grid gap-1 text-xs">
                          {selectedItem.request.query_params.filter(p => p.enabled).map((param, i) => (
                            <div key={i} className="flex gap-2 font-mono">
                              <span className="text-blue-500">{param.key}:</span>
                              <span className="text-muted-foreground">{param.value}</span>
                            </div>
                          ))}
                        </div>
                      </div>
                    )}

                    {/* Body */}
                    {selectedItem.request.body.type !== "none" && (
                      <div>
                        <h4 className="text-xs font-semibold text-muted-foreground mb-2">Body</h4>
                        {"content" in selectedItem.request.body && (
                          <pre className="text-xs font-mono p-3 bg-muted/30 rounded-md overflow-auto max-h-[200px]">
                            {selectedItem.request.body.content}
                          </pre>
                        )}
                        {selectedItem.request.body.type === "binary" && (
                          <div className="text-xs font-mono p-3 bg-muted/30 rounded-md text-muted-foreground">
                            [Binary file: {selectedItem.request.body.fileName || "payload"}]
                          </div>
                        )}
                        {"fields" in selectedItem.request.body && (
                          <div className="grid gap-1 text-xs">
                            {selectedItem.request.body.fields.filter((f) => f.enabled).map((field, i) => {
                              const isFileField = "type" in field && field.type === "file";
                              const displayValue = isFileField
                                ? `[File: ${(field as FormDataField).fileName || "attachment"}]`
                                : field.value;
                              return (
                                <div key={i} className="flex gap-2 font-mono">
                                  <span className="text-green-500">{field.key}:</span>
                                  <span className="text-muted-foreground break-all">{displayValue}</span>
                                </div>
                              );
                            })}
                          </div>
                        )}
                      </div>
                    )}
                  </div>
                </TabsContent>
              </Tabs>
            </ScrollArea>
          </div>
        ) : (
          <div className="flex flex-col items-center justify-center h-full text-muted-foreground p-8">
            <p className="text-sm">Select a history item to view details</p>
          </div>
        )}
      </div>
    </div>
  );
}
