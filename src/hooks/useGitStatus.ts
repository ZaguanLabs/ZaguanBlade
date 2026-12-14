import { useCallback, useEffect, useRef, useState } from 'react';
import { invoke } from '@tauri-apps/api/core';
import { listenSafe } from '../services/tauriEvents';
import { formatUnknownBackendError } from '../utils/backendErrors';
import type { UncommittedChange } from '../types/uncommitted';
import { createUncommittedChangesUpdatedEvent } from '../utils/uncommittedChangeNotifications';

export interface GitStatusSummary {
    isRepo: boolean;
    changedCount: number;
    stagedCount: number;
    unstagedCount: number;
    untrackedCount: number;
    branch: string | null;
    ahead: number;
    behind: number;
    hasUpstream: boolean;
    hasRemote: boolean;
    canPush: boolean;
    dirty: boolean;
}

export interface GitFileStatus {
    path: string;
    displayPath?: string | null;
    staged: boolean;
    unstaged: boolean;
    untracked: boolean;
    conflicted: boolean;
    statusCode: string;
}

export interface CommitPreflightResult {
    canCommit: boolean;
    isRepo: boolean;
    branch: string | null;
    isDetached: boolean;
    hasUpstream: boolean;
    hasConflicts: boolean;
    stagedCount: number;
    errorMessage: string | null;
    errorKey?: string | null;
}

const DEFAULT_DEBOUNCE_MS = 700;

interface UseGitStatusOptions {
    includeFiles?: boolean;
    workspacePath?: string | null;
}

export const useGitStatus = ({ includeFiles = false, workspacePath = null }: UseGitStatusOptions = {}) => {
    const [status, setStatus] = useState<GitStatusSummary | null>(null);
    const [files, setFiles] = useState<GitFileStatus[]>([]);
    const [error, setError] = useState<string | null>(null);
    const [filesError, setFilesError] = useState<string | null>(null);
    const [lastRefreshedAt, setLastRefreshedAt] = useState<number | null>(null);
    const debounceRef = useRef<number | null>(null);
    const refreshInFlightRef = useRef(false);
    const refreshFilesInFlightRef = useRef(false);
    const workspaceEpochRef = useRef(0);

    const refreshSummary = useCallback(async () => {
        if (typeof window === 'undefined' || !('__TAURI_INTERNALS__' in window)) return;
        if (refreshInFlightRef.current) return;
        const epoch = workspaceEpochRef.current;
        refreshInFlightRef.current = true;

        try {
            const summary = await invoke<GitStatusSummary>('git_status_summary');
            if (epoch !== workspaceEpochRef.current) return;
            setStatus(summary);
            setError(null);
        } catch (err) {
            if (epoch !== workspaceEpochRef.current) return;
            setError(formatUnknownBackendError(err));
        } finally {
            refreshInFlightRef.current = false;
            if (epoch === workspaceEpochRef.current) {
                setLastRefreshedAt(Date.now());
            }
        }
    }, []);

    const refreshFiles = useCallback(async () => {
        if (typeof window === 'undefined' || !('__TAURI_INTERNALS__' in window)) return;
        if (refreshFilesInFlightRef.current) return;
        const epoch = workspaceEpochRef.current;
        refreshFilesInFlightRef.current = true;

        try {
            const nextFiles = await invoke<GitFileStatus[]>('git_status_files');
            if (epoch !== workspaceEpochRef.current) return;
            setFiles(nextFiles);
            setFilesError(null);
        } catch (err) {
            if (epoch !== workspaceEpochRef.current) return;
            setFilesError(formatUnknownBackendError(err));
        } finally {
            refreshFilesInFlightRef.current = false;
            if (epoch === workspaceEpochRef.current) {
                setLastRefreshedAt(Date.now());
            }
        }
    }, []);

    const refresh = useCallback(async () => {
        await refreshSummary();

        if (includeFiles) {
            await refreshFiles();
        }
    }, [includeFiles, refreshFiles, refreshSummary]);

    const scheduleRefresh = useCallback(() => {
        if (debounceRef.current) {
            window.clearTimeout(debounceRef.current);
        }
        debounceRef.current = window.setTimeout(() => {
            if (includeFiles) {
                void refresh();
                return;
            }

            void refreshSummary();
        }, DEFAULT_DEBOUNCE_MS);
    }, [includeFiles, refresh, refreshSummary]);

    const stageFile = useCallback(async (path: string) => {
        await invoke('git_stage_file', { path });
        await refresh();
    }, [refresh]);

    const unstageFile = useCallback(async (path: string) => {
        await invoke('git_unstage_file', { path });
        await refresh();
    }, [refresh]);

    const stageAll = useCallback(async () => {
        await invoke('git_stage_all');
        await refresh();
    }, [refresh]);

    const unstageAll = useCallback(async () => {
        await invoke('git_unstage_all');
        await refresh();
    }, [refresh]);

    const commit = useCallback(async (message: string) => {
        await invoke('git_commit', { message });
        await refresh();
    }, [refresh]);

    const push = useCallback(async () => {
        await invoke('git_push');
        // Align with push intent: only accept pending AI edits after git_push succeeds.
        const removed = await invoke<UncommittedChange[]>('accept_all_changes');
        window.dispatchEvent(createUncommittedChangesUpdatedEvent(
            'git-push',
            removed.map(change => change.file_path),
            'accepted',
        ));
        await refresh();
    }, [refresh]);

    const diff = useCallback(async (path: string, staged: boolean) => {
        return invoke<string>('git_diff', { path, staged });
    }, []);

    const generateCommitMessage = useCallback(async (modelId?: string) => {
        if (modelId) {
            return await invoke<string>('git_generate_commit_message_ai', { modelId });
        }
        return invoke<string>('git_generate_commit_message');
    }, []);

    const commitPreflight = useCallback(async () => {
        return invoke<CommitPreflightResult>('git_commit_preflight');
    }, []);

    useEffect(() => {
        workspaceEpochRef.current += 1;
        refreshInFlightRef.current = false;
        refreshFilesInFlightRef.current = false;
        setStatus(null);
        setFiles([]);
        setError(null);
        setFilesError(null);
    }, [workspacePath]);

    useEffect(() => {
        void refreshSummary();

        if (includeFiles) {
            void refreshFiles();
        }

        const unlisten = listenSafe('file-changes-detected', () => {
            scheduleRefresh();
        });

        const onVisibilityChange = () => {
            if (document.visibilityState === 'visible') {
                scheduleRefresh();
            }
        };

        const onFocus = () => {
            scheduleRefresh();
        };

        document.addEventListener('visibilitychange', onVisibilityChange);
        window.addEventListener('focus', onFocus);

        return () => {
            unlisten();
            document.removeEventListener('visibilitychange', onVisibilityChange);
            window.removeEventListener('focus', onFocus);
            if (debounceRef.current) {
                window.clearTimeout(debounceRef.current);
                debounceRef.current = null;
            }
        };
    }, [includeFiles, refreshFiles, refreshSummary, scheduleRefresh, workspacePath]);

    return {
        status,
        files,
        error,
        filesError,
        lastRefreshedAt,
        refresh,
        scheduleRefresh,
        stageFile,
        unstageFile,
        stageAll,
        unstageAll,
        commit,
        push,
        diff,
        generateCommitMessage,
        commitPreflight,
    };
};
