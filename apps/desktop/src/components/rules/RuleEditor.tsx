import { useEffect, useRef, useCallback } from 'react';
import Editor, { OnMount, OnChange, Monaco } from '@monaco-editor/react';
import type { editor, Position } from 'monaco-editor';
import '@/lib/editor/monaco';
import { useThemeStore } from '@/stores/theme';
import { useRulesStore, type ParseResult } from '@/stores/rules';
import {
  WHISTLE_LANGUAGE_ID,
  whistleLanguage,
  whistleLanguageConfig,
  whistleCompletions,
  whistleThemeRules,
  whistleThemeRulesLight,
} from '@/lib/editor/whistle-language';

interface RuleEditorProps {
  className?: string;
}

// Monaco is global: registering again on every mount would stack up completion
// providers and show each suggestion several times.
let languageRegistered = false;

function applyDecorations(
  editorInstance: editor.IStandaloneCodeEditor,
  monacoInstance: Monaco,
  collectionRef: React.MutableRefObject<editor.IEditorDecorationsCollection | null>,
  { errors, warnings }: ParseResult
) {
  const model = editorInstance.getModel();
  const maxLine = model ? Math.max(1, model.getLineCount()) : Number.MAX_SAFE_INTEGER;
  // One marker per line; an error outranks a warning on the same line
  const lines = new Map<number, { isError: boolean; messages: string[] }>();
  const collect = (diagnostics: ParseResult['errors'], isError: boolean) => {
    for (const { line: rawLine, message } of diagnostics) {
      const line = Math.min(Math.max(1, rawLine || 1), maxLine);
      const entry = lines.get(line) ?? { isError, messages: [] };
      entry.messages.push(message);
      lines.set(line, entry);
    }
  };
  collect(errors, true);
  collect(warnings ?? [], false);

  const decorations = Array.from(lines, ([line, { isError, messages }]) => ({
    range: new monacoInstance.Range(line, 1, line, 1),
    options: {
      isWholeLine: true,
      // Plain classes from index.css: Monaco strips the "/10" of Tailwind
      // opacity classes, which would paint the line in the solid color.
      className: isError ? 'rule-line-error' : 'rule-line-warning',
      glyphMarginClassName: isError ? 'rule-glyph-error' : 'rule-glyph-warning',
      glyphMarginHoverMessage: messages.map((value) => ({ value })),
      overviewRuler: {
        color: isError ? '#ef4444' : '#f59e0b',
        position: monacoInstance.editor.OverviewRulerLane.Right,
      },
    },
  }));
  if (!collectionRef.current) {
    collectionRef.current = editorInstance.createDecorationsCollection(decorations);
  } else {
    collectionRef.current.set(decorations);
  }
}

export function RuleEditor({ className }: RuleEditorProps) {
  const { theme } = useThemeStore();
  const { editorContent, setEditorContent, parseContent, parseResult, saveCurrentGroup, isDirty } = useRulesStore();
  const editorRef = useRef<editor.IStandaloneCodeEditor | null>(null);
  const monacoRef = useRef<Monaco | null>(null);
  const decorationsCollectionRef = useRef<editor.IEditorDecorationsCollection | null>(null);
  const parseTimeoutRef = useRef<ReturnType<typeof setTimeout> | null>(null);

  // Keep a live handle on isDirty + save fn so Monaco's addCommand closure
  // (which is only registered once at mount) can always read the latest
  // values. Without this the Cmd/Ctrl+S shortcut in the editor would only
  // trigger when isDirty was true at mount time.
  const isDirtyRef = useRef(isDirty);
  const saveCurrentGroupRef = useRef(saveCurrentGroup);
  useEffect(() => {
    isDirtyRef.current = isDirty;
  }, [isDirty]);
  useEffect(() => {
    saveCurrentGroupRef.current = saveCurrentGroup;
  }, [saveCurrentGroup]);

  // Register whistle language
  const handleEditorWillMount = useCallback((monaco: Monaco) => {
    if (languageRegistered) return;
    languageRegistered = true;

    // Register the language
    monaco.languages.register({ id: WHISTLE_LANGUAGE_ID });
    
    // Set the language configuration
    monaco.languages.setLanguageConfiguration(WHISTLE_LANGUAGE_ID, whistleLanguageConfig);
    
    // Set the tokenizer
    monaco.languages.setMonarchTokensProvider(WHISTLE_LANGUAGE_ID, whistleLanguage);
    
    // Register completion provider
    monaco.languages.registerCompletionItemProvider(WHISTLE_LANGUAGE_ID, {
      triggerCharacters: ['/', ':', '.'],
      provideCompletionItems: (model: editor.ITextModel, position: Position) => {
        const word = model.getWordUntilPosition(position);
        const range = {
          startLineNumber: position.lineNumber,
          endLineNumber: position.lineNumber,
          startColumn: word.startColumn,
          endColumn: word.endColumn,
        };
        
        return {
          suggestions: whistleCompletions.map(item => ({
            ...item,
            range,
          })),
        };
      },
    });
    
    // Define custom theme
    monaco.editor.defineTheme('whistle-dark', {
      base: 'vs-dark',
      inherit: true,
      rules: whistleThemeRules,
      colors: {
        'editor.background': '#09090b',
        'editor.foreground': '#fafafa',
        'editor.lineHighlightBackground': '#27272a',
        'editorLineNumber.foreground': '#71717a',
        'editorLineNumber.activeForeground': '#a1a1aa',
        'editor.selectionBackground': '#3f3f46',
        'editorCursor.foreground': '#fafafa',
      },
    });
    
    monaco.editor.defineTheme('whistle-light', {
      base: 'vs',
      inherit: true,
      rules: whistleThemeRulesLight,
      colors: {
        'editor.background': '#ffffff',
        'editor.foreground': '#09090b',
        'editor.lineHighlightBackground': '#f4f4f5',
        'editorLineNumber.foreground': '#a1a1aa',
        'editorLineNumber.activeForeground': '#52525b',
        'editor.selectionBackground': '#add6ff',
        'editorCursor.foreground': '#09090b',
      },
    });
  }, []);

  // Handle editor mount
  const handleEditorDidMount: OnMount = useCallback((editor, monaco) => {
    editorRef.current = editor;
    monacoRef.current = monaco;
    
    // Register keyboard shortcuts
    // Save: Cmd/Ctrl+S — read via refs so the latest isDirty/save fn is used.
    editor.addCommand(monaco.KeyMod.CtrlCmd | monaco.KeyCode.KeyS, () => {
      if (isDirtyRef.current) {
        saveCurrentGroupRef.current().catch(() => {}); // shown by the page
      }
    });
    
    // Duplicate line: Cmd/Ctrl+D
    editor.addCommand(monaco.KeyMod.CtrlCmd | monaco.KeyCode.KeyD, () => {
      editor.getAction('editor.action.copyLinesDownAction')?.run();
    });
    
    // Toggle comment: Cmd/Ctrl+/
    editor.addCommand(monaco.KeyMod.CtrlCmd | monaco.KeyCode.Slash, () => {
      editor.getAction('editor.action.commentLine')?.run();
    });
    
    // Delete line: Cmd/Ctrl+Shift+K
    editor.addCommand(monaco.KeyMod.CtrlCmd | monaco.KeyMod.Shift | monaco.KeyCode.KeyK, () => {
      editor.getAction('editor.action.deleteLines')?.run();
    });
    
    // Move line up: Alt+Up
    editor.addCommand(monaco.KeyMod.Alt | monaco.KeyCode.UpArrow, () => {
      editor.getAction('editor.action.moveLinesUpAction')?.run();
    });
    
    // Move line down: Alt+Down
    editor.addCommand(monaco.KeyMod.Alt | monaco.KeyCode.DownArrow, () => {
      editor.getAction('editor.action.moveLinesDownAction')?.run();
    });
    
    // Select all occurrences: Cmd/Ctrl+Shift+L
    editor.addCommand(monaco.KeyMod.CtrlCmd | monaco.KeyMod.Shift | monaco.KeyCode.KeyL, () => {
      editor.getAction('editor.action.selectHighlights')?.run();
    });
    
    // Add cursor above: Cmd/Ctrl+Alt+Up
    editor.addCommand(monaco.KeyMod.CtrlCmd | monaco.KeyMod.Alt | monaco.KeyCode.UpArrow, () => {
      editor.getAction('editor.action.insertCursorAbove')?.run();
    });
    
    // Add cursor below: Cmd/Ctrl+Alt+Down
    editor.addCommand(monaco.KeyMod.CtrlCmd | monaco.KeyMod.Alt | monaco.KeyCode.DownArrow, () => {
      editor.getAction('editor.action.insertCursorBelow')?.run();
    });
    
    // Format document: Cmd/Ctrl+Shift+F (disabled for whistle - no formatter)
    // Jump to line: Cmd/Ctrl+G
    editor.addCommand(monaco.KeyMod.CtrlCmd | monaco.KeyCode.KeyG, () => {
      editor.getAction('editor.action.gotoLine')?.run();
    });
    
    // Find: Cmd/Ctrl+F (built-in, but ensure it works)
    // Replace: Cmd/Ctrl+H (built-in, but ensure it works)
    
    // Set initial decorations. Read the store: parsing may have finished
    // between the first render and the editor being ready.
    const latest = useRulesStore.getState().parseResult;
    if (latest) {
      applyDecorations(editor, monaco, decorationsCollectionRef, latest);
    }
  }, []);

  // Handle content change with debounced parsing
  const handleEditorChange: OnChange = useCallback((value) => {
    if (value !== undefined) {
      setEditorContent(value);
      
      // Debounce parsing
      if (parseTimeoutRef.current) {
        clearTimeout(parseTimeoutRef.current);
      }
      
      parseTimeoutRef.current = setTimeout(() => {
        parseContent(value);
      }, 500);
    }
  }, [setEditorContent, parseContent]);

  // Update decorations when parse result changes
  useEffect(() => {
    if (editorRef.current && monacoRef.current) {
      if (parseResult) {
        applyDecorations(editorRef.current, monacoRef.current, decorationsCollectionRef, parseResult);
      } else {
        decorationsCollectionRef.current?.clear();
      }
    }
  }, [parseResult]);

  // Cleanup timeout on unmount + dispose the Monaco editor. `@monaco-editor/react`
  // will generally dispose the editor itself when the host <Editor /> unmounts,
  // but the editor model (and the decorations collection we created) sometimes
  // outlive it if a parent route unmounts mid-layout — calling dispose()
  // explicitly releases the text model, its syntax-tokenization caches, and
  // any DOM references before React drops its handle.
  useEffect(() => {
    return () => {
      if (parseTimeoutRef.current) {
        clearTimeout(parseTimeoutRef.current);
      }
      // Dispose model first so the editor's internal dispose doesn't try
      // to re-tokenize during teardown, then the editor itself.
      decorationsCollectionRef.current?.clear();
      decorationsCollectionRef.current = null;
      const editorInstance = editorRef.current;
      if (editorInstance) {
        try {
          editorInstance.getModel()?.dispose();
          editorInstance.dispose();
        } catch {
          // Best-effort: if it's already disposed by the host we don't care.
        }
        editorRef.current = null;
      }
      monacoRef.current = null;
    };
  }, []);

  const editorTheme = theme === 'dark' || (theme === 'system' && window.matchMedia('(prefers-color-scheme: dark)').matches)
    ? 'whistle-dark'
    : 'whistle-light';

  return (
    <div className={className}>
      <Editor
        height="100%"
        language={WHISTLE_LANGUAGE_ID}
        theme={editorTheme}
        value={editorContent}
        onChange={handleEditorChange}
        beforeMount={handleEditorWillMount}
        onMount={handleEditorDidMount}
        options={{
          fontSize: 13,
          fontFamily: 'JetBrains Mono, Menlo, Monaco, Consolas, monospace',
          lineNumbers: 'on',
          minimap: { enabled: false },
          scrollBeyondLastLine: false,
          wordWrap: 'on',
          wrappingIndent: 'indent',
          automaticLayout: true,
          tabSize: 2,
          insertSpaces: true,
          glyphMargin: true,
          folding: true,
          foldingStrategy: 'indentation',
          lineDecorationsWidth: 10,
          renderLineHighlight: 'line',
          scrollbar: {
            verticalScrollbarSize: 10,
            horizontalScrollbarSize: 10,
          },
          padding: {
            top: 8,
            bottom: 8,
          },
          suggest: {
            showKeywords: true,
            showSnippets: true,
          },
        }}
      />
    </div>
  );
}
