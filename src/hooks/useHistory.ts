import { useState, useCallback, useEffect, useRef } from 'react';
import { invoke } from '@tauri-apps/api/core';
import { BladeDispatcher } from '../services/blade';
import { subscribeBladeNestedEventType, waitForBladeEvent } from '../services/bladeEvents';
import type { ConversationSummary, HistoryMessage } from '../types/blade';
import type { ChatMessage } from '../types/chat';
import { ensureMessagesHaveBlocks } from '../utils/messageBlocks';
import { formatUnknownBackendError } from '../utils/backendErrors';

interface ActiveConversationMetadata {
    id: string;
    message_count: number;
}

async function isLocalStorageMode(): Promise<boolean> {
    try {
        const isLocalActive = await invoke<boolean>('is_local_model_active').catch(() => false);
        if (isLocalActive) {
            return true;
        }
        const workspacePath = await invoke<string | null>('get_current_workspace').catch(() => null);
        if (workspacePath) {
            const settings = await invoke<any>('load_project_settings', { projectPath: workspacePath });
            if (settings?.storage?.mode === 'local') {
                return true;
            }
        }
    } catch (e) {
        console.warn('[useHistory] Failed to load settings, defaulting to server mode', e);
    }
    return false;
}

function mapHistoryRole(role: string): ChatMessage['role'] {
    if (role === 'User' || role === 'user') return 'User';
    if (role === 'Assistant' || role === 'assistant') return 'Assistant';
    if (role === 'Tool' || role === 'tool') return 'Tool';
    return 'System';
}

function mapHistoryMessage(msg: HistoryMessage | any): ChatMessage {
    const commandExecutions = (msg.commandExecutions || msg.command_executions)?.map((execution: any) => ({
        id: execution.id,
        command: execution.command,
        cwd: execution.cwd,
        output: execution.output,
        exitCode: execution.exitCode ?? execution.exit_code ?? 0,
        duration: execution.duration,
        timestamp: execution.timestamp,
    }));

    return {
        id: msg.id ?? crypto.randomUUID(),
        role: mapHistoryRole(msg.role),
        content: msg.content,
        images: msg.images,
        resources: msg.resources,
        mentions: msg.mentions,
        reasoning: msg.reasoning,
        tool_call_id: msg.tool_call_id,
        tool_calls: msg.tool_calls,
        progress: msg.progress,
        content_before_tools: msg.content_before_tools,
        content_after_tools: msg.content_after_tools,
        blocks: Array.isArray(msg.blocks) ? msg.blocks : undefined,
        agent_activity: msg.agent_activity,
        commandExecutions,
    };
}

interface LocalConversationPage {
    messages: unknown[];
    offset: number;
    total: number;
}

interface LocalPageCursor {
    conversationId: string;
    offset: number;
    total: number;
}

const LOCAL_HISTORY_PAGE_SIZE = 100;

export function useHistory() {
    const [conversations, setConversations] = useState<ConversationSummary[]>([]);
    const [loading, setLoading] = useState(false);
    const [error, setError] = useState<string | null>(null);
    const [localPageCursor, setLocalPageCursor] = useState<LocalPageCursor | null>(null);
    const [loadingOlderMessages, setLoadingOlderMessages] = useState(false);
    const paginationEpochRef = useRef(0);

    // Listen for History Events from backend
    useEffect(() => {
        if (typeof window === 'undefined' || !('__TAURI_INTERNALS__' in window)) {
            console.warn('[useHistory] Not in Tauri environment, skipping listener setup');
            return;
        }

        console.debug('[useHistory] Setting up blade-event listener');
        const unsubscribeConversationList = subscribeBladeNestedEventType(
            'History',
            'ConversationList',
            (payload) => {
                console.debug('[useHistory] ConversationList received with', payload.conversations.length, 'conversations');
                if (payload.conversations.length > 0) {
                    const sample = payload.conversations[0];
                    void invoke('log_frontend', {
                        message: `[useHistory] Sample conversation: id=${sample.id}, created_at=${sample.created_at}, last_active_at=${sample.last_active_at}`
                    });
                }
                setConversations(payload.conversations);
                setLoading(false);
            }
        );
        const unsubscribeConversationLoaded = subscribeBladeNestedEventType(
            'History',
            'ConversationLoaded',
            () => {
                setLoading(false);
            },
        );
        console.debug('[useHistory] blade-event listener set up successfully');

        return () => {
            console.debug('[useHistory] Cleaning up blade-event listener');
            unsubscribeConversationList();
            unsubscribeConversationLoaded();
        };
    }, []);

    const fetchConversations = useCallback(async (projectId: string) => {
        try {
            console.debug('[useHistory] fetchConversations called with projectId:', projectId);
            setLoading(true);
            setError(null);

            const useLocal = await isLocalStorageMode();

            if (useLocal) {
                console.debug('[useHistory] Loading conversations from LOCAL storage');
                const localConversations = await invoke<any[]>('list_conversations');

                // Map Rust metadata to UI Summary format
                const conversations: ConversationSummary[] = localConversations.map(c => ({
                    id: c.id,
                    project_id: projectId,
                    title: c.title,
                    created_at: c.created_at,
                    last_active_at: c.updated_at, // Map updated_at to last_active_at
                    message_count: c.message_count,
                    preview: '', // Local metadata might not have preview yet
                }));

                setConversations(conversations);
                setLoading(false);
            } else {
                // SERVER mode
                // Dispatch ListConversations Intent via BCP
                console.debug('[useHistory] Dispatching ListConversations intent (SERVER)...');
                await BladeDispatcher.history({
                    type: 'ListConversations',
                    payload: { project_id: projectId }
                });
                console.debug('[useHistory] ListConversations intent dispatched successfully');
                // Backend will respond with ConversationList Event
            }

        } catch (e) {
            console.error('[useHistory] Failed to fetch conversation history:', e);
            setError(formatUnknownBackendError(e));
            setLoading(false);
        }
    }, []);

    const resetPagination = useCallback(() => {
        paginationEpochRef.current += 1;
        setLocalPageCursor(null);
        setLoadingOlderMessages(false);
    }, []);

    const initializePagination = useCallback(async (loadedCount = LOCAL_HISTORY_PAGE_SIZE) => {
        const epoch = ++paginationEpochRef.current;
        if (typeof window === 'undefined' || !('__TAURI_INTERNALS__' in window)) {
            setLocalPageCursor(null);
            return;
        }
        try {
            const useLocal = await isLocalStorageMode();
            if (epoch !== paginationEpochRef.current) return;
            if (!useLocal) {
                setLocalPageCursor(null);
                return;
            }
            const meta = await invoke<ActiveConversationMetadata>('get_conversation_metadata');
            if (epoch !== paginationEpochRef.current) return;
            const total = meta?.message_count ?? 0;
            const tailWindow = Math.max(1, Math.min(loadedCount, LOCAL_HISTORY_PAGE_SIZE));
            const offset = Math.max(0, total - tailWindow);
            if (meta?.id && offset > 0) {
                setLocalPageCursor({
                    conversationId: meta.id,
                    offset,
                    total,
                });
            } else {
                setLocalPageCursor(null);
            }
        } catch {
            if (epoch === paginationEpochRef.current) {
                setLocalPageCursor(null);
            }
        }
    }, []);

    const loadConversation = useCallback(async (sessionId: string): Promise<ChatMessage[]> => {
        const epoch = ++paginationEpochRef.current;
        const useLocal = await isLocalStorageMode();

        setLoading(true);
        setError(null);
        try {
            if (useLocal) {
                const page = await invoke<LocalConversationPage>('load_conversation', { id: sessionId });
                if (epoch === paginationEpochRef.current) {
                    setLocalPageCursor({
                        conversationId: sessionId,
                        offset: page.offset,
                        total: page.total,
                    });
                }
                return ensureMessagesHaveBlocks(page.messages.map(mapHistoryMessage));
            }

            if (epoch === paginationEpochRef.current) {
                setLocalPageCursor(null);
            }
            const event = await waitForBladeEvent((envelope) => (
                envelope.event.type === 'History'
                && envelope.event.payload.type === 'ConversationLoaded'
                && envelope.event.payload.payload.session_id === sessionId
            ), 15000, () => BladeDispatcher.history({
                type: 'LoadConversation',
                payload: { session_id: sessionId },
            }));

            const historyEvent = event.event.payload as {
                type: 'ConversationLoaded';
                payload: { session_id: string; messages: HistoryMessage[] };
            };
            const messages = historyEvent.payload.messages.map((msg) => ({
                ...mapHistoryMessage(msg),
                tool_calls: Array.isArray(msg.tool_calls)
                    ? msg.tool_calls.map((tc) => ({ ...(tc as Record<string, unknown>), status: 'complete' as const })) as ChatMessage['tool_calls']
                    : undefined,
            }));
            return ensureMessagesHaveBlocks(messages);
        } catch (e) {
            console.error('[useHistory] Failed to load conversation:', e);
            setError(formatUnknownBackendError(e));
            throw e;
        } finally {
            setLoading(false);
        }
    }, []);

    const loadOlderMessages = useCallback(async (): Promise<ChatMessage[]> => {
        if (!localPageCursor || localPageCursor.offset === 0 || loadingOlderMessages) {
            return [];
        }

        const epoch = paginationEpochRef.current;
        const cursor = localPageCursor;
        setLoadingOlderMessages(true);
        try {
            const page = await invoke<LocalConversationPage>('load_conversation_page', {
                id: cursor.conversationId,
                before: cursor.offset,
                limit: LOCAL_HISTORY_PAGE_SIZE,
            });
            if (epoch !== paginationEpochRef.current) {
                return [];
            }
            setLocalPageCursor((current) => current
                && current.conversationId === cursor.conversationId
                ? { ...current, offset: page.offset, total: page.total }
                : current);
            return ensureMessagesHaveBlocks(page.messages.map(mapHistoryMessage));
        } catch (e) {
            if (epoch === paginationEpochRef.current) {
                console.error('[useHistory] Failed to load older messages:', e);
                setError(formatUnknownBackendError(e));
            }
            throw e;
        } finally {
            if (epoch === paginationEpochRef.current) {
                setLoadingOlderMessages(false);
            }
        }
    }, [loadingOlderMessages, localPageCursor]);

    return {
        conversations,
        loading,
        error,
        fetchConversations,
        loadConversation,
        loadOlderMessages,
        resetPagination,
        initializePagination,
        hasOlderMessages: (localPageCursor?.offset ?? 0) > 0,
        loadingOlderMessages,
    };
}
