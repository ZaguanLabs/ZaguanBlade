import React, { useState, useEffect, useRef, useCallback, useMemo, Suspense } from 'react';
import { useTranslation } from 'react-i18next';
import { listen } from '@tauri-apps/api/event';
import { invoke } from '@tauri-apps/api/core';
import { getCurrentWindow } from '@tauri-apps/api/window';
import { open } from '@tauri-apps/plugin-dialog';
import { EditorPanel, type EditorContentState } from './EditorPanel';
import { ErrorBoundary } from './ErrorBoundary';
import { TerminalPane, type TerminalPaneHandle, type TerminalPaneState } from './TerminalPane';
import { AppBar } from './AppBar';
import { Clock, GitBranch, Settings } from 'lucide-react';
import { SettingsModalLazy } from './SettingsModalLazy';
import { StatusBar } from './layout/StatusBar';
import { ShutdownDialogs, type UnsavedPromptContext } from './layout/ShutdownDialogs';
import { useStartupBootstrap } from '../contexts/StartupBootstrapContext';
import { EditorProvider, useEditorActions } from '../contexts/EditorContext';
import { useUncommittedChanges } from '../hooks/useUncommittedChanges';
import { useChatV2, type ChatRuntimeActions } from '../hooks/useChatV2';
import { chatStore, useChatPreferredModelId, useChatSelectedModelId } from '../chat/store/chatStore';
import { useProjectState, type ProjectState } from '../hooks/useProjectState';
import { useWarmup, type EditorWarmupSnapshot } from '../hooks/useWarmup';
import { useGitStatus } from '../hooks/useGitStatus';
import { useTabManager, type Tab } from '../hooks/useTabManager';
import { useResizeHandlers } from '../hooks/useResizeHandlers';
import { useLayoutEvents } from '../hooks/useLayoutEvents';
import { readDebugFlag, readDebugSurfaceFlag } from '../utils/debugFlags';
import { useSymbolsIndexStatus } from '../hooks/useSymbolsIndexStatus';
import type { ChatMessage, ModelInfo } from '../types/chat';
import type { BackendSettings } from '../types/settings';
import type { UncommittedChange } from '../types/uncommitted';
import { recordDebugPerf } from '../utils/debugPerf';
import {
    applyEditorContentSnapshot,
    applyEditorContentSnapshotToMirror,
    applyEditorContentSnapshots,
    getDirtyEditorSaveCandidateDisplayNames,
    getEditorContentSnapshotForMirror,
    getEditorContentSnapshotsFromMirrors,
    getEditorContentSnapshotTargetId,
    getOpenDirtyEditorSaveCandidatesFromMirrors,
    getTabDirtyStates,
    markEditorSaveCandidatesClean,
    normalizeEditorPath,
    pruneEditorBufferRegistry,
    shouldFlushEditorContentSnapshotImmediately,
    type EditorBufferRegistry,
} from '../utils/editorBufferRegistry';
const ExplorerPanel = React.lazy(() => import('./ExplorerPanel').then(module => ({ default: module.ExplorerPanel })));
const ChatPanelV3 = React.lazy(() => import('../chat/rendering/ChatPanel').then(module => ({ default: module.ChatPanel })));
const GitPanel = React.lazy(() => import('./GitPanel').then(module => ({ default: module.GitPanel })));
const FileHistoryPanel = React.lazy(() => import('./FileHistoryPanel').then(module => ({ default: module.FileHistoryPanel })));
const DocumentViewer = React.lazy(() => import('./DocumentViewer').then(module => ({ default: module.DocumentViewer })));
const StorageSetupModal = React.lazy(() => import('./StorageSetupModal').then(module => ({ default: module.StorageSetupModal })));
const ProtocolExplorer = import.meta.env.DEV
    ? React.lazy(() => import('./dev/ProtocolExplorer').then(module => ({ default: module.ProtocolExplorer })))
    : null;

type ShutdownDecision = 'save' | 'discard' | 'cancel';
type FileChangesDetectedPayload = {
    count: number;
    paths: string[];
};

interface ShutdownPromptState {
    files: string[];
    overflowCount: number;
    context?: UnsavedPromptContext;
    resolve: (decision: ShutdownDecision) => void;
}

interface ShutdownSaveErrorState {
    message: string;
    context?: UnsavedPromptContext;
    resolve: () => void;
}

function isBoundarySuffixMatch(full: string, suffix: string): boolean {
    if (!full.endsWith(suffix)) return false;
    if (full.length === suffix.length) return true;
    return full[full.length - suffix.length - 1] === '/';
}

function findMatchingChange(
    filePath: string,
    changes: UncommittedChange[],
): UncommittedChange | undefined {
    const target = normalizeEditorPath(filePath);
    const matches = changes
        .filter((change) => {
            const candidate = normalizeEditorPath(change.file_path);
            return candidate === target
                || isBoundarySuffixMatch(candidate, target)
                || isBoundarySuffixMatch(target, candidate);
        })
        .sort((a, b) => b.timestamp - a.timestamp);

    return matches.find((item) => item.unified_diff.trim().length > 0) ?? matches[0];
}

function findMatchingChangeRange(
    filePath: string,
    changes: UncommittedChange[],
): { startLine: number; endLine: number } | null {
    const change = findMatchingChange(filePath, changes);
    if (!change) return null;

    const hunkMatch = change.unified_diff.match(/^@@ -\d+(?:,\d+)? \+(\d+)(?:,(\d+))? @@/m);
    if (!hunkMatch) return null;

    const startLine = Number.parseInt(hunkMatch[1], 10);
    const lineCount = Number.parseInt(hunkMatch[2] ?? '1', 10);
    if (Number.isNaN(startLine) || Number.isNaN(lineCount)) return null;

    const safeLineCount = Math.max(1, lineCount);
    return {
        startLine,
        endLine: startLine + safeLineCount - 1,
    };
}

function useNoopChat(): ChatRuntimeActions {
    const sendMessage = useCallback(() => undefined, []);
    const stopGeneration = useCallback(() => Promise.resolve(), []);
    const refreshModels = useCallback(() => Promise.resolve<ModelInfo[]>([]), []);
    const setSelectedModelId = useCallback(() => Promise.resolve(), []);
    const setChatMode = useCallback(() => undefined, []);
    const approveTool = useCallback(() => Promise.resolve(), []);
    const approveToolDecision = useCallback(() => Promise.resolve(), []);
    const respondToApprovalRequest = useCallback(() => Promise.resolve(), []);
    const approveSingleCommand = useCallback(() => Promise.resolve(), []);
    const skipSingleCommand = useCallback(() => Promise.resolve(), []);
    const newConversation = useCallback(() => Promise.resolve(), []);
    const undoTool = useCallback(() => Promise.resolve(), []);
    const setConversation = useCallback(() => undefined, []);
    const loadConversation = useCallback(() => undefined, []);
    const setActiveTodos = useCallback(() => undefined, []);
    const editLastUserMessage = useCallback(() => Promise.resolve(null), []);
    const deleteQueuedRequest = useCallback(() => undefined, []);

    return useMemo<ChatRuntimeActions>(() => ({
        sendMessage,
        stopGeneration,
        refreshModels,
        setSelectedModelId,
        setChatMode,
        approveTool,
        approveToolDecision,
        respondToApprovalRequest,
        approveSingleCommand,
        skipSingleCommand,
        newConversation,
        undoTool,
        setConversation,
        loadConversation,
        setActiveTodos,
        deleteQueuedRequest,
        editLastUserMessage,
    }), [
        approveSingleCommand,
        approveTool,
        approveToolDecision,
        deleteQueuedRequest,
        editLastUserMessage,
        loadConversation,
        newConversation,
        refreshModels,
        respondToApprovalRequest,
        sendMessage,
        setActiveTodos,
        setChatMode,
        setConversation,
        setSelectedModelId,
        skipSingleCommand,
        stopGeneration,
        undoTool,
    ]);
}

function useNoopTabManager(
    _uncommittedChanges: { file_path: string }[],
    options?: { initialTabs?: Tab[]; initialActiveTabId?: string | null },
) {
    const [tabs, setTabs] = useState<Tab[]>(() => options?.initialTabs ?? []);
    const [activeTabId, setActiveTabId] = useState<string | null>(() => options?.initialActiveTabId ?? null);
    const [aiEditedFilePaths, setAiEditedFilePaths] = useState<Set<string>>(new Set());
    const [unseenAiEditedFilePaths, setUnseenAiEditedFilePaths] = useState<Set<string>>(new Set());
    const processingFilesRef = useRef<Set<string>>(new Set());

    const activeTab = useMemo(
        () => tabs.find(tab => tab.id === activeTabId) ?? null,
        [tabs, activeTabId],
    );
    const activeFilename = activeTab?.title ?? null;

    const handleTabClick = useCallback((tabId: string) => {
        setActiveTabId(tabId);
    }, []);

    const handleFileSelect = useCallback((path: string, highlightLines?: { startLine: number; endLine: number } | null) => {
        const tabId = `file-${path}`;
        setTabs(prev => {
            const existingTab = prev.find(tab => tab.type === 'file' && tab.path === path);
            if (existingTab) {
                return highlightLines
                    ? prev.map(tab => tab.id === existingTab.id ? { ...tab, highlightLines: highlightLines ?? undefined } : tab)
                    : prev;
            }

            return [
                ...prev,
                {
                    id: tabId,
                    title: path.split('/').pop() || path,
                    type: 'file',
                    path,
                    highlightLines: highlightLines ?? undefined,
                },
            ];
        });
        setActiveTabId(tabId);
    }, []);

    const handleTabClose = useCallback((tabId: string) => {
        setTabs(prev => prev.filter(tab => tab.id !== tabId));
        setActiveTabId(prev => prev === tabId ? null : prev);
    }, []);

    const handleTabReorder = useCallback((fromIndex: number, toIndex: number) => {
        setTabs(prev => {
            const next = [...prev];
            const [moved] = next.splice(fromIndex, 1);
            if (!moved) {
                return prev;
            }
            next.splice(toIndex, 0, moved);
            return next;
        });
    }, []);

    const handleTabMoveToBeginning = useCallback((tabId: string) => {
        setTabs(prev => {
            const index = prev.findIndex(tab => tab.id === tabId);
            if (index <= 0) {
                return prev;
            }
            const next = [...prev];
            const [moved] = next.splice(index, 1);
            next.unshift(moved);
            return next;
        });
    }, []);

    const handleTabMoveToEnd = useCallback((tabId: string) => {
        setTabs(prev => {
            const index = prev.findIndex(tab => tab.id === tabId);
            if (index === -1 || index === prev.length - 1) {
                return prev;
            }
            const next = [...prev];
            const [moved] = next.splice(index, 1);
            next.push(moved);
            return next;
        });
    }, []);

    const handleTabCloseAll = useCallback(() => {
        setTabs([]);
        setActiveTabId(null);
    }, []);

    const handleTabCloseOthers = useCallback((tabId: string) => {
        setTabs(prev => prev.filter(tab => tab.id === tabId));
        setActiveTabId(tabId);
    }, []);

    const handleEphemeralSave = useCallback(async () => undefined, []);

    return {
        tabs,
        setTabs,
        activeTabId,
        setActiveTabId,
        activeTab,
        activeFilename,
        aiEditedFilePaths,
        setAiEditedFilePaths,
        unseenAiEditedFilePaths,
        setUnseenAiEditedFilePaths,
        processingFilesRef,
        handleTabClick,
        handleFileSelect,
        handleTabClose,
        handleTabReorder,
        handleTabMoveToBeginning,
        handleTabMoveToEnd,
        handleTabCloseAll,
        handleTabCloseOthers,
        handleEphemeralSave,
    };
}

// ---------------------------------------------------------------------------
// Debug-flag hook selection.
//
// Each disable* debug flag swaps a subsystem hook for a noop implementation.
// The selection is frozen in a useState initializer on first render — after
// DebugFlagBootstrap has merged the backend runtime flags, so the timing is
// identical to the old useMemo reads — and can never change for the lifetime
// of the mount because the setter is never exposed. The wrapper is called
// unconditionally, so hook order is stable and the Rules of Hooks hold.
// If a flag ever needs to change at runtime, move the branch INSIDE the
// subsystem hook (an `enabled` option); do not branch on it in a component.
// ---------------------------------------------------------------------------

function useNoopChatAdapter(..._args: Parameters<typeof useChatV2>) {
    return useNoopChat();
}

function useChatForLayout(...args: Parameters<typeof useChatV2>) {
    const [useImpl] = useState(() =>
        readDebugFlag('disableChatHook') ? useNoopChatAdapter : useChatV2,
    );
    return useImpl(...args);
}

function useUncommittedChangesDisabled(..._args: Parameters<typeof useUncommittedChanges>) {
    return {
        changes: [],
        acceptFile: async () => false,
        acceptAll: async () => false,
        rejectFile: async () => false,
        rejectAll: async () => false,
    };
}

function useUncommittedChangesForLayout(...args: Parameters<typeof useUncommittedChanges>) {
    const [useImpl] = useState(() =>
        readDebugFlag('disableUncommittedChanges')
            ? useUncommittedChangesDisabled
            : useUncommittedChanges,
    );
    return useImpl(...args);
}

function useGitStatusDisabled(..._args: Parameters<typeof useGitStatus>) {
    return {
        status: null,
        files: [],
        error: null,
        filesError: null,
        lastRefreshedAt: null,
        refresh: async () => undefined,
        stageFile: async (_path: string) => undefined,
        unstageFile: async (_path: string) => undefined,
        stageAll: async () => undefined,
        unstageAll: async () => undefined,
        commit: async (_message: string) => undefined,
        push: async () => undefined,
        diff: async (_path: string, _staged: boolean) => '',
        generateCommitMessage: async (_modelId?: string) => '',
        commitPreflight: async () => ({
            canCommit: false,
            isRepo: false,
            branch: null,
            isDetached: false,
            hasUpstream: false,
            hasConflicts: false,
            stagedCount: 0,
            errorMessage: 'Git status disabled',
            errorKey: 'git_disabled',
        }),
    };
}

function useGitStatusForLayout(...args: Parameters<typeof useGitStatus>) {
    const [useImpl] = useState(() =>
        readDebugFlag('disableGitStatus') ? useGitStatusDisabled : useGitStatus,
    );
    return useImpl(...args);
}

function useTabManagerForLayout(...args: Parameters<typeof useTabManager>) {
    const [useImpl] = useState(() =>
        readDebugFlag('disableTabManager') ? useNoopTabManager : useTabManager,
    );
    return useImpl(...args);
}

function useLayoutEventsDisabled(..._args: Parameters<typeof useLayoutEvents>) {
    return {
        researchProgress: null,
        finalizeResearchActivities: (_loading: boolean, _wasStoppedByUser: boolean) => undefined,
    };
}

function useLayoutEventsForLayout(...args: Parameters<typeof useLayoutEvents>) {
    const [useImpl] = useState(() =>
        readDebugFlag('disableLayoutEvents') ? useLayoutEventsDisabled : useLayoutEvents,
    );
    return useImpl(...args);
}

function useProjectStateDisabled(..._args: Parameters<typeof useProjectState>) {
    return { loaded: true, isClosing: false, saveState: async () => {} };
}

function useProjectStateForLayout(...args: Parameters<typeof useProjectState>) {
    const [useImpl] = useState(() =>
        readDebugFlag('disableProjectState') ? useProjectStateDisabled : useProjectState,
    );
    return useImpl(...args);
}

function useWarmupDisabled(..._args: Parameters<typeof useWarmup>) {
    return { trackActivity: () => undefined };
}

function useWarmupForLayout(...args: Parameters<typeof useWarmup>) {
    const [useImpl] = useState(() =>
        readDebugFlag('disableWarmup') ? useWarmupDisabled : useWarmup,
    );
    return useImpl(...args);
}

const AppLayoutInner: React.FC = () => {
    recordDebugPerf('Layout.render');
    const { t } = useTranslation();
    const appWindow = useMemo(() => getCurrentWindow(), []);
    const { bootstrap } = useStartupBootstrap();
    const disableTerminalSurface = useMemo(() => readDebugSurfaceFlag('disableTerminal'), []);
    const disableEditorSurface = useMemo(() => readDebugSurfaceFlag('disableEditor'), []);
    const disableChatSurface = useMemo(() => readDebugSurfaceFlag('disableChat'), []);
    const disableActivityBar = useMemo(() => readDebugFlag('disableActivityBar'), []);
    const disableSidebarOverlay = useMemo(() => readDebugFlag('disableSidebarOverlay'), []);
    const disableEditorChrome = useMemo(() => readDebugFlag('disableEditorChrome'), []);
    const disableChatChrome = useMemo(() => readDebugFlag('disableChatChrome'), []);
    const disableEditorWidthObserver = useMemo(() => readDebugFlag('disableEditorWidthObserver'), []);

    // Sidebar State
    const [isSidebarOpen, setIsSidebarOpen] = useState(false);
    const [hasOpenedSidebar, setHasOpenedSidebar] = useState(false);
    const [activeSidebar, setActiveSidebar] = useState<'explorer' | 'git' | 'history'>('explorer');
    const [newFileRequest, setNewFileRequest] = useState<{ id: number; isDir: boolean } | null>(null);
    const [editorNavigationTarget, setEditorNavigationTarget] = useState<{
        path: string;
        line: number;
        character: number;
        requestId: number;
    } | null>(null);
    const sidebarRef = useRef<HTMLDivElement>(null);
    const activityBarRef = useRef<HTMLDivElement>(null);
    const [shutdownPrompt, setShutdownPrompt] = useState<ShutdownPromptState | null>(null);
    const [shutdownSaveError, setShutdownSaveError] = useState<ShutdownSaveErrorState | null>(null);
    const [autoApproveRunCommands, setAutoApproveRunCommands] = useState<boolean>(
        () => bootstrap?.auto_approve_run_commands ?? false,
    );
    const isGitSidebarVisible = isSidebarOpen && activeSidebar === 'git';

    useEffect(() => {
        if (isSidebarOpen && !hasOpenedSidebar) {
            setHasOpenedSidebar(true);
        }
    }, [hasOpenedSidebar, isSidebarOpen]);

    // Track window maximized and fullscreen state for resize borders
    const [isMaximized, setIsMaximized] = useState(false);
    const [isFullscreen, setIsFullscreen] = useState(false);

    useEffect(() => {
        let disposed = false;
        let unlisten: (() => void) | undefined;
        const setupListener = async () => {
            const maximized = await appWindow.isMaximized();
            if (disposed) return;
            setIsMaximized(maximized);
            const fullscreen = await appWindow.isFullscreen();
            if (disposed) return;
            setIsFullscreen(fullscreen);
            const dispose = await appWindow.onResized(async () => {
                if (disposed) return;
                setIsMaximized(await appWindow.isMaximized());
                if (disposed) return;
                setIsFullscreen(await appWindow.isFullscreen());
            });
            if (disposed) {
                dispose();
                return;
            }
            unlisten = dispose;
        };
        void setupListener();
        return () => {
            disposed = true;
            if (unlisten) unlisten();
        };
    }, [appWindow]);

    const handleResizeMouseDown = useCallback((
        e: React.MouseEvent,
        direction: 'East' | 'North' | 'NorthEast' | 'NorthWest' | 'South' | 'SouthEast' | 'SouthWest' | 'West'
    ) => {
        if (e.button !== 0) return; // Only drag-resize on primary click
        e.preventDefault();
        e.stopPropagation();
        appWindow.startResizeDragging(direction).catch((err) => {
            console.error('[Layout] Failed to start resize dragging:', err);
        });
    }, [appWindow]);

    // Latest dirty active-file buffer content, read at chat-send time so each
    // turn's workspace payload can be hashed from the same buffer warmup uses.
    // Kept in a ref because useChatV2 runs before the editor buffer registry is
    // set up below.
    const [workspacePath, setWorkspacePath] = useState<string | null>(
        () => bootstrap?.core_state.workspace.path ?? null,
    );
    const activeBufferContentForChatRef = useRef<string | null>(null);
    const getActiveBufferContentForChat = useCallback(
        () => activeBufferContentForChatRef.current,
        [],
    );
    const chat = useChatForLayout({
        autoApproveRunCommands,
        getActiveBufferContent: getActiveBufferContentForChat,
        workspacePath,
    });
    const selectedModelId = useChatSelectedModelId();
    const preferredModelId = useChatPreferredModelId();
    const wasStoppedByUserRef = useRef(false);
    const {
        changes: uncommittedChanges,
        acceptFile: acceptFileChange,
        acceptAll: acceptAllChanges,
        rejectFile: rejectFileChange,
        rejectAll: rejectAllChanges,
    } = useUncommittedChangesForLayout();
    const {
        status: gitStatus,
        files: gitFiles,
        error: gitError,
        filesError: gitFilesError,
        lastRefreshedAt: gitLastRefreshedAt,
        refresh: refreshGitStatus,
        stageFile: stageGitFile,
        unstageFile: unstageGitFile,
        stageAll: stageAllGit,
        unstageAll: unstageAllGit,
        commit: commitGit,
        push: pushGit,
        diff: diffGit,
        generateCommitMessage: generateGitCommitMessage,
        commitPreflight: commitPreflightGit,
    } = useGitStatusForLayout({ includeFiles: isGitSidebarVisible, workspacePath });
    const gitChangedCount = gitStatus?.changedCount ?? 0;
    const {
        setSelectedModelId,
        refreshModels,
        stopGeneration: stopChatGeneration,
        sendMessage: sendChatMessage,
    } = chat;
    const terminalPaneRef = useRef<TerminalPaneHandle>(null);

    const handleStopGeneration = useCallback(async () => {
        wasStoppedByUserRef.current = true;
        await stopChatGeneration();
    }, [stopChatGeneration]);

    // Derive initial restored tabs synchronously from bootstrap.project_state so
    // the very first frame shows open tabs with zero WelcomePage flash.
    const initialTabState = useMemo(() => {
        const ps = bootstrap?.project_state;
        if (!ps || !ps.open_tabs || ps.open_tabs.length === 0) {
            return { initialTabs: [] as Tab[], initialActiveTabId: null as string | null };
        }
        const initialTabs: Tab[] = ps.open_tabs.map((tab) => ({
            id: tab.id,
            title: tab.title,
            type: tab.type as 'file' | 'ephemeral',
            path: tab.path,
        }));
        const matched = ps.active_file
            ? initialTabs.find((tab) => tab.path === ps.active_file)
            : undefined;
        return {
            initialTabs,
            initialActiveTabId: matched?.id ?? initialTabs[0]?.id ?? null,
        };
        // Intentionally computed once from initial bootstrap snapshot.
        // eslint-disable-next-line react-hooks/exhaustive-deps
    }, []);

    const beforeCloseTabsRef = useRef<((tabsToClose: Tab[]) => Promise<boolean>) | null>(null);
    const tabManagerOptions = useMemo(() => ({
        ...initialTabState,
        beforeCloseTabs: (tabsToClose: Tab[]) => (
            beforeCloseTabsRef.current
                ? beforeCloseTabsRef.current(tabsToClose)
                : Promise.resolve(true)
        ),
    }), [initialTabState]);

    // Tab management (CRUD, history, keyboard shortcuts, backend sync)
    const tabManager = useTabManagerForLayout(uncommittedChanges, tabManagerOptions);
    const {
        tabs, setTabs, activeTabId, setActiveTabId, activeTab, activeFilename,
        aiEditedFilePaths, setAiEditedFilePaths,
        unseenAiEditedFilePaths, setUnseenAiEditedFilePaths,
        processingFilesRef, handleTabClick, handleFileSelect, handleTabClose,
        handleTabReorder, handleTabMoveToBeginning, handleTabMoveToEnd,
        handleTabCloseAll, handleTabCloseOthers, handleEphemeralSave,
    } = tabManager;

    // Sync active tab and open file paths to EditorContext
    const { setActiveFile, setOpenFiles, getEditorSnapshot } = useEditorActions();
    const activeFilePath = activeTab?.path ?? null;
    const openFilePathsJson = useMemo(
        () => JSON.stringify(
            tabs
                .filter(t => t.type === 'file' && t.path)
                .map(t => t.path!),
        ),
        [tabs],
    );
    const pendingTabContentStateRef = useRef<{
        tabId: string;
        state: EditorContentState;
    } | null>(null);
    const pendingTabContentTimerRef = useRef<ReturnType<typeof setTimeout> | null>(null);
    const activeContentSnapshotRef = useRef<(() => EditorContentState) | null>(null);
    const editorBufferRegistryRef = useRef<EditorBufferRegistry>({});
    const tabDirtyStates = useMemo(() => getTabDirtyStates(editorBufferRegistryRef.current, tabs), [tabs]);
    const appBarTabs = useMemo(() => tabs.map((tab) => ({
        id: tab.id,
        title: tab.title,
        path: tab.path,
        isEphemeral: tab.type === 'ephemeral',
        isDirty: tabDirtyStates.get(tab.id) ?? false,
        isDeletedOnDisk: Boolean(tab.isDeletedOnDisk),
        hasVirtualChanges: Boolean(tab.path && uncommittedChanges.some(change => change.file_path === tab.path)),
        isAiEdited: Boolean(tab.path && aiEditedFilePaths.has(tab.path)),
        hasUnreadAiEdit: Boolean(tab.path && unseenAiEditedFilePaths.has(tab.path)),
    })), [tabs, tabDirtyStates, uncommittedChanges, aiEditedFilePaths, unseenAiEditedFilePaths]);

    const requestShutdownDecision = useCallback((files: string[], overflowCount: number, context: UnsavedPromptContext = 'quit') => (
        new Promise<ShutdownDecision>((resolve) => {
            setShutdownPrompt({ files, overflowCount, context, resolve });
        })
    ), []);

    useEffect(() => {
        const fileTabs = tabs.filter((tab) => tab.type === 'file' && tab.path);
        if (fileTabs.length === 0) {
            return;
        }

        let disposed = false;

        const refreshOpenFilePresence = async (changedPaths?: string[]) => {
            const changedPathSet = changedPaths?.map(normalizeEditorPath);
            const tabsToCheck = changedPathSet
                ? fileTabs.filter((tab) => {
                    const tabPath = normalizeEditorPath(tab.path!);
                    return changedPathSet.some((changedPath) => (
                        tabPath === changedPath
                        || tabPath.endsWith(`/${changedPath}`)
                        || changedPath.endsWith(`/${tabPath}`)
                    ));
                })
                : fileTabs;

            if (tabsToCheck.length === 0) {
                return;
            }

            let existenceList: boolean[];
            try {
                existenceList = await invoke<boolean[]>('workspace_paths_exist', {
                    paths: tabsToCheck.map((tab) => tab.path!),
                });
            } catch (error) {
                console.warn('[Layout] Failed to check open file presence:', error);
                return;
            }

            if (disposed) {
                return;
            }

            const existsByTabId = new Map(
                tabsToCheck.map((tab, idx) => [tab.id, existenceList[idx] ?? true] as const),
            );
            setTabs((prev) => prev.map((tab) => {
                if (!existsByTabId.has(tab.id)) {
                    return tab;
                }

                const nextDeletedOnDisk = !existsByTabId.get(tab.id);
                if (Boolean(tab.isDeletedOnDisk) === nextDeletedOnDisk) {
                    return tab;
                }

                return {
                    ...tab,
                    isDeletedOnDisk: nextDeletedOnDisk,
                };
            }));
        };

        const unlistenPromise = listen<FileChangesDetectedPayload>('file-changes-detected', (event) => {
            void refreshOpenFilePresence(event.payload.paths);
        });

        return () => {
            disposed = true;
            unlistenPromise.then((unlisten) => unlisten());
        };
    }, [setTabs, tabs]);

    const requestShutdownSaveErrorAck = useCallback((message: string, context: UnsavedPromptContext = 'quit') => (
        new Promise<void>((resolve) => {
            setShutdownSaveError({ message, context, resolve });
        })
    ), []);

    const handleShutdownPromptDecision = useCallback((decision: ShutdownDecision) => {
        setShutdownPrompt((current) => {
            current?.resolve(decision);
            return null;
        });
    }, []);

    const handleShutdownSaveErrorAck = useCallback(() => {
        setShutdownSaveError((current) => {
            current?.resolve();
            return null;
        });
    }, []);

    useEffect(() => {
        if (!shutdownPrompt && !shutdownSaveError) {
            return;
        }

        const handleKeyDown = (event: KeyboardEvent) => {
            if (event.key === 'Escape') {
                if (shutdownSaveError) {
                    handleShutdownSaveErrorAck();
                    return;
                }
                handleShutdownPromptDecision('cancel');
            }
        };

        document.addEventListener('keydown', handleKeyDown);
        return () => document.removeEventListener('keydown', handleKeyDown);
    }, [handleShutdownPromptDecision, handleShutdownSaveErrorAck, shutdownPrompt, shutdownSaveError]);

    useEffect(() => {
        setActiveFile(activeFilePath);
    }, [activeFilePath, setActiveFile]);

    useEffect(() => {
        setOpenFiles(JSON.parse(openFilePathsJson) as string[]);
    }, [openFilePathsJson, setOpenFiles]);

    const handleOpenChatFile = useCallback((path: string) => {
        const highlightLines = findMatchingChangeRange(path, uncommittedChanges);
        handleFileSelect(path, highlightLines);
    }, [handleFileSelect, uncommittedChanges]);

    const handleExplorerFileSelect = useCallback((path: string, line?: number, character?: number) => {
        handleFileSelect(path);
        if (typeof line === 'number') {
            setEditorNavigationTarget((prev) => ({
                path,
                line,
                character: typeof character === 'number' ? character : 0,
                requestId: (prev?.requestId ?? 0) + 1,
            }));
        }
    }, [handleFileSelect]);

    const handleRequestNewFile = useCallback(() => {
        setActiveSidebar('explorer');
        setHasOpenedSidebar(true);
        setIsSidebarOpen(true);
        setNewFileRequest((prev) => ({
            id: (prev?.id ?? 0) + 1,
            isDir: false,
        }));
    }, []);

    const handlePrependConversation = useCallback((messages: ChatMessage[]) => {
        chat.setConversation((current: ChatMessage[]) => [...messages, ...current]);
    }, [chat]);

    const handleImplementPlan = useCallback((planText: string) => {
        const trimmedPlan = planText.trim();
        if (!trimmedPlan) {
            return;
        }

        chat.setChatMode('code');
        chat.sendMessage(
            `${t('chat.implementPlanMessage')}\n\n${trimmedPlan}`,
            undefined,
            undefined,
            'code'
        );
    }, [chat, t]);

    const flushPendingTabContentState = useCallback((tabId?: string | null) => {
        const pending = pendingTabContentStateRef.current;
        if (!pending) {
            return;
        }
        if (tabId && pending.tabId !== tabId) {
            return;
        }

        if (pendingTabContentTimerRef.current) {
            clearTimeout(pendingTabContentTimerRef.current);
            pendingTabContentTimerRef.current = null;
        }

        pendingTabContentStateRef.current = null;
        editorBufferRegistryRef.current = applyEditorContentSnapshot(editorBufferRegistryRef.current, pending.state);

        setTabs(prev => {
            const targetTabId = getEditorContentSnapshotTargetId(
                prev.filter(tab => tab.type === 'file'),
                pending.tabId,
                pending.state,
            );
            if (!targetTabId) {
                return prev;
            }

            return prev.map(tab => {
                if (tab.id !== targetTabId) {
                    return tab;
                }

                return applyEditorContentSnapshotToMirror(tab, pending.state, {
                    mirrorDraftContent: false,
                    mirrorDirtySavedContent: false,
                });
            });
        });
    }, [setTabs]);

    useEffect(() => {
        return () => {
            flushPendingTabContentState(activeTabId);
        };
    }, [activeTabId, flushPendingTabContentState]);

    const handleActiveTabContentStateChange = useCallback((state: EditorContentState) => {
        if (!activeTabId) return;

        const targetTabId = getEditorContentSnapshotTargetId(
            tabs.filter(tab => tab.type === 'file'),
            activeTabId,
            state,
        );
        if (!targetTabId) return;
        editorBufferRegistryRef.current = applyEditorContentSnapshot(editorBufferRegistryRef.current, state);

        pendingTabContentStateRef.current = {
            tabId: targetTabId,
            state,
        };

        if (pendingTabContentTimerRef.current) {
            clearTimeout(pendingTabContentTimerRef.current);
        }

        if (shouldFlushEditorContentSnapshotImmediately(state)) {
            flushPendingTabContentState(targetTabId);
            return;
        }

        pendingTabContentTimerRef.current = setTimeout(() => {
            flushPendingTabContentState(targetTabId);
        }, 120);
    }, [activeTabId, flushPendingTabContentState, tabs]);

    useEffect(() => {
        editorBufferRegistryRef.current = pruneEditorBufferRegistry(
            editorBufferRegistryRef.current,
            (JSON.parse(openFilePathsJson) as string[]),
        );
    }, [openFilePathsJson]);

    useEffect(() => {
        editorBufferRegistryRef.current = applyEditorContentSnapshots(
            editorBufferRegistryRef.current,
            getEditorContentSnapshotsFromMirrors(
                editorBufferRegistryRef.current,
                tabs.filter(tab => tab.type === 'file'),
                activeTabId,
            ),
        );
    }, [activeTabId, tabs]);

    const handleRegisterContentSnapshot = useCallback((getSnapshot: (() => EditorContentState) | null) => {
        activeContentSnapshotRef.current = getSnapshot;
    }, []);

    // Tauri event listeners (file open, research progress, change-applied, etc.)
    const { researchProgress, finalizeResearchActivities } = useLayoutEventsForLayout({
            tabs,
            setTabs,
            setActiveTabId,
            setAiEditedFilePaths,
            setUnseenAiEditedFilePaths,
            processingFilesRef,
            setConversation: chat.setConversation,
        });

    // Settings modal state
    const [isSettingsOpen, setIsSettingsOpen] = useState(false);
    const [initialSettingsSection, setInitialSettingsSection] = useState<import('./SettingsModal').SettingsSection | undefined>(undefined);

    // Listen for open-settings custom event (from WelcomePage or ChatPanel)
    useEffect(() => {
        const handleOpenSettings = (event: Event) => {
            const customEvent = event as CustomEvent<{ section?: import('./SettingsModal').SettingsSection }>;
            setInitialSettingsSection(customEvent.detail?.section);
            setIsSettingsOpen(true);
        };
        document.addEventListener('open-settings', handleOpenSettings);
        return () => document.removeEventListener('open-settings', handleOpenSettings);
    }, []);

    const openConfigurationSettings = useCallback(() => {
        setInitialSettingsSection('configuration');
        setIsSettingsOpen(true);
    }, []);

    const openDefaultSettings = useCallback(() => {
        setInitialSettingsSection(undefined);
        setIsSettingsOpen(true);
    }, []);

    // Listen for telegram_command events
    useEffect(() => {
        const unlistenPromise = listen<string>('telegram_command', (event) => {
            const command = event.payload;
            console.debug('[Layout] Received telegram_command:', command);
            sendChatMessage(command);
        });

        return () => {
            unlistenPromise.then(unlisten => unlisten());
        };
    }, [sendChatMessage]);

    // First-time setup modal state (RFC-002) — hydrated synchronously from bootstrap
    const [showStorageSetup, setShowStorageSetup] = useState<boolean>(
        () => bootstrap?.has_zblade_directory === false,
    );
    const { status: symbolsIndexStatus } = useSymbolsIndexStatus(workspacePath, true);
    const indexHealth = symbolsIndexStatus?.health ?? null;
    const [projectId, setProjectId] = useState<string | null>(
        () => bootstrap?.core_state.workspace.project_id ?? null,
    );
    const bootstrapAppliedRef = useRef(Boolean(bootstrap));
    const bootstrapWorkspacePathRef = useRef<string | null>(bootstrap?.core_state.workspace.path ?? null);
    const bootstrapHasApiKey = useMemo(() => {
        if (!bootstrap) return null;
        return Boolean(bootstrap.remote_settings.has_api_key || bootstrap.remote_settings.api_key);
    }, [bootstrap]);

    const projectName = useMemo(() => {
        if (!workspacePath) return null;
        const normalized = workspacePath.replace(/[/\\]+$/, '');
        const segments = normalized.split(/[/\\]/).filter(Boolean);
        return segments.length > 0 ? segments[segments.length - 1] : null;
    }, [workspacePath]);

    useEffect(() => {
        const titleParts = [t('app.name')];
        if (projectName) titleParts.push(projectName);
        if (activeFilename) titleParts.push(activeFilename);
        const title = titleParts.join(' - ');
        invoke('set_window_title', { title }).catch((err) => {
            console.error('[Layout] Failed to set native window title:', err);
            appWindow.setTitle(title).catch((fallbackErr) => {
                console.error('[Layout] Failed to set window title:', fallbackErr);
            });
        });
        document.title = title;
    }, [appWindow, projectName, activeFilename, t]);

    useEffect(() => {
        if (!bootstrap || bootstrapAppliedRef.current) return;

        bootstrapAppliedRef.current = true;
        setWorkspacePath(bootstrap.core_state.workspace.path);
        setProjectId(bootstrap.core_state.workspace.project_id);

        if (bootstrap.has_zblade_directory !== null) {
            const exists = bootstrap.has_zblade_directory;
            if (!exists) {
                setShowStorageSetup(true);
            }
        } else {
            setShowStorageSetup(false);
        }
    }, [bootstrap]);

    useEffect(() => {
        if (!workspacePath) {
            setAutoApproveRunCommands(false);
            return;
        }

        let disposed = false;
        let unlistenProjectSettings: (() => void) | undefined;

        const loadAutoApproveRunCommands = async () => {
            try {
                const settings = await invoke<BackendSettings>('load_project_settings', {
                    projectPath: workspacePath,
                });
                if (!disposed) {
                    setAutoApproveRunCommands(settings.auto_approve_run_commands === true);
                }
            } catch (error) {
                if (!disposed) {
                    setAutoApproveRunCommands(false);
                }
                console.debug('[Layout] Failed to load auto-approve run command setting:', error);
            }
        };

        const isInitialBootstrapWorkspace =
            bootstrap !== null && workspacePath === bootstrapWorkspacePathRef.current;

        if (!isInitialBootstrapWorkspace) {
            void loadAutoApproveRunCommands();
        }
        void listen('project-settings-changed', () => {
            void loadAutoApproveRunCommands();
        }).then((unlisten) => {
            if (disposed) {
                unlisten();
                return;
            }
            unlistenProjectSettings = unlisten;
        });

        return () => {
            disposed = true;
            unlistenProjectSettings?.();
        };
    }, [bootstrap, workspacePath]);

    // Resize handlers (terminal + chat panel drag) — initialized from bootstrap
    // so terminal height and chat panel width never jump after launch.
    const editorColumnRef = useRef<HTMLDivElement>(null);
    const {
        terminalHeight, setTerminalHeight,
        chatPanelWidth, setChatPanelWidth,
        isTerminalDragging, isChatDragging,
        handleTerminalMouseDown, handleChatMouseDown,
    } = useResizeHandlers({
        editorColumnRef,
        initialTerminalHeight: bootstrap?.project_state?.terminal_height ?? 300,
        initialChatPanelWidth: bootstrap?.project_state?.chat_panel_width ?? 450,
    });

    // Apply model and terminal restoration from pre-hydrated bootstrap.project_state once.
    const bootstrapProjectRestoredRef = useRef(false);
    useEffect(() => {
        if (bootstrapProjectRestoredRef.current) return;
        const ps = bootstrap?.project_state;
        if (!ps) return;
        bootstrapProjectRestoredRef.current = true;
        if (ps.selected_model_id) {
            setSelectedModelId(ps.selected_model_id);
        }
        if (ps.terminals && ps.terminals.length > 0 && terminalPaneRef.current) {
            terminalPaneRef.current.restoreTerminals(
                ps.terminals,
                ps.active_terminal_id || undefined,
            );
        }
        window.dispatchEvent(new CustomEvent('uncommitted-changes-updated'));
    }, [bootstrap, setSelectedModelId]);

    // Handle project state restoration
    const handleStateLoaded = useCallback((state: ProjectState) => {
        console.debug('[Layout] Restoring project state:', state);

        // Restore tabs
        if (state.open_tabs && state.open_tabs.length > 0) {
            const restoredTabs: Tab[] = state.open_tabs.map(t => ({
                id: t.id,
                title: t.title,
                type: t.type as 'file' | 'ephemeral',
                path: t.path,
            }));
            setTabs(restoredTabs);

            // Restore active tab
            if (state.active_file) {
                const restoredActive = restoredTabs.find(t => t.path === state.active_file);
                if (restoredActive) {
                    setActiveTabId(restoredActive.id);
                }
            } else if (restoredTabs.length > 0) {
                setActiveTabId(restoredTabs[0].id);
            }
        }

        // Restore terminal height
        if (state.terminal_height) {
            setTerminalHeight(state.terminal_height);
        }

        // Restore chat panel width
        if (state.chat_panel_width) {
            setChatPanelWidth(state.chat_panel_width);
        }

        // Restore selected model
        if (state.selected_model_id) {
            setSelectedModelId(state.selected_model_id);
        }

        // Restore terminals unconditionally so projects with no saved terminals clear previous ones.
        if (terminalPaneRef.current) {
            terminalPaneRef.current.restoreTerminals(
                state.terminals ?? [],
                state.active_terminal_id || undefined
            );
        }

        // Project state load can restore pending uncommitted AI changes in backend state.
        // Notify all hook instances to refresh and show accept/reject prompts after startup.
        window.dispatchEvent(new CustomEvent('uncommitted-changes-updated'));
    }, [setSelectedModelId, setTerminalHeight, setChatPanelWidth, setTabs, setActiveTabId]);

    const [terminalState, setTerminalState] = useState<TerminalPaneState>({
        terminals: [], activeId: '',
    });
    const activeEditorContentState = activeTab?.type === 'file'
        ? getEditorContentSnapshotForMirror(editorBufferRegistryRef.current, activeTab)
        : null;
    // Publish the dirty buffer for the chat send path (see ref declaration
    // above). Clean/unavailable → null so the backend hashes disk content.
    activeBufferContentForChatRef.current = activeEditorContentState?.isDirty
        ? (activeEditorContentState.draftContent ?? null)
        : null;
    const activeUncommittedChange = activeTab?.type === 'file' && activeTab.path
        ? findMatchingChange(activeTab.path, uncommittedChanges)
        : undefined;

    const confirmUnsavedChangesForTabs = useCallback(async (
        targetTabs: Tab[],
        context: UnsavedPromptContext,
    ): Promise<boolean> => {
        let registryForCheck = editorBufferRegistryRef.current;

        // Apply debounced pending tab state first so the live active editor
        // snapshot always wins for the active file.
        const pending = pendingTabContentStateRef.current;
        if (pending) {
            registryForCheck = applyEditorContentSnapshot(registryForCheck, pending.state);
        }

        const activeSnapshot = activeContentSnapshotRef.current?.();
        if (activeSnapshot) {
            registryForCheck = applyEditorContentSnapshot(registryForCheck, activeSnapshot);
        }
        editorBufferRegistryRef.current = registryForCheck;

        const targetFileTabs = targetTabs.filter(tab => tab.type === 'file');
        const dirtySaveCandidates = getOpenDirtyEditorSaveCandidatesFromMirrors(
            registryForCheck,
            targetFileTabs,
        );

        if (dirtySaveCandidates.length === 0) {
            return true;
        }

        const filesForPrompt = getDirtyEditorSaveCandidateDisplayNames(
            dirtySaveCandidates.slice(0, 5),
            targetFileTabs,
            t('editor.untitled'),
        );
        const decision = await requestShutdownDecision(
            filesForPrompt,
            Math.max(0, dirtySaveCandidates.length - filesForPrompt.length),
            context,
        );

        if (decision === 'cancel') {
            return false;
        }

        if (decision === 'discard') {
            return true;
        }

        try {
            await Promise.all(dirtySaveCandidates.map(candidate => invoke('write_file_content', {
                path: candidate.path,
                content: candidate.draft,
            })));
            editorBufferRegistryRef.current = markEditorSaveCandidatesClean(
                editorBufferRegistryRef.current,
                dirtySaveCandidates,
            );
            const savedPaths = new Set(dirtySaveCandidates.map(c => normalizeEditorPath(c.path)));
            const savedDraftByPath = new Map(dirtySaveCandidates.map(c => [normalizeEditorPath(c.path), c.draft]));
            setTabs(prev => prev.map(tab => {
                if (tab.type !== 'file' || !tab.path) return tab;
                const norm = normalizeEditorPath(tab.path);
                if (!savedPaths.has(norm)) return tab;
                return {
                    ...tab,
                    savedContent: savedDraftByPath.get(norm) ?? tab.savedContent,
                    draftContent: undefined,
                    isDirty: false,
                    isDeletedOnDisk: false,
                };
            }));
            if (pendingTabContentStateRef.current?.state.filePath
                && savedPaths.has(normalizeEditorPath(pendingTabContentStateRef.current.state.filePath))) {
                pendingTabContentStateRef.current = null;
                if (pendingTabContentTimerRef.current) {
                    clearTimeout(pendingTabContentTimerRef.current);
                    pendingTabContentTimerRef.current = null;
                }
            }
            return true;
        } catch (error) {
            console.error('[Layout] Failed to save dirty files:', error);
            const errorMessage = error instanceof Error ? error.message : String(error);
            await requestShutdownSaveErrorAck(errorMessage, context);
            return false;
        }
    }, [requestShutdownDecision, requestShutdownSaveErrorAck, setTabs, t]);

    beforeCloseTabsRef.current = useCallback(
        (tabsToClose: Tab[]) => confirmUnsavedChangesForTabs(tabsToClose, 'closeTabs'),
        [confirmUnsavedChangesForTabs],
    );

    const handleBeforeShutdown = useCallback(
        () => confirmUnsavedChangesForTabs(tabs, 'quit'),
        [confirmUnsavedChangesForTabs, tabs],
    );

    // Project state persistence
    const { loaded: stateLoaded, isClosing, saveState } = useProjectStateForLayout({
        projectPath: workspacePath,
        tabs,
        activeTabId,
        selectedModelId: preferredModelId || selectedModelId,
        terminals: terminalState.terminals,
        activeTerminalId: terminalState.activeId,
        terminalHeight,
        chatPanelWidth,
        initialState: bootstrap ? bootstrap.project_state : undefined,
        initialStateProjectPath: bootstrap?.core_state.workspace.path ?? null,
        onStateLoaded: handleStateLoaded,
        beforeShutdown: handleBeforeShutdown,
    });

    const openProjectPath = useCallback(async (selected: string) => {
        // Selecting the current project won't trigger a state reload. Keep its
        // open tabs and unsaved editor buffers intact.
        if (selected === workspacePath) {
            setActiveSidebar('explorer');
            setIsSidebarOpen(true);
            return;
        }
        const canSwitch = await confirmUnsavedChangesForTabs(tabs, 'switchProject');
        if (!canSwitch) {
            return;
        }
        // Save before changing the backend workspace and its pending AI edits.
        await saveState();
        // Reset previous workspace terminals before switching so they cannot leak into the next project.
        terminalPaneRef.current?.restoreTerminals([]);
        setTerminalState({ terminals: [], activeId: '' });
        await invoke('open_workspace', { path: selected });
        setWorkspacePath(selected);
        setShowStorageSetup(false);
        setTabs([]);
        setActiveTabId(null);
        editorBufferRegistryRef.current = {};
        pendingTabContentStateRef.current = null;
        if (pendingTabContentTimerRef.current) {
            clearTimeout(pendingTabContentTimerRef.current);
            pendingTabContentTimerRef.current = null;
        }
        setActiveSidebar('explorer');
        setIsSidebarOpen(true);
        setProjectId(await invoke<string | null>('get_project_id', { workspacePath: selected }));
    }, [confirmUnsavedChangesForTabs, saveState, setActiveTabId, setTabs, tabs, workspacePath]);

    const handleOpenProject = useCallback(async () => {
        try {
            const selected = await open({
                directory: true,
                multiple: false,
                title: t('fileTree.openProject'),
            });
            if (!selected || Array.isArray(selected)) {
                return;
            }

            await openProjectPath(selected);
        } catch (error) {
            console.error('[Layout] Failed to open project:', error);
        }
    }, [openProjectPath, t]);

    // Cache warmup (Blade Protocol v2.1 + context prefetch)
    // Automatically warms cache on launch, model change, workspace change,
    // active-file change, and save — carrying an editor/workspace context
    // bundle so zcoderd can prewarm the provider prompt cache.
    // Wait for stateLoaded to prevent multiple warmups during initialization
    const activeFileDirtyForWarmup = Boolean(activeEditorContentState?.isDirty);
    const getWarmupEditorSnapshot = useCallback((): EditorWarmupSnapshot => {
        const editorSnap = getEditorSnapshot();
        const openFiles = tabs
            .filter((tab) => tab.type === 'file' && tab.path)
            .map((tab, index) => ({
                path: tab.path!,
                isModified: tabDirtyStates.get(tab.id) ?? false,
                tabOrder: index,
            }));
        const contentState = activeTab?.type === 'file'
            ? getEditorContentSnapshotForMirror(editorBufferRegistryRef.current, activeTab)
            : null;
        return {
            activeFile: activeFilePath,
            cursor: editorSnap.cursorLine != null && editorSnap.cursorColumn != null
                ? { line: editorSnap.cursorLine, column: editorSnap.cursorColumn }
                : null,
            selection: editorSnap.selectionStartLine != null && editorSnap.selectionEndLine != null
                ? {
                    start: { line: editorSnap.selectionStartLine, column: 1 },
                    end: { line: editorSnap.selectionEndLine, column: 1 },
                }
                : null,
            visibleRange: null, // not tracked in frontend state yet
            openFiles,
            activeBufferContent: contentState?.isDirty
                ? contentState.draftContent ?? null
                : null,
        };
    }, [tabs, tabDirtyStates, activeTab, activeFilePath, getEditorSnapshot]);
    const warmupEditorContext = useMemo(() => ({
        activeFilePath,
        activeFileDirty: activeFileDirtyForWarmup,
        getSnapshot: getWarmupEditorSnapshot,
    }), [activeFilePath, activeFileDirtyForWarmup, getWarmupEditorSnapshot]);
    // Return value intentionally unused: the hook runs for its warmup effects.
    useWarmupForLayout(workspacePath, selectedModelId, stateLoaded, warmupEditorContext);

    // Finalize research activities when chat loading transitions, subscribed
    // imperatively so chat streaming/loading changes never re-render Layout.
    useEffect(() => {
        const syncLoading = () => {
            const isLoading = chatStore.getState().loading;
            if (isLoading) {
                wasStoppedByUserRef.current = false;
            }
            finalizeResearchActivities(isLoading, wasStoppedByUserRef.current);
        };
        syncLoading();
        return chatStore.subscribeSlice('loading', syncLoading);
    }, [finalizeResearchActivities]);

    // Measure editor column width so AppBar can constrain the tab strip to it
    const [editorColumnWidth, setEditorColumnWidth] = useState<number | undefined>(undefined);
    useEffect(() => {
        if (disableEditorWidthObserver) {
            setEditorColumnWidth(undefined);
            return;
        }

        const el = editorColumnRef.current;
        if (!el) return;
        const ro = new ResizeObserver(entries => {
            recordDebugPerf('Layout.editorWidthObserver');
            setEditorColumnWidth(entries[0].contentRect.width);
        });
        ro.observe(el);
        return () => ro.disconnect();
    }, [disableEditorWidthObserver]);

    // Toggle sidebar function
    const toggleSidebar = (view: 'explorer' | 'git' | 'history') => {
        if (isSidebarOpen && activeSidebar === view) {
            setIsSidebarOpen(false);
        } else {
            setActiveSidebar(view);
            setIsSidebarOpen(true);
        }
    };

    // Close the sidebar when clicking anywhere outside the sidebar panel and activity bar.
    // Ignores clicks inside the context-menu portal so that right-click actions
    // (e.g. creating a new file/folder) don't close the sidebar before the
    // menu item's onClick fires.
    useEffect(() => {
        if (!isSidebarOpen) return;
        const handlePointerDown = (event: PointerEvent) => {
            const target = event.target as Node | null;
            if (!target) return;
            if (sidebarRef.current?.contains(target)) return;
            if (activityBarRef.current?.contains(target)) return;
            if (target instanceof Element && target.closest('[data-context-menu]')) return;
            setIsSidebarOpen(false);
        };
        document.addEventListener('pointerdown', handlePointerDown, true);
        return () => document.removeEventListener('pointerdown', handlePointerDown, true);
    }, [isSidebarOpen]);

    const editorViewportBottomInset = !disableTerminalSurface && terminalHeight > 0 ? terminalHeight : 0;
    const desktopShellV1 = readDebugFlag('desktopShellV1');
    const shellGap = desktopShellV1 ? '0px' : 'var(--panel-gap)';
    const activityBarStyle: React.CSSProperties = desktopShellV1 ? {
        width: '46px',
        backgroundColor: 'var(--surface-toolbar)',
        borderRadius: '0',
        borderRight: '1px solid var(--separator-default)',
        boxShadow: 'var(--shadow-persistent)',
    } : {
        width: '46px',
        backgroundColor: 'var(--bg-panel)',
        borderRadius: 'var(--panel-radius)',
        border: '1px solid var(--border-default)',
        boxShadow: 'var(--panel-shadow)',
    };
    const sidebarStyle: React.CSSProperties = desktopShellV1 ? {
        left: disableActivityBar ? '0px' : '46px',
        borderRadius: '0',
        borderRight: '1px solid var(--separator-default)',
        boxShadow: 'var(--shadow-persistent)',
        zIndex: 200,
        transform: isSidebarOpen ? 'translateX(0)' : 'translateX(-100%)',
    } : {
        left: disableActivityBar ? 'var(--panel-gap)' : 'calc(46px + 2 * var(--panel-gap))',
        borderRadius: 'var(--panel-radius)',
        border: '1px solid var(--border-default)',
        boxShadow: isSidebarOpen ? 'var(--panel-shadow)' : 'none',
        zIndex: 200,
        transform: isSidebarOpen ? 'translateX(0)' : 'translateX(-100%)',
    };
    const editorChromeStyle: React.CSSProperties | undefined = disableEditorChrome ? undefined : desktopShellV1 ? {
        backgroundColor: 'var(--surface-editor)',
        borderRadius: '0',
        borderRight: '1px solid var(--separator-default)',
        boxShadow: 'var(--shadow-persistent)',
    } : {
        backgroundColor: 'var(--bg-editor)',
        borderRadius: 'var(--panel-radius)',
        border: '1px solid var(--border-default)',
        boxShadow: 'var(--panel-shadow)',
    };
    const terminalDrawerStyle: React.CSSProperties = {
        height: terminalHeight,
        backgroundColor: 'var(--term-bg)',
        borderRadius: disableEditorChrome || desktopShellV1 ? '0' : `0 0 var(--panel-radius) var(--panel-radius)`,
        boxShadow: disableEditorChrome || desktopShellV1 ? 'none' : '0 -10px 28px rgba(0,0,0,0.45)',
        transform: terminalHeight > 0 ? 'translateY(0)' : 'translateY(100%)',
        transition: isTerminalDragging ? 'none' : 'transform var(--transition-base)',
    };
    const chatChromeStyle: React.CSSProperties = disableChatChrome ? {
        width: chatPanelWidth,
    } : desktopShellV1 ? {
        width: chatPanelWidth,
        backgroundColor: 'var(--surface-pane)',
        borderRadius: '0',
        borderLeft: '1px solid var(--separator-default)',
        boxShadow: 'var(--shadow-persistent)',
    } : {
        width: chatPanelWidth,
        backgroundColor: 'var(--bg-panel)',
        borderRadius: 'var(--panel-radius)',
        border: '1px solid var(--border-default)',
        boxShadow: 'var(--panel-shadow)',
    };
    const statusBarStyle = useMemo<React.CSSProperties>(() => (desktopShellV1 ? {
        height: '24px',
        backgroundColor: 'var(--surface-toolbar)',
        margin: '0',
        borderRadius: '0',
        borderTop: '1px solid var(--separator-default)',
        boxShadow: 'var(--shadow-persistent)',
    } : {
        height: '24px',
        backgroundColor: 'var(--bg-panel)',
        margin: '0 var(--panel-gap) var(--panel-gap)',
        borderRadius: 'var(--panel-radius)',
        border: '1px solid var(--border-default)',
        boxShadow: 'var(--panel-shadow)',
    }), [desktopShellV1]);

    return (
        <div className="h-screen w-screen bg-(--bg-app) overflow-hidden flex flex-col relative font-sans text-(--fg-primary)">
            {/* Window Resize Handles for Frameless/Undecorated Window */}
            {!isMaximized && !isFullscreen && (
                <>
                    {/* Corners */}
                    <div
                        className="absolute top-0 left-0 w-2 h-2 z-[9999] cursor-nw-resize select-none"
                        onMouseDown={(e) => handleResizeMouseDown(e, 'NorthWest')}
                    />
                    <div
                        className="absolute top-0 right-0 w-2 h-2 z-[9999] cursor-ne-resize select-none"
                        onMouseDown={(e) => handleResizeMouseDown(e, 'NorthEast')}
                    />
                    <div
                        className="absolute bottom-0 left-0 w-2 h-2 z-[9999] cursor-sw-resize select-none"
                        onMouseDown={(e) => handleResizeMouseDown(e, 'SouthWest')}
                    />
                    <div
                        className="absolute bottom-0 right-0 w-2 h-2 z-[9999] cursor-se-resize select-none"
                        onMouseDown={(e) => handleResizeMouseDown(e, 'SouthEast')}
                    />

                    {/* Borders */}
                    <div
                        className="absolute top-0 left-2 right-2 h-1 z-[9998] cursor-n-resize select-none"
                        onMouseDown={(e) => handleResizeMouseDown(e, 'North')}
                    />
                    <div
                        className="absolute bottom-0 left-2 right-2 h-1 z-[9998] cursor-s-resize select-none"
                        onMouseDown={(e) => handleResizeMouseDown(e, 'South')}
                    />
                    <div
                        className="absolute top-2 bottom-2 left-0 w-1 z-[9998] cursor-w-resize select-none"
                        onMouseDown={(e) => handleResizeMouseDown(e, 'West')}
                    />
                    <div
                        className="absolute top-2 bottom-2 right-0 w-1 z-[9998] cursor-e-resize select-none"
                        onMouseDown={(e) => handleResizeMouseDown(e, 'East')}
                    />
                </>
            )}

            {/* Unified App Bar: title bar + tab strip merged */}
            <AppBar
                tabs={appBarTabs}
                activeTabId={activeTabId}
                projectName={projectName}
                onTabClick={handleTabClick}
                onTabClose={handleTabClose}
                onReorder={handleTabReorder}
                onTabMoveToBeginning={handleTabMoveToBeginning}
                onTabMoveToEnd={handleTabMoveToEnd}
                onTabCloseAll={handleTabCloseAll}
                onTabCloseOthers={handleTabCloseOthers}
                tabStripMaxWidth={editorColumnWidth}
                chatPanelWidth={chatPanelWidth}
                chatVisible={!disableChatSurface}
                onOpenProject={handleOpenProject}
                onNewFile={handleRequestNewFile}
            />

            <div
                className="flex-1 flex overflow-hidden relative"
                style={{ padding: shellGap, gap: shellGap }}
            >
                {/* Activity Bar (Vertical) — floating pill */}
                {!disableActivityBar && (
                    <div
                        ref={activityBarRef}
                        className="flex flex-col items-center py-4 gap-6 z-50 shrink-0 relative"
                        style={activityBarStyle}
                    >
                    <button
                        type="button"
                        onClick={() => toggleSidebar('explorer')}
                        title={t('activityBar.explorer')}
                        aria-label={t('activityBar.explorer')}
                        aria-pressed={isSidebarOpen && activeSidebar === 'explorer'}
                        className={`relative appearance-none border-0 p-2 rounded-[calc(var(--panel-radius)*0.45)] cursor-pointer transition-all duration-(--transition-fast) ${isSidebarOpen && activeSidebar === 'explorer'
                            ? 'text-(--fg-primary) bg-(--bg-surface)'
                            : 'text-(--fg-nav) hover:text-(--fg-primary) hover:bg-(--bg-surface)'}
                        `}
                    >
                        {isSidebarOpen && activeSidebar === 'explorer' && (
                            <div className="absolute left-0 top-0 bottom-0 w-[2px] bg-(--accent-ai) rounded-r" />
                        )}
                        <svg aria-hidden="true" className="w-5 h-5" fill="none" viewBox="0 0 24 24" stroke="currentColor">
                            <path strokeLinecap="round" strokeLinejoin="round" strokeWidth={1.5} d="M3 7v10a2 2 0 002 2h14a2 2 0 002-2V9a2 2 0 00-2-2h-6l-2-2H5a2 2 0 00-2 2z" />
                        </svg>
                    </button>
                    <button
                        type="button"
                        onClick={() => toggleSidebar('git')}
                        title={t('activityBar.git')}
                        aria-label={t('activityBar.git')}
                        aria-pressed={isSidebarOpen && activeSidebar === 'git'}
                        className={`relative appearance-none border-0 p-2 rounded-[calc(var(--panel-radius)*0.45)] cursor-pointer transition-all duration-(--transition-fast) ${isSidebarOpen && activeSidebar === 'git'
                            ? 'text-(--fg-primary) bg-(--bg-surface)'
                            : 'text-(--fg-nav) hover:text-(--fg-primary) hover:bg-(--bg-surface)'}
                        `}
                    >
                        {isSidebarOpen && activeSidebar === 'git' && (
                            <div className="absolute left-0 top-0 bottom-0 w-[2px] bg-(--accent-ai) rounded-r" />
                        )}
                        <GitBranch className="w-5 h-5" aria-hidden="true" />
                        {gitStatus?.isRepo && gitChangedCount > 0 && (
                            <span className="absolute -bottom-1 -right-1 min-w-[14px] h-3 px-1 rounded-full bg-(--accent-ai) text-[9px] leading-3 text-(--fg-bright) text-center shadow-sm">
                                {Math.min(gitChangedCount, 99)}
                            </span>
                        )}
                    </button>
                    <button
                        type="button"
                        onClick={() => toggleSidebar('history')}
                        title={t('activityBar.fileHistory')}
                        aria-label={t('activityBar.fileHistory')}
                        aria-pressed={isSidebarOpen && activeSidebar === 'history'}
                        className={`relative appearance-none border-0 p-2 rounded-[calc(var(--panel-radius)*0.45)] cursor-pointer transition-all duration-(--transition-fast) ${isSidebarOpen && activeSidebar === 'history'
                            ? 'text-(--fg-primary) bg-(--bg-surface)'
                            : 'text-(--fg-nav) hover:text-(--fg-primary) hover:bg-(--bg-surface)'}
                        `}
                    >
                        {isSidebarOpen && activeSidebar === 'history' && (
                            <div className="absolute left-0 top-0 bottom-0 w-[2px] bg-(--accent-ai) rounded-r" />
                        )}
                        <Clock className="w-5 h-5" aria-hidden="true" />
                    </button>
                    <button
                        type="button"
                        disabled
                        title={t('activityBar.searchComingSoon')}
                        aria-label={t('activityBar.search')}
                        className="hidden relative appearance-none border-0 bg-transparent p-2 rounded-[calc(var(--panel-radius)*0.45)] text-(--fg-nav) opacity-40 cursor-not-allowed transition-all duration-(--transition-fast)"
                    >
                        <svg aria-hidden="true" className="w-5 h-5" fill="none" viewBox="0 0 24 24" stroke="currentColor">
                            <path strokeLinecap="round" strokeLinejoin="round" strokeWidth={1.5} d="M21 21l-6-6m2-5a7 7 0 11-14 0 7 7 0 0114 0z" />
                        </svg>
                    </button>
                    <button
                        type="button"
                        onMouseDown={(event) => {
                            if (event.button !== 0) return;
                            event.preventDefault();
                            event.stopPropagation();
                            openDefaultSettings();
                        }}
                        onClick={(event) => {
                            event.preventDefault();
                            event.stopPropagation();
                            openDefaultSettings();
                        }}
                        title={t('activityBar.settings')}
                        aria-label={t('activityBar.settings')}
                        className="relative mt-auto appearance-none border-0 bg-transparent p-2 rounded-[calc(var(--panel-radius)*0.45)] text-(--fg-nav) hover:text-(--fg-primary) hover:bg-(--bg-surface) transition-all duration-(--transition-fast) cursor-pointer"
                    >
                        <Settings className="w-5 h-5" aria-hidden="true" />
                    </button>
                    </div>
                )}

                {/* Explorer / Sidebar (Floating overlay — anchored to outer row, above all editor content) */}
                {!disableSidebarOverlay && (
                    <div
                        ref={sidebarRef}
                        className={`
                            absolute top-0 bottom-0 w-80 bg-(--bg-panel) flex flex-col overflow-hidden
                            transition-all duration-(--transition-fast) ease-[cubic-bezier(0.22,1,0.36,1)]
                            ${isSidebarOpen
                                ? 'opacity-100 visible'
                                : 'opacity-0 invisible pointer-events-none'}
                        `}
                        style={sidebarStyle}
                    >
                    {hasOpenedSidebar && activeSidebar === 'explorer' && (
                        <Suspense fallback={<div className="h-full flex items-center justify-center text-(--fg-tertiary)">{t('sidebar.loadingExplorer', 'Loading explorer...')}</div>}>
                            <ExplorerPanel
                                onFileSelect={handleExplorerFileSelect}
                                onOpenPath={openProjectPath}
                                activeFile={tabs.find(t => t.id === activeTabId)?.path || null}
                                workspacePath={workspacePath}
                                isVisible={isSidebarOpen && activeSidebar === 'explorer'}
                                newItemRequest={newFileRequest}
                            />
                        </Suspense>
                    )}
                    {hasOpenedSidebar && activeSidebar === 'git' && (
                        <ErrorBoundary>
                            <Suspense fallback={<div className="h-full flex items-center justify-center text-(--fg-tertiary)">{t('sidebar.loadingGit')}</div>}>
                                <GitPanel
                                    status={gitStatus}
                                    files={gitFiles}
                                    error={gitError}
                                    filesError={gitFilesError}
                                    lastRefreshedAt={gitLastRefreshedAt}
                                    workspacePath={workspacePath}
                                    onRefresh={refreshGitStatus}
                                    onStageFile={stageGitFile}
                                    onUnstageFile={unstageGitFile}
                                    onStageAll={stageAllGit}
                                    onUnstageAll={unstageAllGit}
                                    onCommit={commitGit}
                                    onPush={pushGit}
                                    onDiff={diffGit}
                                    onGenerateCommitMessage={async () => {
                                        const { models, selectedModelId: currentModelId } = chatStore.getState();
                                        const hasValidModel = models.some(
                                            (m) => m.id === currentModelId || m.api_id === currentModelId
                                        );
                                        if (!hasValidModel) {
                                            throw new Error(t('errors.noModelSelected'));
                                        }
                                        return generateGitCommitMessage(currentModelId);
                                    }}
                                    onCommitPreflight={commitPreflightGit}
                                />
                            </Suspense>
                        </ErrorBoundary>
                    )}
                    {hasOpenedSidebar && activeSidebar === 'history' && (
                        <Suspense fallback={<div className="h-full flex items-center justify-center text-(--fg-tertiary)">{t('sidebar.loadingHistory')}</div>}>
                            <FileHistoryPanel activeFile={tabs.find(t => t.id === activeTabId)?.path || null} />
                        </Suspense>
                    )}
                    </div>
                )}

                {/* Content Area */}
                <div className="flex-1 flex min-w-0 overflow-hidden" style={{ gap: shellGap }}>

                    {/* Editor & Terminal — floating card */}
                    <div
                        ref={editorColumnRef}
                        className="flex-1 flex flex-col min-w-0 relative overflow-hidden"
                        style={editorChromeStyle}
                    >

                        <div
                            className="flex-1 overflow-hidden relative"
                        >
                            {!disableEditorSurface && activeTab?.type === 'file' && (
                                <div
                                    className="absolute inset-x-0 top-0 z-10"
                                    style={{ bottom: editorViewportBottomInset }}
                                >
                                    <EditorPanel
                                        activeFile={activeTab.path || null}
                                        highlightLines={activeTab.highlightLines || null}
                                        navigationTarget={editorNavigationTarget}
                                        workspaceRoot={workspacePath}
                                        hasRemoteApiKey={bootstrapHasApiKey}
                                        savedContent={activeEditorContentState?.savedContent ?? null}
                                        draftContent={activeEditorContentState?.draftContent ?? null}
                                        isDirty={Boolean(activeEditorContentState?.isDirty)}
                                        isDeletedOnDisk={Boolean(activeEditorContentState?.isDeletedOnDisk)}
                                        uncommittedChange={activeUncommittedChange}
                                        onAcceptFileChange={acceptFileChange}
                                        onRejectFileChange={rejectFileChange}
                                        onContentStateChange={handleActiveTabContentStateChange}
                                        onRegisterContentSnapshot={handleRegisterContentSnapshot}
                                        onOpenSettings={() => setIsSettingsOpen(true)}
                                        onOpenProject={handleOpenProject}
                                    />
                                </div>
                            )}

                            {!disableEditorSurface && tabs.length === 0 && (
                                <div className="absolute inset-x-0 top-0 z-10" style={{ bottom: editorViewportBottomInset }}>
                                    <EditorPanel
                                        activeFile={null}
                                        workspaceRoot={workspacePath}
                                        hasRemoteApiKey={bootstrapHasApiKey}
                                        onOpenSettings={() => setIsSettingsOpen(true)}
                                        onOpenProject={handleOpenProject}
                                    />
                                </div>
                            )}

                            {!disableEditorSurface && activeTab?.type === 'ephemeral' && (
                                <div
                                    key={activeTab.id}
                                    className="absolute inset-x-0 top-0 z-10"
                                    style={{ bottom: editorViewportBottomInset }}
                                >
                                    <Suspense fallback={<div className="h-full w-full bg-(--bg-editor)" />}>
                                        <DocumentViewer
                                            documentId={activeTab.id}
                                            title={activeTab.title}
                                            content={activeTab.content || ''}
                                            isEphemeral={true}
                                            suggestedName={activeTab.suggestedName}
                                            onClose={() => handleTabClose(activeTab.id)}
                                            onSave={(savedPath) => handleEphemeralSave(activeTab.id, savedPath)}
                                            onImplementPlan={handleImplementPlan}
                                        />
                                    </Suspense>
                                </div>
                            )}

                            {disableEditorSurface && (
                                <div
                                    className="absolute inset-0 flex items-center justify-center text-sm text-(--fg-secondary)"
                                    style={{ bottom: editorViewportBottomInset }}
                                >
                                    Editor surface disabled via `?disableEditor=1`
                                </div>
                            )}
                        </div>

                        {/* Terminal Drawer — floats over the editor from the bottom */}
                        {!disableTerminalSurface && (
                            <div
                                className="absolute bottom-0 left-0 right-0 z-20 flex flex-col overflow-hidden"
                                style={terminalDrawerStyle}
                            >
                                {/* Drag handle strip */}
                                <div
                                    className="relative h-3 shrink-0 group flex items-center resize-y-cursor select-none"
                                    onMouseDown={handleTerminalMouseDown}
                                >
                                    <div
                                        className={`w-full transition-all duration-(--transition-fast) ${isTerminalDragging
                                            ? 'h-[2px] bg-(--accent-ai)'
                                            : 'h-px bg-(--border-subtle) group-hover:h-[2px] group-hover:bg-(--accent-ai)'
                                        }`}
                                    />
                                </div>
                                <div className="flex-1 min-h-0 overflow-hidden">
                                    <TerminalPane
                                        ref={terminalPaneRef}
                                        workspaceRoot={workspacePath}
                                        onStateChange={setTerminalState}
                                    />
                                </div>
                            </div>
                        )}
                    </div>

                    {/* Chat Panel Resizer */}
                    {!disableChatSurface && !disableChatChrome && (
                        <div
                            className="relative w-0 z-40 shrink-0 select-none pointer-events-none"
                            style={{
                                marginLeft: 'calc(var(--panel-gap) / -2)',
                                marginRight: 'calc(var(--panel-gap) / -2)',
                            }}
                        >
                            <div
                                className={`absolute inset-y-0 left-1/2 -translate-x-1/2 flex items-center justify-center pointer-events-auto resize-x-cursor transition-colors duration-(--transition-fast) ${isChatDragging
                                    ? 'bg-(--accent-ai)/10'
                                    : 'bg-transparent hover:bg-(--accent-ai)/10'
                                    }`}
                                style={{ width: 'var(--panel-gap)' }}
                                onMouseDown={handleChatMouseDown}
                            >
                                <div className={`h-full w-px ${isChatDragging ? 'bg-(--accent-ai)' : 'bg-transparent hover:bg-(--accent-ai)'}`} />
                            </div>
                        </div>
                    )}

                    {/* AI Chat — floating card */}
                    {!disableChatSurface && (
                        <div
                            style={chatChromeStyle}
                            className="min-w-[280px] max-w-[800px] flex flex-col z-30 overflow-hidden"
                        >
                            <Suspense fallback={<div className="flex-1 bg-(--bg-panel) h-full w-full" />}>
                                <ChatPanelV3
                                    sendMessage={chat.sendMessage}
                                    stopGeneration={handleStopGeneration}
                                    setSelectedModelId={chat.setSelectedModelId}
                                    setChatMode={chat.setChatMode}
                                    approveToolDecision={chat.approveToolDecision}
                                    respondToApprovalRequest={chat.respondToApprovalRequest}
                                    approveSingleCommand={chat.approveSingleCommand}
                                    skipSingleCommand={chat.skipSingleCommand}
                                    projectId={projectId || "default-project"}
                                    onLoadConversation={chat.loadConversation}
                                    onPrependConversation={handlePrependConversation}
                                    researchProgress={researchProgress}
                                    onNewConversation={chat.newConversation}
                                    onUndoTool={chat.undoTool}
                                    onOpenFile={handleOpenChatFile}
                                    workspaceRoot={workspacePath}
                                    uncommittedChanges={uncommittedChanges}
                                    onAcceptAllChanges={acceptAllChanges}
                                    onRejectAllChanges={rejectAllChanges}
                                    deleteQueuedRequest={chat.deleteQueuedRequest}
                                    editLastUserMessage={chat.editLastUserMessage}
                                    onImplementPlan={handleImplementPlan}
                                />
                            </Suspense>
                        </div>
                    )}

                </div>
            </div>

            {/* Status Bar */}
            <StatusBar
                style={statusBarStyle}
                gitBranch={gitStatus?.branch}
                gitDirty={gitStatus?.dirty}
                indexHealth={indexHealth}
                autoApproveRunCommands={autoApproveRunCommands}
                onOpenConfigurationSettings={openConfigurationSettings}
                disableEditorSurface={disableEditorSurface}
                disableTerminalSurface={disableTerminalSurface}
                disableChatSurface={disableChatSurface}
                isClosing={isClosing}
                activeFilePath={activeFilePath}
            />

            {/* Dev Tools */}
            {ProtocolExplorer && (
                <Suspense fallback={null}>
                    <ProtocolExplorer />
                </Suspense>
            )}

            <ShutdownDialogs
                shutdownPrompt={shutdownPrompt}
                shutdownSaveError={shutdownSaveError}
                onPromptDecision={handleShutdownPromptDecision}
                onSaveErrorAck={handleShutdownSaveErrorAck}
            />

            {/* Settings Modal */}
            {isSettingsOpen && (
                <SettingsModalLazy
                    isOpen={isSettingsOpen}
                    onClose={() => setIsSettingsOpen(false)}
                    initialSection={initialSettingsSection}
                    workspacePath={workspacePath}
                    onRefreshModels={refreshModels}
                />
            )}

            {/* First-time Storage Setup Modal (RFC-002) */}
            {workspacePath && showStorageSetup && (
                <Suspense fallback={null}>
                    <StorageSetupModal
                        isOpen={showStorageSetup}
                        workspacePath={workspacePath}
                        onComplete={() => setShowStorageSetup(false)}
                    />
                </Suspense>
            )}
        </div>
    );
};

const MinimalShellLayout: React.FC = () => {
    return (
        <div className="h-screen w-screen bg-(--bg-app) overflow-hidden flex flex-col font-sans text-(--fg-primary)">
            <AppBar tabs={[]} activeTabId={null} projectName="Debug Shell" />
            <div className="flex-1 flex items-center justify-center text-sm text-(--fg-secondary)">
                Minimal layout mode enabled
            </div>
            <div
                className="text-(--fg-tertiary) flex items-center px-3 text-[10px] font-mono justify-between select-none z-40"
                style={{
                    height: '24px',
                    backgroundColor: 'var(--bg-panel)',
                    margin: '0 var(--panel-gap) var(--panel-gap)',
                    borderRadius: 'var(--panel-radius)',
                    border: '1px solid var(--border-default)',
                    boxShadow: 'var(--panel-shadow)',
                }}
            >
                <div className="flex items-center gap-1.5">
                    <span>minimal-shell</span>
                </div>
                <div className="flex items-center gap-4 opacity-70">
                    <span>debug</span>
                </div>
            </div>
        </div>
    );
};

export const AppLayout: React.FC = () => {
    const minimalLayout = readDebugFlag('minimalLayout');

    return (
        <EditorProvider>
            {minimalLayout ? <MinimalShellLayout /> : <AppLayoutInner />}
        </EditorProvider>
    );
};
