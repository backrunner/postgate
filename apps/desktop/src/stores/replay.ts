import { create } from 'zustand';
import { invoke } from '@tauri-apps/api/core';
import { listen, UnlistenFn } from '@tauri-apps/api/event';

// Types matching Rust backend
export interface Collection {
  id: string;
  name: string;
  parent_id: string | null;
  created_at: number;
  updated_at: number;
}

export interface KeyValuePair {
  key: string;
  value: string;
  enabled: boolean;
  description?: string;
}

export interface FormDataField {
  key: string;
  value: string;
  type: 'text' | 'file';
  enabled: boolean;
  fileName?: string;
  contentType?: string;
}

export type RequestBody = 
  | { type: 'none' }
  | { type: 'raw'; content: string; contentType: string }
  | { type: 'json'; content: string }
  | { type: 'form-data'; fields: FormDataField[] }
  | { type: 'x-www-form-urlencoded'; fields: KeyValuePair[] }
  | { type: 'binary'; fileName?: string; data?: string };

export interface SavedRequest {
  id: string;
  name: string;
  collection_id: string | null;
  method: string;
  url: string;
  headers: KeyValuePair[];
  query_params: KeyValuePair[];
  body: RequestBody;
  created_at: number;
  updated_at: number;
}

export interface ReplayResponse {
  status: number;
  statusText: string;
  headers: Record<string, string>;
  body: string | null;
  bodyIsBase64: boolean;
  bodySize: number;
  contentType: string | null;
  durationMs: number;
}

export interface RequestHistory {
  id: string;
  saved_request_id: string | null;
  request: SavedRequest;
  response: ReplayResponse | null;
  error: string | null;
  executed_at: number;
}

export interface CollectionNode {
  collection: Collection;
  children: CollectionNode[];
  requests: SavedRequest[];
}

export interface CollectionTree {
  collections: CollectionNode[];
  root_requests: SavedRequest[];
}

interface ReplayState {
  // Data
  tree: CollectionTree | null;
  collections: Collection[];
  selectedRequest: SavedRequest | null;
  currentRequest: SavedRequest;
  response: ReplayResponse | null;
  history: RequestHistory[];
  
  // UI state
  isLoading: boolean;
  isExecuting: boolean;
  /** Why the current request failed to send. */
  error: string | null;
  /** Why something else (loading, saving, moving, ...) failed. */
  actionError: string | null;
  
  // Actions
  fetchTree: () => Promise<void>;
  fetchHistory: (limit?: number) => Promise<void>;
  
  // Collection actions
  createCollection: (name: string, parentId?: string) => Promise<Collection>;
  updateCollection: (id: string, name: string) => Promise<void>;
  deleteCollection: (id: string, deleteContents?: boolean) => Promise<void>;
  
  // Request actions
  selectRequest: (request: SavedRequest | null) => void;
  createRequest: (request: Partial<SavedRequest>, collectionId?: string) => Promise<SavedRequest>;
  updateRequest: (request: SavedRequest) => Promise<void>;
  renameRequest: (request: SavedRequest, name: string) => Promise<void>;
  deleteRequest: (id: string) => Promise<void>;
  duplicateRequest: (id: string) => Promise<SavedRequest>;
  moveRequest: (requestId: string, collectionId: string | null) => Promise<void>;
  
  // Current request editing
  setCurrentRequest: (request: SavedRequest) => void;
  updateCurrentRequest: (updates: Partial<SavedRequest>) => void;
  
  // Execution
  executeRequest: () => Promise<void>;
  clearResponse: () => void;
  clearHistory: () => Promise<void>;
  
  // History for current request
  getHistoryForRequest: (requestId: string) => RequestHistory[];
  loadHistoryItem: (historyItem: RequestHistory) => void;
  
  // Import
  importFromCapture: (data: { id?: string; method: string; url: string; path: string; request_headers?: Record<string, string>; body?: Uint8Array | null }, collectionId?: string) => Promise<SavedRequest>;

  // Live backend sync
  setupEventListeners: () => Promise<UnlistenFn[]>;
}

const defaultRequest: SavedRequest = {
  id: '',
  name: 'New Request',
  collection_id: null,
  method: 'GET',
  url: '',
  headers: [],
  query_params: [],
  body: { type: 'none' },
  created_at: 0,
  updated_at: 0,
};

/** Bumped whenever a running request stops belonging to what is on screen. */
let _runSeq = 0;

/** State for a newly opened request: no response, and any running one ignored. */
function resetRun() {
  _runSeq += 1;
  return { response: null, error: null, isExecuting: false };
}

/** Carry the edits made on top of `base` over to `next`. */
function rebaseEdits(edited: SavedRequest, base: SavedRequest, next: SavedRequest): SavedRequest {
  const result: SavedRequest = { ...next };
  const keepEdit = <K extends keyof SavedRequest>(key: K) => {
    if (JSON.stringify(edited[key]) !== JSON.stringify(base[key])) result[key] = edited[key];
  };
  (Object.keys(edited) as (keyof SavedRequest)[]).forEach(keepEdit);
  return result;
}

/** True when the open request differs from its saved version. */
export function hasUnsavedReplayEdits(): boolean {
  const { selectedRequest, currentRequest } = useReplayStore.getState();
  if (!selectedRequest || selectedRequest.id !== currentRequest.id) return false;
  return (Object.keys(currentRequest) as (keyof SavedRequest)[]).some(
    (key) => key !== 'updated_at' && JSON.stringify(currentRequest[key]) !== JSON.stringify(selectedRequest[key])
  );
}

/** Body for a request whose bytes only exist in the frontend. */
function bodyFromBytes(bytes: Uint8Array, contentType: string): RequestBody {
  try {
    const content = new TextDecoder('utf-8', { fatal: true }).decode(bytes);
    return contentType.toLowerCase().includes('json')
      ? { type: 'json', content }
      : { type: 'raw', content, contentType: contentType || 'text/plain' };
  } catch {
    let binary = '';
    for (let i = 0; i < bytes.length; i += 0x8000) {
      binary += String.fromCharCode(...bytes.subarray(i, i + 0x8000));
    }
    return { type: 'binary', data: btoa(binary) };
  }
}

export const useReplayStore = create<ReplayState>((set, get) => ({
  tree: null,
  collections: [],
  selectedRequest: null,
  currentRequest: { ...defaultRequest },
  response: null,
  history: [],
  isLoading: false,
  isExecuting: false,
  error: null,
  actionError: null,

  fetchTree: async () => {
    set({ isLoading: true });
    try {
      const tree = await invoke<CollectionTree>('get_collection_tree');
      const collections = await invoke<Collection[]>('get_collections');
      const { selectedRequest, currentRequest } = get();
      if (selectedRequest) {
        const findInNodes = (nodes: CollectionNode[]): SavedRequest | undefined => {
          for (const node of nodes) {
            const found = node.requests.find((r) => r.id === selectedRequest.id) ?? findInNodes(node.children);
            if (found) return found;
          }
          return undefined;
        };
        const updated =
          tree.root_requests.find((r) => r.id === selectedRequest.id) ??
          findInNodes(tree.collections);
        if (!updated) {
          set({
            tree,
            collections,
            selectedRequest: null,
            currentRequest: { ...defaultRequest },
            isLoading: false,
            ...resetRun(),
          });
        } else {
          set({
            tree,
            collections,
            selectedRequest: updated,
            // Pick up a new name or collection without dropping unsaved edits
            currentRequest:
              currentRequest.id === selectedRequest.id
                ? rebaseEdits(currentRequest, selectedRequest, updated)
                : currentRequest,
            isLoading: false,
          });
        }
      } else {
        set({ tree, collections, isLoading: false });
      }
    } catch (error) {
      set({ actionError: `Failed to load requests: ${error}`, isLoading: false });
    }
  },

  fetchHistory: async (limit = 50) => {
    try {
      const history = await invoke<RequestHistory[]>('get_request_history', { limit });
      set({ history });
    } catch (error) {
      console.error('Failed to fetch history:', error);
    }
  },

  createCollection: async (name: string, parentId?: string) => {
    const collection = await invoke<Collection>('create_collection', { 
      name, 
      parentId: parentId || null 
    });
    await get().fetchTree();
    return collection;
  },

  updateCollection: async (id: string, name: string) => {
    await invoke('update_collection', { id, name });
    await get().fetchTree();
  },

  deleteCollection: async (id: string, deleteContents = true) => {
    await invoke('delete_collection', { id, deleteContents });
    await get().fetchTree();
  },

  selectRequest: (request: SavedRequest | null) => {
    // Re-selecting the open request must not reset its editor
    if (request && request.id === get().selectedRequest?.id) return;
    set({ 
      selectedRequest: request, 
      currentRequest: request ? { ...request } : { ...defaultRequest },
      ...resetRun(),
    });
  },

  createRequest: async (request: Partial<SavedRequest>, collectionId?: string) => {
    const newRequest: SavedRequest = {
      ...defaultRequest,
      ...request,
      collection_id: collectionId || null,
    };
    const saved = await invoke<SavedRequest>('create_saved_request', { request: newRequest });
    await get().fetchTree();
    set({ selectedRequest: saved, currentRequest: { ...saved }, ...resetRun() });
    return saved;
  },

  updateRequest: async (request: SavedRequest) => {
    await invoke('update_saved_request', { request });
    // fetchTree then keeps whatever was typed while the save was running
    if (get().selectedRequest?.id === request.id) set({ selectedRequest: request });
    await get().fetchTree();
  },

  renameRequest: async (request: SavedRequest, name: string) => {
    await invoke('update_saved_request', { request: { ...request, name } });
    await get().fetchTree();
  },

  deleteRequest: async (id: string) => {
    await invoke('delete_saved_request', { id });
    await get().fetchTree();
    const { selectedRequest } = get();
    if (selectedRequest?.id === id) {
      set({ selectedRequest: null, currentRequest: { ...defaultRequest }, ...resetRun() });
    }
  },

  duplicateRequest: async (id: string) => {
    const duplicate = await invoke<SavedRequest>('duplicate_request', { id });
    await get().fetchTree();
    set({ selectedRequest: duplicate, currentRequest: { ...duplicate }, ...resetRun() });
    return duplicate;
  },

  moveRequest: async (requestId: string, collectionId: string | null) => {
    await invoke('move_request', { requestId, collectionId });
    await get().fetchTree();
  },

  setCurrentRequest: (request: SavedRequest) => {
    set({ currentRequest: request });
  },

  updateCurrentRequest: (updates: Partial<SavedRequest>) => {
    const { currentRequest } = get();
    set({ currentRequest: { ...currentRequest, ...updates } });
  },

  executeRequest: async () => {
    const { currentRequest } = get();
    const run = ++_runSeq;
    set({ isExecuting: true, error: null, response: null });
    
    try {
      const response = await invoke<ReplayResponse>('execute_saved_request', { 
        request: currentRequest 
      });
      if (run === _runSeq) set({ response });
    } catch (error) {
      if (run === _runSeq) set({ error: String(error) });
    } finally {
      if (run === _runSeq) set({ isExecuting: false });
      await get().fetchHistory();
    }
  },

  clearResponse: () => {
    set({ response: null, error: null });
  },

  clearHistory: async () => {
    await invoke('clear_request_history');
    set({ history: [] });
  },

  getHistoryForRequest: (requestId: string) => {
    const { history } = get();
    return history.filter(h => h.saved_request_id === requestId);
  },

  loadHistoryItem: (historyItem: RequestHistory) => {
    set({
      ...resetRun(),
      currentRequest: { ...historyItem.request },
      response: historyItem.response,
      error: historyItem.error,
    });
  },

  importFromCapture: async (data, collectionId) => {
    const { body, ...capturedRequest } = data;
    let request = await invoke<SavedRequest>('import_from_capture', {
      capturedRequest,
      collectionId: collectionId || null,
    });
    if (body && body.length > 0) {
      const contentType =
        request.headers.find((h) => h.key.toLowerCase() === 'content-type')?.value ?? '';
      request = { ...request, body: bodyFromBytes(body, contentType) };
      await invoke('update_saved_request', { request });
    }
    await get().fetchTree();
    set({ selectedRequest: request, currentRequest: { ...request }, ...resetRun() });
    return request;
  },

  setupEventListeners: async () => {
    const unlisten = await listen('replay:changed', () => {
      void get().fetchTree();
      void get().fetchHistory();
    });
    return [unlisten];
  },
}));
