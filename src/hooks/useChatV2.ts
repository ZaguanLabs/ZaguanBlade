import { useCallback, useEffect, useMemo, useRef } from 'react';
import { invoke } from '@tauri-apps/api/core';
import { BladeDispatcher } from '../services/blade';
import { subscribeBladeEventType, waitForBladeEvent } from '../services/bladeEvents';
import { listenSafe } from '../services/tauriEvents';
import { EditorFacade, isBackendAuthoritative } from '../services/editorFacade';
import { ensureProblemCaptureStarted, getActiveDiagnostics } from '../services/problemStore';
import { useEditorActions } from '../contexts/EditorContext';
import { useOptionalStartupBootstrap } from '../contexts/StartupBootstrapContext';
import { formatUnknownBackendError, isBladeError } from '../utils/backendErrors';
import { MessageBuffer } from '../utils/eventBuffer';
import { ensureMessagesHaveBlocks, insertAssistantMessageAfterLastUser, upsertSplitTextBlocks } from '../utils/messageBlocks';
import {
    type PendingDeltaItem,
    queueMessageDelta,
    appendReasoningDeltaToBlocks,
    appendTextDeltaToBlocks,
    findLastBlockIdOfType,
    insertCommandExecutionChronologically,
    insertToolCallChronologically,
} from '../chat/protocol/messageBlocksOrder';
import { chatStore } from '../chat/store/chatStore';
import {
    EventNames,
    type ApprovalRequestPayload,
    type ChatDonePayload,
    type ChatErrorPayload,
    type ContextLengthExceededPayload,
    type MessageTooLargePayload,
    type RequestConfirmationPayload,
    type StructuredAction,
    type ToolExecutionCompletedPayload,
    type TodoItem,
} from '../types/events';
import type { ChatMention } from '../types/blade';
import type {
    ChatImage,
    ChatMessage,
    ChatMode,
    ChatResource,
    CommandExecution,
    ComposerMention,
    HookApprovalRequest,
    ImageAttachment,
    MessageBlock,
    ModelInfo,
    QueuedRequest,
    ResourceAttachment,
    StreamingState,
    ToolActivityState,
    ToolCall,
} from '../types/chat';
import { buildContextLengthSystemMessage, buildMessageTooLargeSystemMessage, formatChatErrorPayload } from '../utils/localizedEvents';
import { getStreamRenderIntervalMs } from '../utils/streamRendering';
import i18n from '../i18n';

const TOOL_ACTIVITY_DISPATCH_INTERVAL_MS = 120;
const MESSAGE_COMPLETION_GRACE_MS = 1200;

interface UseChatV2Options {
    autoApproveRunCommands?: boolean;
    /** Current workspace root path; changing workspaces resets and rehydrates chat state. */
    workspacePath?: string | null;
    /**
     * Returns the active file's editor-buffer content when it has unsaved
     * changes, or null when clean/unavailable. Sent with each chat turn so the
     * backend can hash the active file from the same buffer warmup used
     * (buffer-over-disk), letting zcoderd trust the warmed snapshot without a
     * redundant read.
     */
    getActiveBufferContent?: () => string | null;
}

export interface ChatRuntimeActions {
    sendMessage: (
        text: string,
        attachments?: ImageAttachment[],
        mentions?: ComposerMention[],
        mode?: ChatMode,
        resources?: ResourceAttachment[],
    ) => void;
    stopGeneration: () => Promise<void>;
    refreshModels: () => Promise<ModelInfo[]>;
    setSelectedModelId: (modelId: string) => Promise<void>;
    setChatMode: (mode: ChatMode) => void;
    approveTool: (approved: boolean) => Promise<void>;
    approveToolDecision: (decision: string) => Promise<void>;
    respondToApprovalRequest: (approved: boolean) => Promise<void>;
    approveSingleCommand: (callId: string) => Promise<void>;
    skipSingleCommand: (callId: string) => Promise<void>;
    newConversation: () => Promise<void>;
    undoTool: (toolCallId: string) => Promise<void>;
    setConversation: (messages: ChatMessage[] | ((current: ChatMessage[]) => ChatMessage[])) => void;
    loadConversation: (messages: ChatMessage[]) => void;
    setActiveTodos: (value: TodoItem[] | ((current: TodoItem[]) => TodoItem[])) => void;
    deleteQueuedRequest: (index: number) => void;
    editLastUserMessage: () => Promise<QueuedRequest | null>;
}

interface PendingToolCompletion {
    status: 'complete' | 'error' | 'skipped';
    skipped: boolean;
    toolName: string;
}

function toImageAttachment(image: ChatImage): ImageAttachment | null {
    const candidate = image as Partial<ImageAttachment>;
    if (
        typeof candidate.id === 'string'
        && typeof candidate.dataUrl === 'string'
        && typeof candidate.thumbnailUrl === 'string'
    ) {
        return candidate as ImageAttachment;
    }
    if (!image.data || !image.mime_type) {
        return null;
    }
    const dataUrl = candidate.dataUrl || `data:${image.mime_type};base64,${image.data}`;
    return {
        id: candidate.id || crypto.randomUUID(),
        data: image.data,
        mime_type: image.mime_type,
        dataUrl,
        thumbnailUrl: candidate.thumbnailUrl || dataUrl,
        name: image.name,
        size: image.size,
    };
}

function toImageAttachments(images?: ChatImage[]): ImageAttachment[] | undefined {
    if (!images || images.length === 0) {
        return undefined;
    }
    const hydrated = images
        .map(toImageAttachment)
        .filter((attachment): attachment is ImageAttachment => attachment !== null);
    return hydrated.length > 0 ? hydrated : undefined;
}

/** Transcript provenance only; the text itself travels in the request. */
function toChatResource({ server, name, uri, mime_type, bytes, truncated }: ResourceAttachment): ChatResource {
    return { server, name, uri, mime_type, bytes, truncated };
}

function isWhitespaceOnly(value: string): boolean {
    return value.trim().length === 0;
}

function markStreamingToolActivity(streaming: StreamingState | undefined): StreamingState | undefined {
    if (!streaming) {
        return undefined;
    }

    return {
        ...streaming,
        activeKind: 'tool',
        activeBlockId: undefined,
    };
}

function isRunCommandAction(action: StructuredAction): boolean {
    return action.actionKind === 'command' || action.is_generic_tool === false;
}

function findTextBeforeFirstActivity(blocks: MessageBlock[]): string | undefined {
    const firstActivityIndex = blocks.findIndex((block) => block.type === 'tool_call' || block.type === 'command_execution');
    if (firstActivityIndex === -1) {
        return undefined;
    }

    for (let index = firstActivityIndex - 1; index >= 0; index -= 1) {
        const block = blocks[index];
        if (block.type === 'text') {
            return block.content;
        }
    }

    return undefined;
}

function findTextAfterLastActivity(blocks: MessageBlock[]): string | undefined {
    const lastActivityIndex = blocks.reduce((lastIndex, block, index) => (
        block.type === 'tool_call' || block.type === 'command_execution' ? index : lastIndex
    ), -1);
    if (lastActivityIndex === -1) {
        return undefined;
    }

    for (let index = lastActivityIndex + 1; index < blocks.length; index += 1) {
        const block = blocks[index];
        if (block.type === 'text') {
            return block.content;
        }
    }

    return undefined;
}

function hasInterleavedContentBetweenActivities(blocks: MessageBlock[]): boolean {
    const firstActivityIndex = blocks.findIndex((block) => block.type === 'tool_call' || block.type === 'command_execution');
    if (firstActivityIndex === -1) {
        return false;
    }

    const lastActivityIndex = blocks.reduce((lastIndex, block, index) => (
        block.type === 'tool_call' || block.type === 'command_execution' ? index : lastIndex
    ), -1);
    if (lastActivityIndex <= firstActivityIndex) {
        return false;
    }

    for (let index = firstActivityIndex + 1; index < lastActivityIndex; index += 1) {
        const block = blocks[index];
        if (block.type !== 'tool_call' && block.type !== 'command_execution') {
            return true;
        }
    }

    return false;
}

function hasReasoningContext(message: ChatMessage | undefined, blocks: MessageBlock[]): boolean {
    if (blocks.some((block) => block.type === 'reasoning')) {
        return true;
    }

    if (message?.reasoning && !isWhitespaceOnly(message.reasoning)) {
        return true;
    }

    return (message?.blocks || []).some((block) => block.type === 'reasoning');
}

function inferContentBeforeTools(message: ChatMessage | undefined, blocks: MessageBlock[], fullContent: string): string | undefined {
    if (message?.content_before_tools !== undefined) {
        if (message.content_before_tools.length > 0) {
            return message.content_before_tools;
        }

        const textAfterLastActivity = findTextAfterLastActivity(blocks);
        const hasOnlyActivityOrWhitespaceBlocks = blocks.every((block) => (
            block.type === 'tool_call'
            || block.type === 'command_execution'
            || (block.type === 'text' && isWhitespaceOnly(block.content))
        ));
        const hasInFlightActivity = (message.tool_calls || []).some((toolCall) => (
            toolCall.status === undefined || toolCall.status === 'pending' || toolCall.status === 'executing'
        ));
        const hasPriorReasoningContext = hasReasoningContext(message, blocks);
        if (
            !textAfterLastActivity
            && hasOnlyActivityOrWhitespaceBlocks
            && hasInFlightActivity
            && !hasPriorReasoningContext
            && !isWhitespaceOnly(fullContent)
        ) {
            return fullContent;
        }

        return message.content_before_tools;
    }

    const textBeforeFirstActivity = findTextBeforeFirstActivity(blocks);
    if (textBeforeFirstActivity !== undefined) {
        return textBeforeFirstActivity;
    }

    const firstActivityIndex = blocks.findIndex((block) => block.type === 'tool_call' || block.type === 'command_execution');
    if (firstActivityIndex === -1) {
        return undefined;
    }

    return '';
}

/**
 * Legacy helper retained for backward-compatibility tests. Live streaming now
 * uses strictly chronological append-only block operations in
 * `src/chat/protocol/messageBlocksOrder.ts`.
 */
export function normalizeSplitBlocks(
    message: ChatMessage | undefined,
    blocks: MessageBlock[],
    fullContent: string,
): { blocks: MessageBlock[]; contentBeforeTools?: string; contentAfterTools?: string } {
    const hasActivityBlocks = blocks.some((block) => block.type === 'tool_call' || block.type === 'command_execution');
    const hasExplicitSplit = message?.content_before_tools !== undefined || message?.content_after_tools !== undefined;
    if (!hasActivityBlocks && !hasExplicitSplit) {
        return { blocks };
    }

    if (hasInterleavedContentBetweenActivities(blocks)) {
        return { blocks };
    }

    const contentBeforeTools = inferContentBeforeTools(message, blocks, fullContent) ?? '';
    const textAfterLastActivity = findTextAfterLastActivity(blocks);
    const contentAfterTools = fullContent.startsWith(contentBeforeTools)
        ? fullContent.slice(contentBeforeTools.length)
        : (textAfterLastActivity ?? message?.content_after_tools ?? fullContent);

    return {
        blocks: upsertSplitTextBlocks(blocks, contentBeforeTools, contentAfterTools),
        contentBeforeTools,
        contentAfterTools,
    };
}

function buildSystemAssistantMessage(id: string, content: string): ChatMessage {
    return {
        id,
        role: 'Assistant',
        content,
        blocks: [{ type: 'text', content, id: `${id}-text` }],
    };
}

function createPlanSummaryMessage(todos: TodoItem[]): ChatMessage {
    const id = `plan-summary-${Date.now()}`;
    return {
        id,
        role: 'Assistant',
        content: '',
        blocks: [{ type: 'plan_summary', id }],
        planSummary: {
            todos: [...todos],
            completedAt: Date.now(),
        },
    };
}

function imageSignature(image: ChatImage | undefined, index: number): string {
    if (!image) {
        return `missing:${index}`;
    }

    const dataPreview = typeof image.data === 'string' ? image.data.slice(0, 48) : '';
    return [
        image.mime_type || '',
        image.name || '',
        image.size ?? '',
        dataPreview,
        index,
    ].join('|');
}

function messageImageSignature(message: ChatMessage): string | null {
    if (message.role !== 'User' || !message.images || message.images.length === 0) {
        return null;
    }

    return [
        message.role,
        message.content,
        ...message.images.map((image, index) => imageSignature(image, index)),
    ].join('::');
}

function reconcileMessageImagePreviews(previousMessages: ChatMessage[], nextMessages: ChatMessage[]): ChatMessage[] {
    if (previousMessages.length === 0 || nextMessages.length === 0) {
        return nextMessages;
    }

    const previousById = new Map<string, ChatMessage>();
    const previousByImageSignature = new Map<string, ChatMessage>();

    for (const message of previousMessages) {
        if (message.id) {
            previousById.set(message.id, message);
        }
        const signature = messageImageSignature(message);
        if (signature) {
            previousByImageSignature.set(signature, message);
        }
    }

    let changed = false;
    const reconciled = nextMessages.map((message) => {
        if (message.role !== 'User' || !message.images || message.images.length === 0) {
            return message;
        }

        const previous = (message.id ? previousById.get(message.id) : undefined)
            || previousByImageSignature.get(messageImageSignature(message) || '');
        if (!previous?.images || previous.images.length !== message.images.length) {
            return message;
        }

        let imageChanged = false;
        const nextImages = message.images.map((image, index) => {
            const previousImage = previous.images?.[index] as ImageAttachment | undefined;
            if (!previousImage) {
                return image;
            }

            const nextImage = image as ImageAttachment;
            const mergedImage: ImageAttachment = {
                ...nextImage,
                dataUrl: nextImage.dataUrl || previousImage.dataUrl,
                thumbnailUrl: nextImage.thumbnailUrl || previousImage.thumbnailUrl,
            };

            if (mergedImage.dataUrl !== nextImage.dataUrl || mergedImage.thumbnailUrl !== nextImage.thumbnailUrl) {
                imageChanged = true;
            }

            return mergedImage;
        });

        if (!imageChanged) {
            return message;
        }

        changed = true;
        return {
            ...message,
            images: nextImages,
        };
    });

    return changed ? reconciled : nextMessages;
}

export function useChatV2(options: UseChatV2Options = {}): ChatRuntimeActions {
    const { getEditorSnapshot } = useEditorActions();

    const getEditorSnapshotRef = useRef(getEditorSnapshot);
    const getActiveBufferContentRef = useRef(options.getActiveBufferContent);
    const autoApproveRunCommandsRef = useRef(options.autoApproveRunCommands === true);
    const firstDispatchRef = useRef(true);
    const remoteSettings = useOptionalStartupBootstrap()?.bootstrap?.remote_settings;
    const modelRefreshRef = useRef<symbol | null>(null);
    const dispatchInFlightRef = useRef(false);
    const blockedQueuedRequestRef = useRef<QueuedRequest | null>(null);
    const conversationEpochRef = useRef(0);
    const hydratedWorkspaceRef = useRef<string | null | undefined>(undefined);

    const messageBufferRef = useRef<MessageBuffer | null>(null);
    const pendingDeltasRef = useRef<Map<string, PendingDeltaItem[]>>(new Map());
    const pendingWhitespaceRef = useRef<Map<string, string>>(new Map());
    const pendingCommandExecutionsRef = useRef<Map<string, CommandExecution>>(new Map());
    const pendingToolCompletionsRef = useRef<Map<string, PendingToolCompletion>>(new Map());
    const flushFrameRef = useRef<number | null>(null);
    const flushTimerRef = useRef<number | null>(null);
    const lastMessageFlushAtRef = useRef(0);
    const toolChunkCountsRef = useRef<Map<string, { chunkCount: number; startedAt: number; lastChunkAt: number }>>(new Map());
    const messageCompletionCleanupTimersRef = useRef<Map<string, number>>(new Map());
    const todoSummaryTimerRef = useRef<number | null>(null);
    const pendingTimeoutsRef = useRef(new Set<number>());
    const ignoredChatEventIdsRef = useRef<Set<string>>(new Set());
    const lastToolActivityDispatchAtRef = useRef(0);
    const tryDrainQueueRef = useRef<() => void>(() => undefined);
    const markToolCallsExecutingLocallyRef = useRef<(toolCallIds: string[]) => void>(() => undefined);

    useEffect(() => {
        getEditorSnapshotRef.current = getEditorSnapshot;
    }, [getEditorSnapshot]);

    useEffect(() => {
        getActiveBufferContentRef.current = options.getActiveBufferContent;
    }, [options.getActiveBufferContent]);

    useEffect(() => {
        autoApproveRunCommandsRef.current = options.autoApproveRunCommands === true;
    }, [options.autoApproveRunCommands]);

    const toChatMentions = useCallback((mentions?: ComposerMention[]): ChatMention[] | undefined => {
        if (!mentions || mentions.length === 0) {
            return undefined;
        }
        return mentions.map((mention) => ({
            kind: mention.kind,
            path: mention.path,
            is_dir: mention.is_dir,
        }));
    }, []);

    const replaceMessagesPreservingImagePreviews = useCallback((incomingMessages: ChatMessage[]) => {
        chatStore.setMessages(
            reconcileMessageImagePreviews(chatStore.getState().messages, incomingMessages),
        );
    }, []);

    const cancelTodoSummaryTimer = useCallback(() => {
        if (todoSummaryTimerRef.current !== null) {
            window.clearTimeout(todoSummaryTimerRef.current);
            todoSummaryTimerRef.current = null;
        }
    }, []);

    const scheduleTimeout = useCallback((callback: () => void, delay: number) => {
        const epoch = conversationEpochRef.current;
        const timerId = window.setTimeout(() => {
            pendingTimeoutsRef.current.delete(timerId);
            if (epoch !== conversationEpochRef.current) {
                return;
            }
            callback();
        }, delay);
        pendingTimeoutsRef.current.add(timerId);
    }, []);

    const clearPendingTimers = useCallback(() => {
        pendingTimeoutsRef.current.forEach((timerId) => window.clearTimeout(timerId));
        pendingTimeoutsRef.current.clear();
        if (messageCompletionCleanupTimersRef.current.size > 0) {
            messageCompletionCleanupTimersRef.current.forEach((timerId) => window.clearTimeout(timerId));
            messageCompletionCleanupTimersRef.current.clear();
        }
        cancelTodoSummaryTimer();
    }, [cancelTodoSummaryTimer]);

    const cancelMessageCompletionCleanup = useCallback((id: string) => {
        const timerId = messageCompletionCleanupTimersRef.current.get(id);
        if (timerId === undefined) {
            return;
        }
        window.clearTimeout(timerId);
        messageCompletionCleanupTimersRef.current.delete(id);
    }, []);

    const scheduleMessageCompletionCleanup = useCallback((id: string) => {
        cancelMessageCompletionCleanup(id);
        const epoch = conversationEpochRef.current;
        const activityAtCompletion = chatStore.getState().toolActivity;
        const timerId = window.setTimeout(() => {
            messageCompletionCleanupTimersRef.current.delete(id);
            if (epoch !== conversationEpochRef.current) {
                return;
            }
            messageBufferRef.current?.clear(id);
            pendingWhitespaceRef.current.delete(id);
            // A queued turn can already be streaming a different tool.
            if (activityAtCompletion && chatStore.getState().toolActivity === activityAtCompletion) {
                lastToolActivityDispatchAtRef.current = Date.now();
                chatStore.setToolActivity(null);
            }
            chatStore.updateMessageById(id, (message) => (
                message.streaming ? { ...message, streaming: undefined } : message
            ));
        }, MESSAGE_COMPLETION_GRACE_MS);
        messageCompletionCleanupTimersRef.current.set(id, timerId);
    }, [cancelMessageCompletionCleanup]);

    const setToolActivity = useCallback((activity: ToolActivityState | null) => {
        const previous = chatStore.getState().toolActivity;
        if (!activity) {
            lastToolActivityDispatchAtRef.current = Date.now();
            chatStore.setToolActivity(null);
            return;
        }

        const now = Date.now();
        const previousKey = previous
            ? `${previous.toolCallId || `${previous.toolName}:${previous.filePath}`}:${previous.action}`
            : '';
        const nextKey = `${activity.toolCallId || `${activity.toolName}:${activity.filePath}`}:${activity.action}`;
        const shouldDispatch = !previous
            || previousKey !== nextKey
            || activity.action !== 'streaming'
            || activity.chunkCount <= 1
            || (now - lastToolActivityDispatchAtRef.current) >= TOOL_ACTIVITY_DISPATCH_INTERVAL_MS;

        if (!shouldDispatch) {
            return;
        }

        lastToolActivityDispatchAtRef.current = now;
        chatStore.setToolActivity(activity);
    }, []);

    const applyPendingDeltasForMessage = useCallback((id: string, items: PendingDeltaItem[]) => {
        if (items.length === 0) {
            return;
        }

        const existing = chatStore.getMessageById(id);
        let pendingWs = pendingWhitespaceRef.current.get(id) ?? '';
        let content = existing ? existing.content : pendingWs;
        let reasoning = existing?.reasoning ?? '';
        let blocks: MessageBlock[] = existing?.blocks ?? [];
        let seq = existing?.streaming?.seq ?? 0;
        const startTime = existing?.streaming?.startTime ?? items[0].startedAt;
        let lastSeqAt = existing?.streaming?.lastSeqAt ?? items[0].receivedAt;
        let activeKind: StreamingState['activeKind'] = existing?.streaming?.activeKind;
        let activeBlockId: string | undefined = existing?.streaming?.activeBlockId;

        for (let i = 0; i < items.length; i += 1) {
            const item = items[i];
            if (item.seq > seq) {
                seq = item.seq;
            }
            lastSeqAt = item.receivedAt;
            activeKind = item.kind;

            if (item.kind === 'reasoning') {
                reasoning += item.chunk;
                const result = appendReasoningDeltaToBlocks(blocks, item.chunk);
                blocks = result.blocks;
                if (result.activeBlockId) {
                    activeBlockId = result.activeBlockId;
                }
            } else {
                content += item.chunk;
                const result = appendTextDeltaToBlocks(blocks, item.chunk, pendingWs);
                blocks = result.blocks;
                pendingWs = result.pendingWhitespace;
                if (result.activeBlockId) {
                    activeBlockId = result.activeBlockId;
                }
            }
        }

        if (pendingWs.length > 0) {
            pendingWhitespaceRef.current.set(id, pendingWs);
        } else {
            pendingWhitespaceRef.current.delete(id);
        }

        const streaming: StreamingState = {
            seq,
            startTime,
            lastSeqAt,
            activeKind,
            activeBlockId: activeBlockId ?? (
                activeKind === 'reasoning' || activeKind === 'content'
                    ? findLastBlockIdOfType(blocks, activeKind === 'reasoning' ? 'reasoning' : 'text')
                    : undefined
            ),
        };

        if (existing) {
            chatStore.updateMessageById(id, (current) => ({
                ...current,
                content,
                reasoning: reasoning.length > 0 ? reasoning : current.reasoning,
                blocks,
                streaming,
            }));
            return;
        }

        // Wait until there is visible content or reasoning before inserting a brand-new row
        if (blocks.length === 0 && isWhitespaceOnly(content) && isWhitespaceOnly(reasoning)) {
            return;
        }

        const nextMessage: ChatMessage = {
            id,
            role: 'Assistant',
            content,
            reasoning: reasoning.length > 0 ? reasoning : undefined,
            blocks,
            streaming,
        };
        chatStore.updateMessages((messages) => insertAssistantMessageAfterLastUser(messages, nextMessage));
    }, []);

    const flushPendingDeltas = useCallback((onlyMessageId?: string) => {
        if (onlyMessageId) {
            const items = pendingDeltasRef.current.get(onlyMessageId);
            if (!items || items.length === 0) {
                return;
            }
            pendingDeltasRef.current.delete(onlyMessageId);
            applyPendingDeltasForMessage(onlyMessageId, items);
            return;
        }

        flushFrameRef.current = null;
        if (pendingDeltasRef.current.size === 0) {
            return;
        }
        const snapshot = Array.from(pendingDeltasRef.current.entries());
        pendingDeltasRef.current.clear();
        lastMessageFlushAtRef.current = performance.now();

        for (const [id, items] of snapshot) {
            applyPendingDeltasForMessage(id, items);
        }
    }, [applyPendingDeltasForMessage]);

    const flushPendingDeltasImmediately = useCallback((onlyMessageId?: string) => {
        if (!onlyMessageId) {
            if (flushFrameRef.current !== null) {
                window.cancelAnimationFrame(flushFrameRef.current);
                flushFrameRef.current = null;
            }
            if (flushTimerRef.current !== null) {
                window.clearTimeout(flushTimerRef.current);
                flushTimerRef.current = null;
            }
        }
        flushPendingDeltas(onlyMessageId);
    }, [flushPendingDeltas]);

    const scheduleFlush = useCallback((contentLength: number, reasoningLength: number) => {
        if (flushFrameRef.current !== null || flushTimerRef.current !== null) {
            return;
        }

        const scheduleFrame = () => {
            flushTimerRef.current = null;
            flushFrameRef.current = window.requestAnimationFrame(() => flushPendingDeltas());
        };

        if (typeof document !== 'undefined' && document.visibilityState === 'hidden') {
            flushTimerRef.current = window.setTimeout(() => {
                flushTimerRef.current = null;
                flushPendingDeltas();
            }, 250);
            return;
        }

        const interval = getStreamRenderIntervalMs(contentLength, reasoningLength);
        const elapsed = performance.now() - lastMessageFlushAtRef.current;
        const delay = Math.max(0, interval - elapsed);
        if (delay <= 1) {
            scheduleFrame();
            return;
        }

        flushTimerRef.current = window.setTimeout(scheduleFrame, delay);
    }, [flushPendingDeltas]);

    const finalizeActiveStreamingMessages = useCallback(() => {
        flushPendingDeltasImmediately();

        const now = Date.now();
        const messages = chatStore.getState().messages;
        for (let i = 0; i < messages.length; i += 1) {
            const msg = messages[i];
            if (msg.id && msg.streaming && !msg.streaming.endTime) {
                const msgId = msg.id;
                chatStore.updateMessageById(msgId, (current) => (
                    current.streaming && !current.streaming.endTime
                        ? { ...current, streaming: { ...current.streaming, endTime: now } }
                        : current
                ));
                scheduleMessageCompletionCleanup(msgId);
            }
        }
    }, [flushPendingDeltasImmediately, scheduleMessageCompletionCleanup]);

    const resetStreamingState = useCallback(() => {
        conversationEpochRef.current += 1;
        blockedQueuedRequestRef.current = null;
        messageBufferRef.current?.clearAll();
        pendingDeltasRef.current.clear();
        pendingWhitespaceRef.current.clear();
        pendingCommandExecutionsRef.current.clear();
        pendingToolCompletionsRef.current.clear();
        toolChunkCountsRef.current.clear();
        if (flushFrameRef.current !== null) {
            window.cancelAnimationFrame(flushFrameRef.current);
            flushFrameRef.current = null;
        }
        if (flushTimerRef.current !== null) {
            window.clearTimeout(flushTimerRef.current);
            flushTimerRef.current = null;
        }
        lastMessageFlushAtRef.current = 0;
        clearPendingTimers();
        lastToolActivityDispatchAtRef.current = Date.now();
        dispatchInFlightRef.current = false;
        chatStore.setToolActivity(null);
        chatStore.setLoading(false);
        chatStore.setPendingActions(null);
    }, [clearPendingTimers]);

    const buildEditorContext = useCallback((snapshot: {
        activeFile: string | null;
        openFiles: string[];
        cursorLine: number | null;
        cursorColumn: number | null;
        selectionStartLine: number | null;
        selectionEndLine: number | null;
    }) => {
        const safeActiveFile = snapshot.activeFile || null;
        const openFromState = snapshot.openFiles.length > 0
            ? snapshot.openFiles
            : (safeActiveFile ? [safeActiveFile] : []);
        const normalizedOpenFiles = Array.from(new Set(openFromState.filter(Boolean)));
        const activeBufferContent = safeActiveFile
            ? (getActiveBufferContentRef.current?.() ?? null)
            : null;

        return {
            active_file: safeActiveFile,
            open_files: normalizedOpenFiles,
            cursor_line: snapshot.cursorLine ?? null,
            cursor_column: snapshot.cursorColumn ?? null,
            selection_start: snapshot.selectionStartLine ?? null,
            selection_end: snapshot.selectionEndLine ?? null,
            diagnostics: getActiveDiagnostics(safeActiveFile, normalizedOpenFiles),
            active_buffer_content: activeBufferContent,
        };
    }, []);

    const mergeEditorSnapshots = useCallback((freshSnapshot: {
        active_file: string | null;
        open_files: string[];
        cursor_line: number | null;
        cursor_column: number | null;
        selection_start: number | null;
        selection_end: number | null;
    }, cachedSnapshot: ReturnType<typeof getEditorSnapshotRef.current>) => {
        const backendOwnsEditorState = isBackendAuthoritative();
        const activeFile = backendOwnsEditorState
            ? freshSnapshot.active_file ?? cachedSnapshot.activeFile ?? null
            : cachedSnapshot.activeFile ?? null;
        const freshOpenFiles = freshSnapshot.open_files || [];
        const cachedOpenFiles = cachedSnapshot.openFiles || [];
        const openFilesSource = backendOwnsEditorState
            ? (freshOpenFiles.length > 0 ? freshOpenFiles : cachedOpenFiles)
            : cachedOpenFiles;
        const openFiles = Array.from(new Set(openFilesSource.filter(Boolean)));

        return {
            activeFile,
            openFiles,
            cursorLine: freshSnapshot.cursor_line ?? cachedSnapshot.cursorLine,
            cursorColumn: freshSnapshot.cursor_column ?? cachedSnapshot.cursorColumn,
            selectionStartLine: freshSnapshot.selection_start ?? cachedSnapshot.selectionStartLine,
            selectionEndLine: freshSnapshot.selection_end ?? cachedSnapshot.selectionEndLine,
        };
    }, []);

    const requestFreshEditorContext = useCallback(async () => {
        if (!firstDispatchRef.current) {
            return buildEditorContext(getEditorSnapshotRef.current());
        }

        try {
            const cachedSnapshot = getEditorSnapshotRef.current();
            const snapshotEnvelope = await waitForBladeEvent((envelope) => {
                if (envelope.event.type !== 'Editor') {
                    return false;
                }
                const payload = envelope.event.payload as { type: string; payload: unknown };
                return payload.type === 'StateSnapshot';
            }, 300, () => EditorFacade.getState());
            const snapshot = (snapshotEnvelope.event.payload as {
                type: 'StateSnapshot';
                payload: {
                    active_file: string | null;
                    open_files: string[];
                    cursor_line: number | null;
                    cursor_column: number | null;
                    selection_start: number | null;
                    selection_end: number | null;
                };
            }).payload;
            return buildEditorContext(mergeEditorSnapshots(snapshot, cachedSnapshot));
        } catch {
            return buildEditorContext(getEditorSnapshotRef.current());
        }
    }, [buildEditorContext, mergeEditorSnapshots]);

    const syncSelectedModel = useCallback(async (previousId: string) => {
        const model = chatStore.getState().selectedModelId;
        if (model === previousId) return;
        if (!previousId) tryDrainQueueRef.current();
        try {
            await BladeDispatcher.chat({ type: 'SetSelectedModel', payload: { model } });
        } catch (error) {
            console.error('[useChatV2] Failed to sync model to backend:', error);
        }
    }, []);

    const refreshModels = useCallback(async () => {
        const request = Symbol();
        modelRefreshRef.current = request;
        const [models, config] = await Promise.all([
            invoke<ModelInfo[]>('list_models'),
            invoke<{ hidden_local_models?: string[] }>('get_local_ai_settings'),
        ]);
        if (request !== modelRefreshRef.current) return chatStore.getState().models;

        const previousId = chatStore.getState().selectedModelId;
        chatStore.setModels(models, config.hidden_local_models);
        await syncSelectedModel(previousId);
        return models;
    }, [syncSelectedModel]);

    const updateToolCallsStatusLocally = useCallback((
        toolCallIds: string[],
        nextStatus: 'pending' | 'executing' | 'complete' | 'error' | 'skipped',
        fallbackResultText?: string,
    ) => {
        if (toolCallIds.length === 0) {
            return;
        }
        const idSet = new Set(toolCallIds);
        const targetMessageIds = new Set<string>();
        for (const callId of toolCallIds) {
            const owner = chatStore.getToolCallOwnerMessageId(callId);
            if (owner) {
                targetMessageIds.add(owner);
            }
        }

        if (targetMessageIds.size > 0) {
            for (const msgId of targetMessageIds) {
                chatStore.updateMessageById(msgId, (message) => ({
                    ...message,
                    tool_calls: (message.tool_calls || []).map((toolCall) => idSet.has(toolCall.id)
                        ? {
                            ...toolCall,
                            status: nextStatus,
                            ...(!toolCall.result && fallbackResultText ? { result: fallbackResultText } : {}),
                        }
                        : toolCall),
                }));
            }
            return;
        }

        chatStore.updateMessages((messages) => messages.map((message) => {
            if (!message.tool_calls?.some((toolCall) => idSet.has(toolCall.id))) {
                return message;
            }
            return {
                ...message,
                tool_calls: (message.tool_calls || []).map((toolCall) => idSet.has(toolCall.id)
                    ? {
                        ...toolCall,
                        status: nextStatus,
                        ...(!toolCall.result && fallbackResultText ? { result: fallbackResultText } : {}),
                    }
                    : toolCall),
            };
        }));
    }, []);

    const markToolCallsExecutingLocally = useCallback((toolCallIds: string[]) => {
        updateToolCallsStatusLocally(toolCallIds, 'executing');
    }, [updateToolCallsStatusLocally]);

    useEffect(() => {
        markToolCallsExecutingLocallyRef.current = markToolCallsExecutingLocally;
    }, [markToolCallsExecutingLocally]);

    const markToolCallsSkippedLocally = useCallback((
        toolCallIds: string[],
        skippedResultText = i18n.t('toolCall.skippedByUser', { defaultValue: 'Skipped by user' }),
    ) => {
        updateToolCallsStatusLocally(toolCallIds, 'skipped', skippedResultText);
    }, [updateToolCallsStatusLocally]);

    const dispatchToBackend = useCallback(async (
        text: string,
        attachments?: ImageAttachment[],
        mentions?: ComposerMention[],
        mode?: ChatMode,
        resources?: ResourceAttachment[],
        messageId?: string,
    ): Promise<boolean> => {
        const epoch = conversationEpochRef.current;
        try {
            dispatchInFlightRef.current = true;
            chatStore.setLoading(true);
            chatStore.setError(null);

            const model = chatStore.getState().selectedModelId;
            const context = await requestFreshEditorContext();
            if (epoch !== conversationEpochRef.current) {
                return false;
            }
            await BladeDispatcher.chat({
                type: 'SendMessage',
                payload: {
                    content: text,
                    model,
                    message_id: messageId,
                    images: attachments?.map((attachment) => ({
                        data: attachment.data,
                        mime_type: attachment.mime_type,
                        name: attachment.name,
                        size: attachment.size,
                    })),
                    context,
                    mentions: toChatMentions(mentions),
                    resources: resources?.map(({ server, name, uri, mime_type, text: resText, truncated }) => ({
                        server,
                        name,
                        uri,
                        mime_type: mime_type ?? null,
                        text: resText,
                        truncated,
                    })),
                    mode: mode ?? chatStore.getState().chatMode,
                },
            });
            if (epoch !== conversationEpochRef.current) {
                return false;
            }
            firstDispatchRef.current = false;
            return true;
        } catch (error) {
            if (epoch !== conversationEpochRef.current) {
                return false;
            }
            console.error('[useChatV2] Failed to send message:', error);
            dispatchInFlightRef.current = false;
            if (isBladeError(error) && error.code === 'Internal' && error.details.message.startsWith('Model not found:')) {
                void refreshModels().catch(err => console.error('[useChatV2] Failed to refresh models:', err));
            }
            chatStore.setError(formatUnknownBackendError(error));
            chatStore.setLoading(false);
            return false;
        }
    }, [refreshModels, requestFreshEditorContext, toChatMentions]);

    const tryDrainMessageQueue = useCallback(() => {
        const snapshot = chatStore.getState();
        if (!snapshot.selectedModelId || snapshot.loading || dispatchInFlightRef.current || snapshot.messageQueue.length === 0) {
            return;
        }
        const nextMessage = snapshot.messageQueue[0];
        if (blockedQueuedRequestRef.current === nextMessage) {
            return;
        }
        const epoch = conversationEpochRef.current;
        dispatchInFlightRef.current = true;
        void (async () => {
            const userMessage: ChatMessage = {
                id: crypto.randomUUID(),
                role: 'User',
                content: nextMessage.text,
                images: nextMessage.attachments,
                resources: nextMessage.resources?.map(toChatResource),
                mentions: nextMessage.mentions,
            };
            chatStore.updateMessages((messages) => [...messages, userMessage]);

            const accepted = await dispatchToBackend(
                nextMessage.text,
                nextMessage.attachments,
                nextMessage.mentions,
                nextMessage.mode,
                nextMessage.resources,
                userMessage.id,
            );
            if (epoch !== conversationEpochRef.current) {
                return;
            }
            if (accepted) {
                blockedQueuedRequestRef.current = null;
                chatStore.shiftQueue();
            } else {
                chatStore.updateMessages((messages) => messages.filter((message) => message.id !== userMessage.id));
                blockedQueuedRequestRef.current = nextMessage;
            }
        })();
    }, [dispatchToBackend]);

    useEffect(() => {
        tryDrainQueueRef.current = tryDrainMessageQueue;
    }, [tryDrainMessageQueue]);

    const scheduleCompletedPlanSummary = useCallback((todos: TodoItem[], delayMs: number) => {
        cancelTodoSummaryTimer();
        const epoch = conversationEpochRef.current;
        todoSummaryTimerRef.current = window.setTimeout(() => {
            todoSummaryTimerRef.current = null;
            if (epoch !== conversationEpochRef.current) {
                return;
            }
            chatStore.setActiveTodos([]);
            chatStore.updateMessages((messages) => [...messages, createPlanSummaryMessage(todos)]);
        }, delayMs);
    }, [cancelTodoSummaryTimer]);

    // Initial hydration and workspace-switch rehydration
    const workspacePath = options.workspacePath;
    useEffect(() => {
        const isWorkspaceSwitch = hydratedWorkspaceRef.current !== undefined
            && hydratedWorkspaceRef.current !== workspacePath;
        hydratedWorkspaceRef.current = workspacePath;

        if (isWorkspaceSwitch) {
            resetStreamingState();
            firstDispatchRef.current = true;
            chatStore.setMessages([]);
            chatStore.setActiveTodos([]);
            chatStore.clearQueue();
            chatStore.setPendingActions(null);
            chatStore.setPendingApprovalRequest(null);
            chatStore.setWaitingForApproval(false);
            chatStore.setError(null);
        }

        const epoch = conversationEpochRef.current;
        async function init() {
            try {
                if (typeof window === 'undefined' || !('__TAURI_INTERNALS__' in window)) {
                    return;
                }

                ensureProblemCaptureStarted();

                const [history, isStreaming] = await Promise.all([
                    invoke<ChatMessage[]>('get_conversation_tail', { limit: 100 }),
                    invoke<boolean>('get_chat_status'),
                ]);

                if (epoch !== conversationEpochRef.current) {
                    return;
                }

                const migratedHistory = ensureMessagesHaveBlocks(history);
                replaceMessagesPreservingImagePreviews(migratedHistory);

                if (isStreaming) {
                    chatStore.setLoading(true);
                }
            } catch (error) {
                if (epoch === conversationEpochRef.current) {
                    console.error('[useChatV2] Failed to initialize chat:', error);
                }
            }
        }

        void init();
    }, [replaceMessagesPreservingImagePreviews, resetStreamingState, workspacePath]);

    useEffect(() => {
        if (typeof window === 'undefined' || !('__TAURI_INTERNALS__' in window)) return;
        const refresh = () => {
            void refreshModels().catch(error => {
                console.error('[useChatV2] Failed to refresh models:', error);
            });
        };
        refresh();
        const unlisten = listenSafe('local-ai-settings-changed', refresh);
        return () => {
            modelRefreshRef.current = null;
            unlisten();
        };
    }, [refreshModels, remoteSettings?.has_api_key, remoteSettings?.api_key, remoteSettings?.user_id, remoteSettings?.tier]);

    // Main Tauri & Blade event bridge
    useEffect(() => {
        if (typeof window === 'undefined' || !('__TAURI_INTERNALS__' in window)) {
            return;
        }

        if (!messageBufferRef.current) {
            messageBufferRef.current = new MessageBuffer(
                (id, seq, chunk, _isFinal, type) => {
                    cancelMessageCompletionCleanup(id);
                    if (chunk.length === 0) {
                        return;
                    }

                    const now = Date.now();
                    let queue = pendingDeltasRef.current.get(id);
                    if (!queue) {
                        queue = [];
                        pendingDeltasRef.current.set(id, queue);
                    }
                    queueMessageDelta(queue, type, chunk, seq, now);

                    const existing = chatStore.getMessageById(id);
                    if (!existing && !isWhitespaceOnly(chunk)) {
                        flushPendingDeltasImmediately(id);
                        return;
                    }

                    const contentLength = (existing?.content.length ?? 0) + chunk.length;
                    const reasoningLength = (existing?.reasoning?.length ?? 0) + (type === 'reasoning' ? chunk.length : 0);
                    scheduleFlush(contentLength, reasoningLength);
                },
                (id) => {
                    flushPendingDeltasImmediately(id);
                    const now = Date.now();
                    chatStore.updateMessageById(id, (current) => (
                        current.streaming
                            ? { ...current, streaming: { ...current.streaming, endTime: current.streaming.endTime ?? now } }
                            : current
                    ));
                },
            );
        }

        const unlistenDone = listenSafe<ChatDonePayload>('chat-done', (event) => {
            const finishReason = event.payload?.finish_reason || 'stop';
            dispatchInFlightRef.current = false;
            chatStore.setLoading(false);
            chatStore.setWaitingForApproval(finishReason === 'approval_required');
            if (finishReason !== 'approval_required') {
                chatStore.setPendingActions(null);
                chatStore.setPendingApprovalRequest(null);
            }

            if (finishReason === 'approval_required') {
                return;
            }

            finalizeActiveStreamingMessages();
            lastToolActivityDispatchAtRef.current = Date.now();
            chatStore.setToolActivity(null);

            const todosAtCompletion = chatStore.getState().activeTodos;
            scheduleTimeout(() => {
                const currentTodos = chatStore.getState().activeTodos;
                if (dispatchInFlightRef.current || chatStore.getState().loading || currentTodos !== todosAtCompletion) {
                    return;
                }
                const isTerminalTodoStatus = (status: TodoItem['status']) =>
                    status === 'completed' || status === 'cancelled';
                if (currentTodos.length === 0 || currentTodos.every((todo) => isTerminalTodoStatus(todo.status))) {
                    return;
                }
                const finalized = currentTodos.map((todo) => (
                    todo.status === 'cancelled'
                        ? todo
                        : { ...todo, status: 'completed' as const }
                ));
                chatStore.setActiveTodos(finalized);
                scheduleCompletedPlanSummary(finalized, 1500);
            }, 500);

            tryDrainQueueRef.current();
        });

        const unlistenError = listenSafe<ChatErrorPayload>('chat-error', (event) => {
            const errorText = formatChatErrorPayload(event.payload);
            const inFlightToolCallIds = Array.from(new Set(
                chatStore.getState().messages.flatMap((message) => (message.tool_calls || [])
                    .filter((toolCall) => toolCall.status === undefined || toolCall.status === 'pending' || toolCall.status === 'executing')
                    .map((toolCall) => toolCall.id)),
            ));
            if (inFlightToolCallIds.length > 0) {
                updateToolCallsStatusLocally(inFlightToolCallIds, 'error', errorText);
            }
            finalizeActiveStreamingMessages();
            lastToolActivityDispatchAtRef.current = Date.now();
            dispatchInFlightRef.current = false;
            chatStore.setLoading(false);
            chatStore.setPendingActions(null);
            chatStore.setPendingApprovalRequest(null);
            chatStore.setWaitingForApproval(false);
            chatStore.setToolActivity(null);
            chatStore.setError(errorText);
            tryDrainQueueRef.current();
        });

        const unlistenContextLength = listenSafe<ContextLengthExceededPayload>('context-length-exceeded', (event) => {
            finalizeActiveStreamingMessages();
            lastToolActivityDispatchAtRef.current = Date.now();
            dispatchInFlightRef.current = false;
            chatStore.setLoading(false);
            chatStore.setPendingActions(null);
            chatStore.setToolActivity(null);
            chatStore.setPendingApprovalRequest(null);
            chatStore.setWaitingForApproval(false);
            chatStore.updateMessages((messages) => [
                ...messages,
                buildSystemAssistantMessage(
                    `system-context-${Date.now()}`,
                    buildContextLengthSystemMessage(event.payload),
                ),
            ]);
            tryDrainQueueRef.current();
        });

        const unlistenMessageTooLarge = listenSafe<MessageTooLargePayload>('message-too-large', (event) => {
            finalizeActiveStreamingMessages();
            lastToolActivityDispatchAtRef.current = Date.now();
            dispatchInFlightRef.current = false;
            chatStore.setLoading(false);
            chatStore.setPendingActions(null);
            chatStore.setToolActivity(null);
            chatStore.setPendingApprovalRequest(null);
            chatStore.setWaitingForApproval(false);
            chatStore.updateMessages((messages) => [
                ...messages,
                buildSystemAssistantMessage(
                    `system-size-${Date.now()}`,
                    buildMessageTooLargeSystemMessage(event.payload),
                ),
            ]);
            tryDrainQueueRef.current();
        });

        const unlistenPermission = listenSafe<RequestConfirmationPayload>('request-confirmation', (event) => {
            if (
                autoApproveRunCommandsRef.current
                && event.payload.actions.length > 0
                && event.payload.actions.every(isRunCommandAction)
            ) {
                chatStore.setPendingActions(null);
                chatStore.setWaitingForApproval(false);
                void BladeDispatcher.workflow({
                    type: 'ApproveToolDecision',
                    payload: { decision: 'approve_once' },
                }).catch((error) => {
                    console.error('[useChatV2] Failed to auto-approve command decision:', error);
                });
                return;
            }
            chatStore.setPendingActions(event.payload.actions);
        });

        const unlistenApprovalRequest = listenSafe<ApprovalRequestPayload>(EventNames.APPROVAL_REQUEST, (event) => {
            const payload = event.payload;
            const request: HookApprovalRequest = {
                sessionId: payload.session_id,
                approvalId: payload.approval_id,
                toolCallId: payload.tool_call_id,
                toolName: payload.tool_name,
                arguments: payload.arguments,
                source: payload.source,
                ruleName: payload.rule_name,
                message: payload.message,
                decision: payload.decision,
            };

            // Hook and server policy APPROVAL_REQUEST escalations must never be
            // silently bypassed by per-project autoApproveRunCommands (YOLO mode).
            const isPolicyOrHookEscalation = Boolean(
                request.source?.trim() || request.ruleName?.trim() || request.message?.trim()
            );
            if (autoApproveRunCommandsRef.current && request.toolName === 'run_command' && !isPolicyOrHookEscalation) {
                markToolCallsExecutingLocallyRef.current([request.toolCallId]);
                chatStore.setPendingApprovalRequest(null);
                chatStore.setWaitingForApproval(false);
                void invoke('send_approval_response', {
                    sessionId: request.sessionId,
                    approvalId: request.approvalId,
                    toolCallId: request.toolCallId,
                    approved: true,
                }).catch((error) => {
                    console.error('[useChatV2] Failed to auto-approve command request:', error);
                });
                return;
            }

            chatStore.setPendingApprovalRequest(request);
            chatStore.setWaitingForApproval(true);
            const ownerId = chatStore.getToolCallOwnerMessageId(request.toolCallId);
            if (ownerId) {
                chatStore.updateMessageById(ownerId, (message) => ({
                    ...message,
                    tool_calls: (message.tool_calls || []).map((toolCall) => toolCall.id === request.toolCallId
                        ? { ...toolCall, status: 'pending', result: undefined }
                        : toolCall),
                }));
            }
        });

        const unlistenCommand = listenSafe<{
            command: string;
            cwd?: string;
            output: string;
            exitCode: number;
            duration?: number;
            call_id: string;
        }>('command-executed', (event) => {
            const { command, cwd, output, exitCode, duration, call_id: callId } = event.payload;
            const execution: CommandExecution = {
                id: callId,
                command,
                cwd,
                output,
                exitCode,
                duration,
                timestamp: Date.now(),
            };

            const ownerId = chatStore.getToolCallOwnerMessageId(callId)
                ?? chatStore.getState().messages.find((m) => m.tool_calls?.some((tc) => tc.id === callId))?.id;

            if (!ownerId) {
                // Stash if command-executed ever outraces ToolUpdate; it will attach immediately on ToolUpdate.
                pendingCommandExecutionsRef.current.set(callId, execution);
                return;
            }

            flushPendingDeltasImmediately(ownerId);
            pendingWhitespaceRef.current.delete(ownerId);

            chatStore.updateMessageById(ownerId, (message) => {
                const executions = [...(message.commandExecutions || [])];
                const existingIdx = executions.findIndex((item) => item.id === callId);
                if (existingIdx >= 0) {
                    executions[existingIdx] = execution;
                } else {
                    executions.push(execution);
                }

                const nextBlocks = insertCommandExecutionChronologically(message.blocks || [], callId);
                const pendingCompletion = pendingToolCompletionsRef.current.get(callId);
                if (pendingCompletion) {
                    pendingToolCompletionsRef.current.delete(callId);
                }
                const nextStatus = pendingCompletion?.skipped
                    ? 'skipped'
                    : (exitCode === 0 ? 'complete' : 'error');

                return {
                    ...message,
                    tool_calls: (message.tool_calls || []).map((toolCall) => toolCall.id === callId
                        ? {
                            ...toolCall,
                            status: nextStatus,
                            ...(pendingCompletion?.skipped && !toolCall.result
                                ? { result: i18n.t('toolCall.skippedByUser', { defaultValue: 'Skipped by user' }) }
                                : {}),
                        }
                        : toolCall),
                    blocks: nextBlocks,
                    commandExecutions: executions,
                    streaming: markStreamingToolActivity(message.streaming),
                };
            });
        });

        const unlistenToolCompleted = listenSafe<ToolExecutionCompletedPayload>('tool-execution-completed', (event) => {
            const { tool_name: toolName, tool_call_id: toolCallId, success, skipped } = event.payload;
            const nextStatus: 'complete' | 'error' | 'skipped' = skipped
                ? 'skipped'
                : success
                    ? 'complete'
                    : 'error';

            const ownerId = chatStore.getToolCallOwnerMessageId(toolCallId)
                ?? chatStore.getState().messages.find((m) => m.tool_calls?.some((tc) => tc.id === toolCallId))?.id;

            if (!ownerId) {
                pendingToolCompletionsRef.current.set(toolCallId, {
                    status: nextStatus,
                    skipped: Boolean(skipped),
                    toolName,
                });
            } else {
                chatStore.updateMessageById(ownerId, (message) => {
                    const commandExecution = toolName === 'run_command'
                        ? message.commandExecutions?.find((execution) => execution.id === toolCallId)
                        : undefined;
                    const effectiveStatus = !skipped && commandExecution?.exitCode === 0
                        ? 'complete'
                        : nextStatus;

                    return {
                        ...message,
                        tool_calls: (message.tool_calls || []).map((toolCall) => toolCall.id === toolCallId
                            ? {
                                ...toolCall,
                                status: effectiveStatus,
                                ...(skipped && !toolCall.result
                                    ? { result: i18n.t('toolCall.skippedByUser', { defaultValue: 'Skipped by user' }) }
                                    : {}),
                            }
                            : toolCall),
                    };
                });
            }

            if (skipped) {
                const currentPending = chatStore.getState().pendingActions;
                chatStore.setPendingActions(
                    currentPending?.filter((action) => action.id !== toolCallId) || null,
                );
            }
        });

        const unlistenTodoUpdated = listenSafe<{ todos: TodoItem[] }>(EventNames.TODO_UPDATED, (event) => {
            const todos = event.payload.todos;
            chatStore.setActiveTodos(todos);
            const allTerminal = todos.length > 0 && todos.every((todo) => todo.status === 'completed' || todo.status === 'cancelled');
            if (!allTerminal) {
                cancelTodoSummaryTimer();
                return;
            }
            scheduleCompletedPlanSummary(todos, 1500);
        });

        const unlistenBladeEvent = subscribeBladeEventType('Chat', (event) => {
            const chatEvent = event.event.payload as { type: string; payload: any };

            if (chatEvent.type === 'MessageDelta') {
                if (ignoredChatEventIdsRef.current.has(chatEvent.payload.id)) {
                    return;
                }
                messageBufferRef.current?.addMessageDelta(
                    chatEvent.payload.id,
                    chatEvent.payload.seq,
                    chatEvent.payload.chunk,
                    chatEvent.payload.is_final,
                );
                return;
            }

            if (chatEvent.type === 'ReasoningDelta') {
                if (ignoredChatEventIdsRef.current.has(chatEvent.payload.id)) {
                    return;
                }
                messageBufferRef.current?.addReasoningDelta(
                    chatEvent.payload.id,
                    chatEvent.payload.seq,
                    chatEvent.payload.chunk,
                    chatEvent.payload.is_final,
                );
                return;
            }

            if (chatEvent.type === 'MessageCompleted') {
                const { id } = chatEvent.payload;
                if (ignoredChatEventIdsRef.current.has(id)) {
                    return;
                }
                flushPendingDeltasImmediately(id);
                const completedAt = Date.now();
                chatStore.updateMessageById(id, (message) => (
                    message.streaming && !message.streaming.endTime
                        ? { ...message, streaming: { ...message.streaming, endTime: completedAt } }
                        : message
                ));
                scheduleMessageCompletionCleanup(id);
                toolChunkCountsRef.current.clear();
                return;
            }

            if (chatEvent.type === 'ToolUpdate') {
                const {
                    message_id: messageId,
                    tool_call_id: toolCallId,
                    status,
                    result,
                    tool_call: incomingToolCall,
                } = chatEvent.payload;

                if (ignoredChatEventIdsRef.current.has(messageId) || ignoredChatEventIdsRef.current.has(toolCallId)) {
                    return;
                }

                // Flush any queued pre-tool text/reasoning deltas for this message
                // BEFORE inserting the tool call block so chronological order is exact.
                flushPendingDeltasImmediately(messageId);
                pendingWhitespaceRef.current.delete(messageId);
                toolChunkCountsRef.current.delete(toolCallId);
                setToolActivity(null);

                const stashedExecution = pendingCommandExecutionsRef.current.get(toolCallId);
                if (stashedExecution) {
                    pendingCommandExecutionsRef.current.delete(toolCallId);
                }
                const stashedCompletion = pendingToolCompletionsRef.current.get(toolCallId);
                if (stashedCompletion) {
                    pendingToolCompletionsRef.current.delete(toolCallId);
                }

                const effectiveStatus = stashedCompletion?.status
                    ?? (stashedExecution ? (stashedExecution.exitCode === 0 ? 'complete' : 'error') : status);

                const existingMessage = chatStore.getMessageById(messageId);
                if (!existingMessage) {
                    const toolName = (incomingToolCall as ToolCall | undefined)?.function?.name;
                    let blocks: MessageBlock[] = incomingToolCall
                        ? insertToolCallChronologically([], toolCallId, toolName)
                        : [];
                    if (stashedExecution) {
                        blocks = insertCommandExecutionChronologically(blocks, toolCallId);
                    }
                    const newMessage: ChatMessage = {
                        id: messageId,
                        role: 'Assistant',
                        content: '',
                        tool_calls: incomingToolCall
                            ? [{ ...(incomingToolCall as ToolCall), status: effectiveStatus, result: result ?? undefined }]
                            : [],
                        commandExecutions: stashedExecution ? [stashedExecution] : undefined,
                        blocks,
                    };
                    chatStore.updateMessages((messages) => insertAssistantMessageAfterLastUser(messages, newMessage));
                    return;
                }

                chatStore.updateMessageById(messageId, (message) => {
                    const existingTools = message.tool_calls || [];
                    const toolIndex = existingTools.findIndex((toolCall) => toolCall.id === toolCallId);
                    const resolvedToolName = (incomingToolCall as ToolCall | undefined)?.function?.name
                        ?? existingTools[toolIndex]?.function?.name;

                    let nextTools = existingTools;
                    let nextBlocks = message.blocks || [];

                    if (toolIndex >= 0) {
                        nextTools = existingTools.slice();
                        nextTools[toolIndex] = {
                            ...existingTools[toolIndex],
                            ...(incomingToolCall || {}),
                            status: effectiveStatus,
                            ...(result ? { result } : {}),
                        };
                        nextBlocks = insertToolCallChronologically(nextBlocks, toolCallId, resolvedToolName);
                    } else if (incomingToolCall) {
                        nextTools = [
                            ...existingTools,
                            {
                                ...(incomingToolCall as ToolCall),
                                status: effectiveStatus,
                                ...(result ? { result } : {}),
                            },
                        ];
                        nextBlocks = insertToolCallChronologically(nextBlocks, toolCallId, resolvedToolName);
                    }

                    let nextExecutions = message.commandExecutions;
                    if (stashedExecution) {
                        const executions = [...(message.commandExecutions || [])];
                        const execIdx = executions.findIndex((item) => item.id === toolCallId);
                        if (execIdx >= 0) {
                            executions[execIdx] = stashedExecution;
                        } else {
                            executions.push(stashedExecution);
                        }
                        nextExecutions = executions;
                        nextBlocks = insertCommandExecutionChronologically(nextBlocks, toolCallId);
                    }

                    return {
                        ...message,
                        tool_calls: nextTools,
                        commandExecutions: nextExecutions,
                        blocks: nextBlocks,
                        streaming: markStreamingToolActivity(message.streaming),
                    };
                });
                return;
            }

            if (chatEvent.type === 'ToolActivity') {
                const { tool_name: toolName, file_path: filePath, action, tool_call_id: toolCallId } = chatEvent.payload;
                const key = toolCallId || `${toolName}:${filePath}`;
                const now = Date.now();
                let tracked = toolChunkCountsRef.current.get(key);
                if (!tracked) {
                    tracked = { chunkCount: 0, startedAt: now, lastChunkAt: now };
                }
                if (action === 'streaming') {
                    tracked = {
                        chunkCount: tracked.chunkCount + 1,
                        startedAt: tracked.startedAt,
                        lastChunkAt: now,
                    };
                    toolChunkCountsRef.current.set(key, tracked);
                } else {
                    tracked = {
                        chunkCount: tracked.chunkCount,
                        startedAt: tracked.startedAt,
                        lastChunkAt: now,
                    };
                }

                setToolActivity({
                    toolName,
                    filePath,
                    action,
                    toolCallId,
                    chunkCount: tracked.chunkCount,
                    startedAt: tracked.startedAt,
                    lastChunkAt: tracked.lastChunkAt,
                });

                if (action === 'streaming' && toolCallId) {
                    const ownerId = chatStore.getToolCallOwnerMessageId(toolCallId);
                    if (ownerId) {
                        chatStore.updateMessageById(ownerId, (message) => (
                            message.streaming && message.streaming.activeKind !== 'tool'
                                ? { ...message, streaming: markStreamingToolActivity(message.streaming) }
                                : message
                        ));
                    }
                }

                if (action !== 'streaming') {
                    toolChunkCountsRef.current.delete(key);
                    const finishedActivity = chatStore.getState().toolActivity;
                    scheduleTimeout(() => {
                        if (chatStore.getState().toolActivity === finishedActivity) {
                            setToolActivity(null);
                        }
                    }, 2000);
                }
            }
        });

        return () => {
            unlistenDone();
            unlistenError();
            unlistenContextLength();
            unlistenMessageTooLarge();
            unlistenPermission();
            unlistenApprovalRequest();
            unlistenCommand();
            unlistenToolCompleted();
            unlistenTodoUpdated();
            unlistenBladeEvent();
            if (flushFrameRef.current !== null) {
                window.cancelAnimationFrame(flushFrameRef.current);
                flushFrameRef.current = null;
            }
            if (flushTimerRef.current !== null) {
                window.clearTimeout(flushTimerRef.current);
                flushTimerRef.current = null;
            }
            clearPendingTimers();
        };
    }, [
        cancelMessageCompletionCleanup,
        cancelTodoSummaryTimer,
        clearPendingTimers,
        finalizeActiveStreamingMessages,
        flushPendingDeltasImmediately,
        scheduleCompletedPlanSummary,
        scheduleFlush,
        scheduleMessageCompletionCleanup,
        scheduleTimeout,
        setToolActivity,
        updateToolCallsStatusLocally,
    ]);

    const sendMessage = useCallback((
        text: string,
        attachments?: ImageAttachment[],
        mentions?: ComposerMention[],
        mode?: ChatMode,
        resources?: ResourceAttachment[],
    ) => {
        const snapshot = chatStore.getState();
        if (!snapshot.selectedModelId) {
            chatStore.setError(i18n.t('chat.modelPicker.empty'));
            return;
        }
        const requestMode = mode ?? snapshot.chatMode;
        const request: QueuedRequest = { text, attachments, resources, mentions, mode: requestMode };

        if (!snapshot.loading && !dispatchInFlightRef.current && snapshot.messageQueue.length === 0) {
            const userMessage: ChatMessage = {
                id: crypto.randomUUID(),
                role: 'User',
                content: request.text,
                images: request.attachments,
                resources: request.resources?.map(toChatResource),
                mentions: request.mentions,
            };
            chatStore.updateMessages((messages) => [...messages, userMessage]);
            void dispatchToBackend(
                request.text,
                request.attachments,
                request.mentions,
                request.mode,
                request.resources,
                userMessage.id,
            );
            return;
        }

        blockedQueuedRequestRef.current = null;
        chatStore.enqueueRequest(request);
        tryDrainMessageQueue();
    }, [dispatchToBackend, tryDrainMessageQueue]);

    const setSelectedModelId = useCallback(async (modelId: string) => {
        const previousId = chatStore.getState().selectedModelId;
        chatStore.setSelectedModelId(modelId);
        await syncSelectedModel(previousId);
    }, [syncSelectedModel]);

    const setChatMode = useCallback((mode: ChatMode) => {
        chatStore.setChatMode(mode);
    }, []);

    const deleteQueuedRequest = useCallback((index: number) => {
        blockedQueuedRequestRef.current = null;
        chatStore.deleteQueuedRequest(index);
        tryDrainMessageQueue();
    }, [tryDrainMessageQueue]);

    const editLastUserMessage = useCallback(async (): Promise<QueuedRequest | null> => {
        if (chatStore.getState().loading || dispatchInFlightRef.current) {
            try {
                await BladeDispatcher.chat({ type: 'StopGeneration', payload: {} });
            } catch (error) {
                console.error('[useChatV2] Failed to stop generation before message edit:', error);
            }
            dispatchInFlightRef.current = false;
            chatStore.setLoading(false);
        }

        const messages = chatStore.getState().messages;
        let messageIndex = -1;
        for (let i = messages.length - 1; i >= 0; i -= 1) {
            if (messages[i].role === 'User') {
                messageIndex = i;
                break;
            }
        }
        if (messageIndex === -1) {
            return null;
        }

        const message = messages[messageIndex];
        const request: QueuedRequest = {
            text: message.content,
            attachments: toImageAttachments(message.images),
            mentions: message.mentions,
            mode: chatStore.getState().chatMode,
        };

        try {
            await invoke('truncate_conversation', {
                len: messageIndex,
                messageId: message.id,
                resetSession: true,
            });
        } catch (error) {
            console.error('[useChatV2] Failed to truncate conversation for message edit:', error);
            chatStore.setError(error instanceof Error ? error.message : String(error));
            return null;
        }

        messages.slice(messageIndex).forEach((removedMessage) => {
            if (removedMessage.id) {
                ignoredChatEventIdsRef.current.add(removedMessage.id);
            }
            removedMessage.tool_calls?.forEach((toolCall) => {
                ignoredChatEventIdsRef.current.add(toolCall.id);
            });
        });
        resetStreamingState();
        chatStore.setMessages(messages.slice(0, messageIndex));
        chatStore.setActiveTodos([]);
        chatStore.clearQueue();
        chatStore.setPendingActions(null);
        chatStore.setPendingApprovalRequest(null);
        chatStore.setWaitingForApproval(false);
        return request;
    }, [resetStreamingState]);

    const stopGeneration = useCallback(async () => {
        const snapshot = chatStore.getState();
        const inFlightToolCallIds = Array.from(new Set([
            ...snapshot.messages.flatMap((message) => (message.tool_calls || [])
                .filter((toolCall) => toolCall.status === undefined || toolCall.status === 'pending' || toolCall.status === 'executing')
                .map((toolCall) => toolCall.id)),
            ...(snapshot.pendingActions?.map((action) => action.id) || []),
        ]));

        if (inFlightToolCallIds.length > 0) {
            markToolCallsSkippedLocally(inFlightToolCallIds, i18n.t('toolCall.stoppedByUser', { defaultValue: 'Stopped by user' }));
        }

        toolChunkCountsRef.current.clear();
        setToolActivity(null);
        blockedQueuedRequestRef.current = null;
        chatStore.setPendingActions(null);
        chatStore.setPendingApprovalRequest(null);
        chatStore.setWaitingForApproval(false);

        try {
            await BladeDispatcher.chat({ type: 'StopGeneration', payload: {} });
            dispatchInFlightRef.current = false;
            chatStore.setLoading(false);
            tryDrainMessageQueue();
        } catch (error) {
            console.error('[useChatV2] Failed to stop generation:', error);
        }
    }, [markToolCallsSkippedLocally, setToolActivity, tryDrainMessageQueue]);

    const approveTool = useCallback(async (approved: boolean) => {
        try {
            await BladeDispatcher.workflow({
                type: 'ApproveTool',
                payload: { approved },
            });
        } catch (error) {
            console.error('[useChatV2] Failed to approve tool:', error);
        }
    }, []);

    const approveToolDecision = useCallback(async (decision: string) => {
        try {
            const pendingIds = chatStore.getState().pendingActions?.map((action) => action.id) || [];
            if (decision === 'reject' && pendingIds.length > 0) {
                markToolCallsSkippedLocally(pendingIds);
            }
            chatStore.setPendingActions(null);
            chatStore.setWaitingForApproval(false);
            await BladeDispatcher.workflow({
                type: 'ApproveToolDecision',
                payload: { decision },
            });
        } catch (error) {
            console.error('[useChatV2] Failed to approve tool decision:', error);
        }
    }, [markToolCallsSkippedLocally]);

    const respondToApprovalRequest = useCallback(async (approved: boolean) => {
        const request = chatStore.getState().pendingApprovalRequest;
        if (!request) {
            return;
        }

        if (approved) {
            markToolCallsExecutingLocally([request.toolCallId]);
        } else {
            markToolCallsSkippedLocally([request.toolCallId], i18n.t('toolCall.deniedByUser', { defaultValue: 'Denied by user' }));
        }

        chatStore.setPendingApprovalRequest(null);
        chatStore.setWaitingForApproval(false);

        try {
            await invoke('send_approval_response', {
                sessionId: request.sessionId,
                approvalId: request.approvalId,
                toolCallId: request.toolCallId,
                approved,
            });
        } catch (error) {
            console.error('[useChatV2] Failed to send approval response:', error);
        }
    }, [markToolCallsExecutingLocally, markToolCallsSkippedLocally]);

    const skipSingleCommand = useCallback(async (callId: string) => {
        markToolCallsSkippedLocally([callId]);
        const currentPending = chatStore.getState().pendingActions;
        chatStore.setPendingActions(currentPending?.filter((action) => action.id !== callId) || null);
        try {
            await invoke('approve_single_command', { callId, approved: false });
        } catch (error) {
            console.error('[useChatV2] Failed to skip single command:', error);
        }
    }, [markToolCallsSkippedLocally]);

    const approveSingleCommand = useCallback(async (callId: string) => {
        markToolCallsExecutingLocally([callId]);
        const currentPending = chatStore.getState().pendingActions;
        chatStore.setPendingActions(currentPending?.filter((action) => action.id !== callId) || null);
        try {
            await invoke('approve_single_command', { callId, approved: true });
        } catch (error) {
            console.error('[useChatV2] Failed to approve single command:', error);
        }
    }, [markToolCallsExecutingLocally]);

    const newConversation = useCallback(async () => {
        // Advance the epoch immediately so any in-flight dispatchToBackend awaiting
        // StateSnapshot aborts instead of sending into the newly created conversation.
        conversationEpochRef.current += 1;
        try {
            await BladeDispatcher.chat({
                type: 'NewConversation',
                payload: { model: chatStore.getState().selectedModelId },
            });
            resetStreamingState();
            firstDispatchRef.current = true;
            chatStore.setMessages([]);
            chatStore.setActiveTodos([]);
            chatStore.clearQueue();
            chatStore.setPendingActions(null);
            chatStore.setPendingApprovalRequest(null);
            chatStore.setWaitingForApproval(false);
        } catch (error) {
            console.error('[useChatV2] Failed to start new conversation:', error);
        }
    }, [resetStreamingState]);

    const undoTool = useCallback(async (toolCallId: string) => {
        try {
            await invoke<string[]>('undo_batch', { groupId: toolCallId });
        } catch (error) {
            console.error('[useChatV2] Failed to undo tool batch:', error);
        }
    }, []);

    const loadConversation = useCallback((messages: ChatMessage[]) => {
        resetStreamingState();
        firstDispatchRef.current = true;
        replaceMessagesPreservingImagePreviews(messages);
        chatStore.setActiveTodos([]);
        chatStore.clearQueue();
        chatStore.setPendingActions(null);
        chatStore.setPendingApprovalRequest(null);
        chatStore.setWaitingForApproval(false);
    }, [replaceMessagesPreservingImagePreviews, resetStreamingState]);

    const setConversation = useCallback((messages: ChatMessage[] | ((current: ChatMessage[]) => ChatMessage[])) => {
        if (typeof messages === 'function') {
            chatStore.updateMessages(messages);
            return;
        }
        replaceMessagesPreservingImagePreviews(messages);
    }, [replaceMessagesPreservingImagePreviews]);

    const setActiveTodos = useCallback((value: TodoItem[] | ((current: TodoItem[]) => TodoItem[])) => {
        if (typeof value === 'function') {
            chatStore.setActiveTodos(value(chatStore.getState().activeTodos));
            return;
        }
        chatStore.setActiveTodos(value);
    }, []);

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
