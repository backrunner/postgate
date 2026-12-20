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
  selectGroup: (id: string | null) => void;
  setupEventListeners: () => Promise<UnlistenFn[]>;
  
  // Editor actions
  setEditorContent: (content: string) => void;
  parseContent: (content: string) => Promise<ParseResult>;
  saveCurrentGroup: () => Promise<void>;
  discardChanges: () => void;
}

let _parseRequestSeq = 0;

export const useRulesStore = create<RulesState>((set, get) => ({
  groups: [],
  selectedGroupId: null,
  isLoading: false,
  error: null,
  
  editorContent: '',
  parseResult: null,
  isDirty: false,
  
  loadGroups: async () => {
    set({ isLoading: true, error: null });
    try {
      const groups = await invoke<RuleGroup[]>('get_rule_groups');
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
      set({ error: String(e), isLoading: false });
    }
  },
  
  createGroup: async (name: string) => {
    const group: RuleGroup = {
      id: crypto.randomUUID(),
      name,
      folder: null,
      enabled: true,
      priority: 0,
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
  },
  
  updateGroup: async (group: RuleGroup) => {
    await invoke('save_rule_group', { group: { ...group, updatedAt: Date.now() } });
    await get().loadGroups();
    // Sync debug server with rule changes
    useDebugStore.getState().syncWithRules();
  },
  
  deleteGroup: async (id: string) => {
    await invoke('delete_rule_group', { id });
    const { selectedGroupId } = get();
    if (selectedGroupId === id) {
      set({ selectedGroupId: null, editorContent: '', parseResult: null, isDirty: false });
    }
    await get().loadGroups();
    // Sync debug server with rule changes
    useDebugStore.getState().syncWithRules();
  },
  
  renameGroup: async (id: string, newName: string) => {
    const { groups } = get();
    const group = groups.find(g => g.id === id);
    if (!group) return;
    
    const updatedGroup = { ...group, name: newName, updatedAt: Date.now() };
    await invoke('save_rule_group', { group: updatedGroup });
    await get().loadGroups();
  },
  
  toggleGroup: async (id: string, enabled: boolean) => {
    await invoke('toggle_rule_group', { id, enabled });
    await get().loadGroups();
    // Sync debug server with rule changes
    useDebugStore.getState().syncWithRules();
  },

  setupEventListeners: async () => {
    const unlistenRuleGroupsChanged = await listen('rules:groups_changed', async () => {
      await get().loadGroups();
    });
    const unlistenExternalFilesChanged = await listen('rules-external-files-changed', async () => {
      await get().loadGroups();
    });

    return [unlistenRuleGroupsChanged, unlistenExternalFilesChanged];
  },
  
  selectGroup: (id: string | null) => {
    const { groups, isDirty } = get();
    
    if (isDirty) {
      // TODO: Show confirmation dialog
      console.warn('Unsaved changes will be lost');
    }
    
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
    const { selectedGroupId, groups, editorContent, parseResult } = get();
    if (!selectedGroupId) return;
    
    const group = groups.find(g => g.id === selectedGroupId);
    if (!group) return;
    
    const savedGroupId = selectedGroupId;
    const savedContent = editorContent;
    const updatedGroup: RuleGroup = {
      ...group,
      rawContent: savedContent,
      rules: parseResult?.rules || [],
      updatedAt: Date.now(),
    };
    
    await invoke('save_rule_group', { group: updatedGroup });
    await get().loadGroups();
    const current = get();
    if (current.selectedGroupId === savedGroupId) {
      set({ isDirty: current.editorContent !== savedContent });
    }
    // Sync debug server with rule changes
    useDebugStore.getState().syncWithRules();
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
