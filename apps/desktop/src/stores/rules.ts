import { create } from 'zustand';
import { invoke } from '@tauri-apps/api/core';
import { listen, UnlistenFn } from '@tauri-apps/api/event';
import { useDebugStore } from './debug';

export interface RuleGroup {
  id: string;
  name: string;
  folder?: string | null;
  enabled: boolean;
  priority: number;
  rules: Rule[];
  rawContent: string;
  createdAt: number;
  updatedAt: number;
}

export interface Rule {
  id: string;
  pattern: Pattern;
  filters?: RuleFilters;
  actions: RuleAction[];
  enabled: boolean;
  priority: number;
  rawLine: string;
}

export interface Pattern {
  type: 'Exact' | 'Wildcard' | 'Regex' | 'PathPrefix' | 'All' | 'Domain' | 'Url' | 'NoSchema' | 'Port';
  value?: string;
  protocol?: string;
  host?: string;
  path?: string;
}

export interface RuleFilters {
  methods: string[];
  protocols: string[];
  ports: number[];
  headers: Record<string, string>;
  contentTypes: string[];
  exclude: string[];
  include: string[];
  clientIps: string[];
  hosts: string[];
  statusCodes: number[];
}

export interface RuleAction {
  type: string;
  [key: string]: unknown;
}

export interface ParseResult {
  success: boolean;
  rules: Rule[];
  errors: ParseError[];
  warnings: ParseError[];
}

export interface ParseError {
  line: number;
  message: string;
  content: string;
}

interface RulesState {
  groups: RuleGroup[];
  selectedGroupId: string | null;
  isLoading: boolean;
  isReordering: boolean;
  error: string | null;
  
  // Editor state
  editorContent: string;
  parseResult: ParseResult | null;
  isDirty: boolean;
  
  // Actions
  loadGroups: () => Promise<void>;
  createGroup: (name: string) => Promise<RuleGroup>;
  updateGroup: (group: RuleGroup) => Promise<void>;
  deleteGroup: (id: string) => Promise<void>;
  renameGroup: (id: string, newName: string) => Promise<void>;
  toggleGroup: (id: string, enabled: boolean) => Promise<void>;
  /** Move a group one place up (-1) or down (1). Failures end up in `error`. */
  moveGroup: (id: string, direction: -1 | 1) => Promise<void>;
  selectGroup: (id: string | null) => void;
  setupEventListeners: () => Promise<UnlistenFn[]>;
  
  // Editor actions
  setEditorContent: (content: string) => void;
  parseContent: (content: string) => Promise<ParseResult>;
  saveCurrentGroup: () => Promise<void>;
  discardChanges: () => void;
}

let _parseRequestSeq = 0;
/** Message of the last failed load, so a later load only clears its own error. */
let _loadError: string | null = null;

/** Same order as the backend, which is also the order rules are applied in. */
function sortGroups(groups: RuleGroup[]): RuleGroup[] {
  const compare = (a: string, b: string) => (a < b ? -1 : a > b ? 1 : 0);
  return [...groups].sort(
    (a, b) => a.priority - b.priority || compare(a.name, b.name) || compare(a.id, b.id)
  );
}

/**
 * Give groups, listed in their new order, unique ascending priorities. Existing
 * priorities are reused where possible; only the groups that changed are returned.
 */
function renumberGroups(ordered: RuleGroup[]): RuleGroup[] {
  const priorities = ordered.map((g) => g.priority).sort((a, b) => a - b);
  for (let i = 1; i < priorities.length; i++) {
    priorities[i] = Math.max(priorities[i], priorities[i - 1] + 1);
  }
  return ordered.flatMap((group, i) =>
    group.priority === priorities[i] ? [] : [{ ...group, priority: priorities[i] }]
  );
}

let _writes: Promise<unknown> = Promise.resolve();

/**
 * Run group writes one after another. Saving sends the whole group, so
 * overlapping writes would undo each other's changes.
 */
function queueWrite<T>(write: () => Promise<T>): Promise<T> {
  const run = _writes.then(write);
  _writes = run.catch(() => {});
  return run;
}

export const useRulesStore = create<RulesState>((set, get) => ({
  groups: [],
  selectedGroupId: null,
  isLoading: false,
  isReordering: false,
  error: null,
  
  editorContent: '',
  parseResult: null,
  isDirty: false,
  
  loadGroups: async () => {
    set({ isLoading: true });
    try {
      const groups = sortGroups(await invoke<RuleGroup[]>('get_rule_groups'));
      if (_loadError !== null) {
        if (get().error === _loadError) set({ error: null });
        _loadError = null;
      }
      const { selectedGroupId, isDirty } = get();
      if (selectedGroupId) {
        const match = groups.find((g) => g.id === selectedGroupId);
        if (!match) {
          set({
            groups,
            isLoading: false,
            selectedGroupId: null,
            editorContent: '',
            parseResult: null,
            isDirty: false,
          });
        } else if (!isDirty && match.rawContent !== get().editorContent) {
          set({ groups, isLoading: false, editorContent: match.rawContent });
          void get().parseContent(match.rawContent);
        } else {
          set({ groups, isLoading: false });
        }
      } else {
        set({ groups, isLoading: false });
      }
      // Sync debug server with rules on initial load
      useDebugStore.getState().syncWithRules();
    } catch (e) {
      _loadError = `Failed to load rule groups: ${e}`;
      set({ error: _loadError, isLoading: false });
    }
  },
  
  createGroup: (name: string) => queueWrite(async () => {
    const existing = await invoke<RuleGroup[]>('get_rule_groups');
    const group: RuleGroup = {
      id: crypto.randomUUID(),
      name,
      folder: null,
      enabled: true,
      // Last in the list
      priority: existing.reduce((max, g) => Math.max(max, g.priority), -1) + 1,
      rules: [],
      rawContent: `# ${name}\n# Write your whistle-compatible rules here\n# Example: example.com host://127.0.0.1:8080\n\n`,
      createdAt: Date.now(),
      updatedAt: Date.now(),
    };
    
    await invoke('save_rule_group', { group });
    await get().loadGroups();
    // Sync debug server with rule changes
    useDebugStore.getState().syncWithRules();
    return group;
  }),
  
  updateGroup: (group: RuleGroup) => queueWrite(async () => {
    await invoke('save_rule_group', { group: { ...group, updatedAt: Date.now() } });
    await get().loadGroups();
    // Sync debug server with rule changes
    useDebugStore.getState().syncWithRules();
  }),
  
  deleteGroup: (id: string) => queueWrite(async () => {
    await invoke('delete_rule_group', { id });
    const { selectedGroupId } = get();
    if (selectedGroupId === id) {
      set({ selectedGroupId: null, editorContent: '', parseResult: null, isDirty: false });
    }
    await get().loadGroups();
    // Sync debug server with rule changes
    useDebugStore.getState().syncWithRules();
  }),
  
  renameGroup: (id: string, newName: string) => queueWrite(async () => {
    const { groups } = get();
    const group = groups.find(g => g.id === id);
    if (!group) return;
    
    const updatedGroup = { ...group, name: newName, updatedAt: Date.now() };
    await invoke('save_rule_group', { group: updatedGroup });
    await get().loadGroups();
  }),
  
  toggleGroup: (id: string, enabled: boolean) => queueWrite(async () => {
    await invoke('toggle_rule_group', { id, enabled });
    await get().loadGroups();
    // Sync debug server with rule changes
    useDebugStore.getState().syncWithRules();
  }),

  moveGroup: (id: string, direction: -1 | 1) => queueWrite(async () => {
    set({ isReordering: true });
    let error: string | null = null;
    try {
      // Start from the stored groups: they carry the saved text, not the
      // unsaved editor text, and any change made outside this window.
      const groups = sortGroups(await invoke<RuleGroup[]>('get_rule_groups'));
      const from = groups.findIndex((g) => g.id === id);
      const to = from + direction;
      if (from >= 0 && to >= 0 && to < groups.length) {
        [groups[from], groups[to]] = [groups[to], groups[from]];
        for (const group of renumberGroups(groups)) {
          await invoke('save_rule_group', { group });
        }
      }
    } catch (e) {
      error = `Failed to reorder rule groups: ${e}`;
    }
    await get().loadGroups();
    set(error ? { isReordering: false, error } : { isReordering: false });
  }),

  setupEventListeners: async () => {
    const unlistenRuleGroupsChanged = await listen('rules:groups_changed', async () => {
      // Skip the half-finished orders in between; moveGroup reloads at the end
      if (get().isReordering) return;
      await get().loadGroups();
    });
    const unlistenExternalFilesChanged = await listen('rules-external-files-changed', async () => {
      await get().loadGroups();
    });

    return [unlistenRuleGroupsChanged, unlistenExternalFilesChanged];
  },
  
  selectGroup: (id: string | null) => {
    const { groups, selectedGroupId } = get();
    // Re-selecting the open group must not reset its editor
    if (id !== null && id === selectedGroupId) return;

    _parseRequestSeq += 1;
    const group = groups.find(g => g.id === id);
    set({
      selectedGroupId: id,
      editorContent: group?.rawContent || '',
      parseResult: null,
      isDirty: false,
    });
    
    // Parse the content
    if (group?.rawContent !== undefined) {
      void get().parseContent(group.rawContent);
    }
  },
  
  setEditorContent: (content: string) => {
    const { selectedGroupId, groups } = get();
    const group = groups.find(g => g.id === selectedGroupId);
    const isDirty = content !== group?.rawContent;
    set({ editorContent: content, isDirty });
  },
  
  parseContent: async (content: string) => {
    const seq = ++_parseRequestSeq;
    try {
      const result = await invoke<ParseResult>('parse_rules', { content });
      if (seq === _parseRequestSeq && get().editorContent === content) {
        set({ parseResult: result });
      }
      return result;
    } catch (e) {
      const errorResult: ParseResult = {
        success: false,
        rules: [],
        errors: [{ line: 1, message: String(e), content: '' }],
        warnings: [],
      };
      if (seq === _parseRequestSeq && get().editorContent === content) {
        set({ parseResult: errorResult });
      }
      return errorResult;
    }
  },
  
  saveCurrentGroup: async () => {
    // Taken now: the selection may change while other writes finish
    const { selectedGroupId, editorContent, parseResult } = get();
    if (!selectedGroupId) return;
    const savedGroupId = selectedGroupId;
    const savedContent = editorContent;

    await queueWrite(async () => {
      set({ error: null });
      const group = get().groups.find(g => g.id === savedGroupId);
      if (!group) return;

      const updatedGroup: RuleGroup = {
        ...group,
        rawContent: savedContent,
        rules: parseResult?.rules || [],
        updatedAt: Date.now(),
      };

      try {
        await invoke('save_rule_group', { group: updatedGroup });
      } catch (e) {
        set({ error: `Failed to save: ${e}` });
        throw e;
      }
      await get().loadGroups();
      const current = get();
      if (current.selectedGroupId === savedGroupId) {
        set({ isDirty: current.editorContent !== savedContent });
      }
      // Sync debug server with rule changes
      useDebugStore.getState().syncWithRules();
    });
  },
  
  discardChanges: () => {
    _parseRequestSeq += 1;
    const { selectedGroupId, groups } = get();
    const group = groups.find(g => g.id === selectedGroupId);
    set({
      editorContent: group?.rawContent || '',
      isDirty: false,
    });
    
    if (group?.rawContent !== undefined) {
      void get().parseContent(group.rawContent);
    }
  },
}));
