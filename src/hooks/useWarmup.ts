import { useCallback, useRef, useEffect } from 'react';
import { invoke } from '@tauri-apps/api/core';
import { listenSafe } from '../services/tauriEvents';

interface WarmupResponse {
    response_type: string;
    session_id: string;
    provider: string;
    cache_supported: boolean;
    artifacts_loaded: number;
    cache_ready: boolean;
    duration_ms: number;
    message?: string;
}

type WarmupTrigger =
    | 'launch'
    | 'model_change'
    | 'workspace_change'
    | 'session_resume'
    | 'active_file_change'
    | 'file_save'
    | 'guidance_change';

/** Mirrors `warmup_bundle::EditorWarmupSnapshot` (camelCase serde) in Rust. */
export interface WarmupPosition {
    line: number;
    column: number;
}

export interface WarmupRange {
    start: WarmupPosition;
    end: WarmupPosition;
}

export interface WarmupOpenFile {
    path: string;
    isModified: boolean;
    tabOrder: number;
}

export interface EditorWarmupSnapshot {
    activeFile: string | null;
    cursor: WarmupPosition | null;
    selection: WarmupRange | null;
    visibleRange: WarmupRange | null;
    openFiles: WarmupOpenFile[];
    /** Buffer content of the active file, only when it has unsaved changes. */
    activeBufferContent: string | null;
}

/**
 * Editor context for warmup context prefetch. `activeFilePath` and
 * `activeFileDirty` drive the editor triggers; `getSnapshot` is called at
 * send time so every warmup carries the current editor state.
 */
export interface WarmupEditorContext {
    activeFilePath: string | null;
    activeFileDirty: boolean;
    getSnapshot: () => EditorWarmupSnapshot;
}

const INACTIVITY_THRESHOLD = 5 * 60 * 1000; // 5 minutes
// Contract allows 2-5s; rapid typing/saving collapses to one send. The
// backend additionally dedupes byte-identical bundles, so this only needs
// to stop bursts, not enforce exactness.
const EDITOR_TRIGGER_DEBOUNCE_MS = 3000;

function isLocalModel(modelId: string | null): boolean {
    if (!modelId) {
        return false;
    }

    return modelId.startsWith('ollama/') || modelId.startsWith('openai-compat/');
}

function isGuidanceFile(path: string): boolean {
    return /(^|[/\\])AGENTS\.md$/i.test(path);
}

function normalizePath(path: string): string {
    return path.replace(/\\/g, '/');
}

/**
 * Generate a session ID from workspace path
 * This creates a stable session ID for a given workspace
 */
function generateSessionId(workspacePath: string | null): string {
    if (!workspacePath) return 'default';
    // Simple hash of workspace path for stable session ID
    let hash = 0;
    for (let i = 0; i < workspacePath.length; i++) {
        const char = workspacePath.charCodeAt(i);
        hash = ((hash << 5) - hash) + char;
        hash = hash & hash; // Convert to 32bit integer
    }
    return `sess_${Math.abs(hash).toString(16)}`;
}

/**
 * Cache warmup hook for Blade Protocol v2.1
 *
 * @param workspacePath - Current workspace path
 * @param modelId - Currently selected model ID
 * @param ready - Whether the app state has fully loaded (project state restored)
 *                Set to true only after project state has been loaded to avoid
 *                multiple warmups during initialization
 * @param editor - Editor context for warmup context prefetch. When provided,
 *                 every warmup carries an editor snapshot, and active-file
 *                 changes / saves fire debounced warmups of their own.
 */
export function useWarmup(
    workspacePath: string | null,
    modelId: string | null,
    ready: boolean = false,
    editor?: WarmupEditorContext,
) {
    const lastActivityRef = useRef<number>(Date.now());
    const hasWarmedOnLaunchRef = useRef<boolean>(false);
    const lastModelRef = useRef<string | null>(null);
    const lastWorkspaceRef = useRef<string | null>(null);
    const isReadyRef = useRef<boolean>(false);
    const lastActiveFileRef = useRef<string | null>(null);
    const lastActiveDirtyRef = useRef<boolean>(false);
    const editorDebounceRef = useRef<ReturnType<typeof setTimeout> | null>(null);

    // Snapshot provider behind a ref: warmup() always reads the freshest
    // editor state without retriggering the callback/effect chain.
    const getSnapshotRef = useRef<(() => EditorWarmupSnapshot) | null>(null);
    getSnapshotRef.current = editor?.getSnapshot ?? null;

    const activeFilePath = editor?.activeFilePath ?? null;
    const activeFileDirty = editor?.activeFileDirty ?? false;
    const hasEditorContext = Boolean(editor);

    const sessionId = generateSessionId(workspacePath);
    const currentContextRef = useRef({ sessionId, modelId, workspacePath });
    currentContextRef.current = { sessionId, modelId, workspacePath };

    const cancelEditorDebounce = useCallback(() => {
        if (editorDebounceRef.current) {
            clearTimeout(editorDebounceRef.current);
            editorDebounceRef.current = null;
        }
    }, []);

    const warmup = useCallback(async (trigger: WarmupTrigger): Promise<WarmupResponse | null> => {
        if (!modelId || isLocalModel(modelId)) {
            return null;
        }
        const current = currentContextRef.current;
        if (current.sessionId !== sessionId || current.modelId !== modelId || current.workspacePath !== workspacePath) {
            return null;
        }

        try {
            const response = await invoke<WarmupResponse>('warmup_cache', {
                sessionId,
                model: modelId,
                trigger,
                editorSnapshot: getSnapshotRef.current?.() ?? null,
            });

            return response;
        } catch (error) {
            // Warmup failures are non-fatal
            void error;
            return null;
        }
    }, [sessionId, modelId, workspacePath]);

    // Debounced warmup for editor-driven triggers. One shared timer: the
    // latest trigger wins, since the bundle always carries the full current
    // editor state regardless of which event scheduled it.
    const scheduleEditorWarmup = useCallback((trigger: WarmupTrigger) => {
        cancelEditorDebounce();
        const scheduledSessionId = sessionId;
        const scheduledModelId = modelId;
        const scheduledWorkspacePath = workspacePath;
        editorDebounceRef.current = setTimeout(() => {
            editorDebounceRef.current = null;
            const current = currentContextRef.current;
            if (
                current.sessionId !== scheduledSessionId
                || current.modelId !== scheduledModelId
                || current.workspacePath !== scheduledWorkspacePath
            ) {
                return;
            }
            void warmup(trigger);
        }, EDITOR_TRIGGER_DEBOUNCE_MS);
    }, [cancelEditorDebounce, modelId, sessionId, warmup, workspacePath]);

    const warmupRef = useRef(warmup);
    warmupRef.current = warmup;
    const scheduleEditorWarmupRef = useRef(scheduleEditorWarmup);
    scheduleEditorWarmupRef.current = scheduleEditorWarmup;

    // Cancel any queued debounced editor warmup whenever workspace/session/model changes
    // so a stale snapshot is never sent under the previous session or model.
    useEffect(() => {
        cancelEditorDebounce();
    }, [cancelEditorDebounce, modelId, sessionId, workspacePath]);

    useEffect(() => cancelEditorDebounce, [cancelEditorDebounce]);

    // Track when we become ready (state loaded)
    useEffect(() => {
        if (ready && !isReadyRef.current) {
            isReadyRef.current = true;
            // Initialize refs with current values to prevent false "change" triggers
            lastModelRef.current = modelId;
            lastWorkspaceRef.current = workspacePath;
            lastActiveFileRef.current = activeFilePath;
            lastActiveDirtyRef.current = activeFileDirty;
        }
    }, [ready, modelId, workspacePath, activeFilePath, activeFileDirty]);

    // Warmup on launch (once, only after ready)
    useEffect(() => {
        if (ready && modelId && !hasWarmedOnLaunchRef.current) {
            hasWarmedOnLaunchRef.current = true;
            warmup('launch');
        }
    }, [ready, modelId, warmup]);

    // Warmup on model change (only after ready, to avoid warmups during init)
    useEffect(() => {
        // Only trigger model change warmup if we're ready and this is a real change
        // Also require that we've already done the launch warmup to avoid race conditions
        if (ready && isReadyRef.current && hasWarmedOnLaunchRef.current && modelId && lastModelRef.current && lastModelRef.current !== modelId) {
            warmup('model_change');
        }
        // Always update the ref (but only matters after ready)
        if (isReadyRef.current) {
            lastModelRef.current = modelId;
        }
    }, [ready, modelId, warmup]);

    // Warmup on workspace change (only after ready)
    useEffect(() => {
        if (ready && isReadyRef.current && workspacePath && lastWorkspaceRef.current && lastWorkspaceRef.current !== workspacePath) {
            warmup('workspace_change');
        }
        if (isReadyRef.current) {
            lastWorkspaceRef.current = workspacePath;
        }
    }, [ready, workspacePath, warmup]);

    // Editor triggers: active-file switch, and dirty->clean transitions (a
    // save, or an undo back to baseline — either way the shippable content
    // changed). AGENTS.md saves count as guidance changes. All debounced;
    // byte-identical outcomes are additionally deduped backend-side.
    useEffect(() => {
        if (!hasEditorContext) {
            return;
        }
        const previousFile = lastActiveFileRef.current;
        const previousDirty = lastActiveDirtyRef.current;
        lastActiveFileRef.current = activeFilePath;
        lastActiveDirtyRef.current = activeFileDirty;

        if (!ready || !isReadyRef.current || !hasWarmedOnLaunchRef.current) {
            return; // init/restore churn is not a real editor change
        }

        if (activeFilePath !== previousFile) {
            scheduleEditorWarmupRef.current('active_file_change');
            return;
        }
        if (previousDirty && !activeFileDirty && activeFilePath) {
            scheduleEditorWarmupRef.current(isGuidanceFile(activeFilePath) ? 'guidance_change' : 'file_save');
        }
    }, [ready, hasEditorContext, activeFilePath, activeFileDirty]);

    // AI-applied edits (change-applied fires after files are written to disk)
    // bypass the editor buffer entirely — no dirty->clean transition, so the
    // effect above never sees them and the warmed bundle would go stale.
    // Re-warm when the AI touched the active file or any AGENTS.md.
    useEffect(() => {
        if (!hasEditorContext) {
            return;
        }
        if (typeof window === 'undefined' || !('__TAURI_INTERNALS__' in window)) {
            return;
        }

        return listenSafe<{ change_id: string; file_path: string; file_paths?: string[] }>(
            'change-applied',
            (event) => {
                if (!isReadyRef.current || !hasWarmedOnLaunchRef.current) {
                    return;
                }
                const paths = event.payload.file_paths?.length
                    ? event.payload.file_paths
                    : [event.payload.file_path];
                if (paths.some(isGuidanceFile)) {
                    scheduleEditorWarmupRef.current('guidance_change');
                    return;
                }
                const activeFile = lastActiveFileRef.current;
                if (activeFile && paths.some(path => normalizePath(path) === normalizePath(activeFile))) {
                    scheduleEditorWarmupRef.current('file_save');
                }
            },
        );
    }, [hasEditorContext]);

    // The backend minted or restored a chat session id (new / loaded / reset
    // conversation). Re-warm immediately — not debounced — so zcoderd holds
    // the context bundle under the new session key before the first message.
    useEffect(() => {
        if (typeof window === 'undefined' || !('__TAURI_INTERNALS__' in window)) {
            return;
        }

        return listenSafe<string>('session-id-changed', () => {
            if (!isReadyRef.current || !hasWarmedOnLaunchRef.current) {
                return;
            }
            void warmupRef.current('session_resume');
        });
    }, []);

    // Check for session resume (after inactivity)
    const checkSessionResume = useCallback(async () => {
        const now = Date.now();
        const inactiveDuration = now - lastActivityRef.current;

        if (inactiveDuration > INACTIVITY_THRESHOLD) {
            // Check if backend also thinks we should rewarm
            try {
                const shouldRewarm = await invoke<boolean>('should_rewarm_cache');
                if (shouldRewarm) {
                    warmup('session_resume');
                }
            } catch (error) {
                void error;
            }
        }

        lastActivityRef.current = now;
    }, [warmup]);

    // Track user activity - call this on user interactions
    const trackActivity = useCallback(() => {
        const now = Date.now();
        const inactiveDuration = now - lastActivityRef.current;

        // If returning from inactivity, check for session resume
        if (inactiveDuration > INACTIVITY_THRESHOLD) {
            checkSessionResume();
        } else {
            lastActivityRef.current = now;
        }
    }, [checkSessionResume]);

    return {
        warmup,
        trackActivity,
        sessionId,
    };
}
