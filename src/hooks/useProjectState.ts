import { useEffect, useRef, useCallback, useMemo, useState } from 'react';
import { invoke } from '@tauri-apps/api/core';
import { ProjectAutosave } from '../utils/projectAutosave';
import { getCurrentWindow } from '@tauri-apps/api/window';

interface TabState {
    id: string;
    title: string;
    type: string;
    path?: string;
}

interface TerminalState {
    id: string;
    title: string;
    cwd?: string;
}

export interface ProjectState {
    project_path: string;
    active_file: string | null;
    open_tabs: TabState[];
    selected_model_id: string | null;
    terminals: TerminalState[];
    active_terminal_id: string | null;
    terminal_height: number | null;
    chat_panel_width: number | null;
    explorer_width: number | null;
}

interface UseProjectStateOptions {
    projectPath: string | null;
    tabs: TabState[];
    activeTabId: string | null;
    selectedModelId: string;
    terminals: TerminalState[];
    activeTerminalId: string;
    terminalHeight: number;
    chatPanelWidth: number;
    initialState?: ProjectState | null;
    initialStateProjectPath?: string | null;
    onStateLoaded?: (state: ProjectState) => void;
    beforeShutdown?: () => Promise<boolean>;
}

interface UseProjectStateReturn {
    saveState: () => Promise<void>;
    loadState: () => Promise<ProjectState | null>;
    loaded: boolean;
    isClosing: boolean;
}

function persistProjectState(stateData: ProjectState) {
    return invoke<void>('save_project_state', { stateData });
}

export function useProjectState({
    projectPath,
    tabs,
    activeTabId,
    selectedModelId,
    terminals,
    activeTerminalId,
    terminalHeight,
    chatPanelWidth,
    initialState,
    initialStateProjectPath,
    onStateLoaded,
    beforeShutdown,
}: UseProjectStateOptions): UseProjectStateReturn {
    const [autosave, setAutosave] = useState(() => (
        projectPath && projectPath === initialStateProjectPath && initialState !== undefined
            ? new ProjectAutosave(projectPath, initialState, persistProjectState)
            : null
    ));
    const loaded = autosave !== null && autosave.projectPath === projectPath;
    const [isClosing, setIsClosing] = useState(false);
    const isClosingRef = useRef(false);
    const beforeShutdownRef = useRef(beforeShutdown);
    const onStateLoadedRef = useRef(onStateLoaded);
    beforeShutdownRef.current = beforeShutdown;
    onStateLoadedRef.current = onStateLoaded;

    const snapshot = useMemo<ProjectState | null>(() => {
        if (!projectPath || !loaded) return null;
        const activeTab = tabs.find(tab => tab.id === activeTabId);
        return {
            project_path: projectPath,
            active_file: activeTab?.type === 'file' ? activeTab.path || null : null,
            open_tabs: tabs.filter(tab => tab.type === 'file').map(({ id, title, type, path }) => ({
                id, title, type, path,
            })),
            selected_model_id: selectedModelId,
            terminals: terminals.map(({ id, title, cwd }) => ({ id, title, cwd })),
            active_terminal_id: activeTerminalId,
            terminal_height: terminalHeight,
            chat_panel_width: chatPanelWidth,
            explorer_width: null,
        };
    }, [projectPath, loaded, tabs, activeTabId, selectedModelId, terminals, activeTerminalId, terminalHeight, chatPanelWidth]);
    const snapshotRef = useRef(snapshot);
    snapshotRef.current = snapshot;

    const saveState = useCallback(async () => {
        if (loaded) await autosave.flush();
    }, [autosave, loaded]);

    const loadState = useCallback(async (): Promise<ProjectState | null> => {
        if (!projectPath) return null;

        try {
            return await invoke<ProjectState | null>('load_project_state', { projectPath });
        } catch (e) {
            console.error('[ProjectState] Failed to load state:', e);
            return null;
        }
    }, [projectPath]);

    useEffect(() => {
        if (loaded) return;
        setAutosave(null);
        if (!projectPath) return;

        let cancelled = false;
        void loadState().then(state => {
            if (cancelled) return;
            if (state) onStateLoadedRef.current?.(state);
            setAutosave(new ProjectAutosave(projectPath, state, persistProjectState));
        });
        return () => { cancelled = true; };
    }, [projectPath, loadState, loaded]);

    // Own the timer for the entire project lifetime, independent of rerenders.
    useEffect(() => {
        if (!loaded) return;
        return () => autosave.cancelPending();
    }, [autosave, loaded]);

    useEffect(() => {
        if (snapshot && !isClosing) autosave?.observe(snapshot);
    }, [autosave, snapshot, isClosing]);

    useEffect(() => {
        if (!loaded) return;
        let disposed = false;
        let unlisten: (() => void) | undefined;

        const currentWindow = getCurrentWindow();
        void currentWindow.onCloseRequested(async (event) => {
            if (disposed) return;
            event.preventDefault();
            if (isClosingRef.current) return;

            isClosingRef.current = true;
            setIsClosing(true);
            try {
                const shouldContinue = await beforeShutdownRef.current?.();
                if (shouldContinue === false) {
                    isClosingRef.current = false;
                    setIsClosing(false);
                    return;
                }
            } catch (e) {
                console.error('Before shutdown hook failed:', e);
                isClosingRef.current = false;
                setIsClosing(false);
                return;
            }

            // The final write belongs to the backend. Let any older write
            // finish first so it cannot overwrite the shutdown snapshot, but
            // never let a stuck write block quitting.
            autosave.cancelPending();
            await Promise.race([
                autosave.flush().catch(e => console.error('[ProjectState] Final flush failed:', e)),
                new Promise<void>(resolve => setTimeout(resolve, 1500)),
            ]);
            if (disposed) return;
            const finalState = snapshotRef.current;
            if (!finalState) {
                void currentWindow.destroy();
                return;
            }
            void invoke('graceful_shutdown_with_state', { stateData: finalState })
                .catch(e => {
                    console.error('Shutdown failed:', e);
                    void currentWindow.destroy();
                });
        }).then(stop => {
            if (disposed) stop();
            else unlisten = stop;
        }).catch(error => console.error('[ProjectState] Failed to register close handler:', error));

        return () => {
            disposed = true;
            unlisten?.();
        };
    }, [autosave, loaded]);

    return { saveState, loadState, loaded, isClosing };
}
