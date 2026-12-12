import { useSyncExternalStore } from 'react';
import type {
    ChatMessage,
    ChatMode,
    HookApprovalRequest,
    ModelInfo,
    QueuedRequest,
    ToolActivityState,
} from '../../types/chat';
import type { StructuredAction, TodoItem } from '../../types/events';

export type ChatStoreSlice =
    | 'messageOrder'
    | 'messages'
    | 'loading'
    | 'error'
    | 'models'
    | 'selectedModelId'
    | 'chatMode'
    | 'pendingActions'
    | 'pendingApprovalRequest'
    | 'waitingForApproval'
    | 'toolActivity'
    | 'activeTodos'
    | 'messageQueue';

export interface ChatStoreSnapshot {
    messages: ChatMessage[];
    messageOrder: string[];
    loading: boolean;
    error: string | null;
    models: ModelInfo[];
    selectedModelId: string;
    chatMode: ChatMode;
    pendingActions: StructuredAction[] | null;
    pendingApprovalRequest: HookApprovalRequest | null;
    waitingForApproval: boolean;
    toolActivity: ToolActivityState | null;
    activeTodos: TodoItem[];
    messageQueue: QueuedRequest[];
}

function areToolActivitiesEqual(a: ToolActivityState | null, b: ToolActivityState | null): boolean {
    if (a === b) return true;
    if (!a || !b) return false;
    return a.toolName === b.toolName
        && a.filePath === b.filePath
        && a.action === b.action
        && a.toolCallId === b.toolCallId
        && a.chunkCount === b.chunkCount
        && a.startedAt === b.startedAt
        && a.lastChunkAt === b.lastChunkAt;
}

function getMessageKey(message: ChatMessage, index: number): string {
    return message.id || `${message.role}-${index}`;
}

function sameStringArray(a: string[], b: string[]): boolean {
    if (a === b) return true;
    if (a.length !== b.length) return false;
    for (let i = 0; i < a.length; i += 1) {
        if (a[i] !== b[i]) return false;
    }
    return true;
}

export class ChatStore {
    private state: ChatStoreSnapshot;
    private messagesById = new Map<string, ChatMessage>();
    private messageIndexById = new Map<string, number>();
    private toolCallOwnerById = new Map<string, string>();
    private sliceListeners = new Map<ChatStoreSlice, Set<() => void>>();
    private messageListeners = new Map<string, Set<() => void>>();

    constructor(initial?: Partial<ChatStoreSnapshot>) {
        this.state = {
            messages: initial?.messages ?? [],
            messageOrder: initial?.messageOrder ?? [],
            loading: initial?.loading ?? false,
            error: initial?.error ?? null,
            models: initial?.models ?? [],
            selectedModelId: initial?.selectedModelId ?? 'anthropic/claude-sonnet-4-5-20250929',
            chatMode: initial?.chatMode ?? 'code',
            pendingActions: initial?.pendingActions ?? null,
            pendingApprovalRequest: initial?.pendingApprovalRequest ?? null,
            waitingForApproval: initial?.waitingForApproval ?? false,
            toolActivity: initial?.toolActivity ?? null,
            activeTodos: initial?.activeTodos ?? [],
            messageQueue: initial?.messageQueue ?? [],
        };
        if (this.state.messages.length > 0) {
            this.rebuildIndices(this.state.messages);
        }
    }

    getState(): ChatStoreSnapshot {
        return this.state;
    }

    getMessageById(id: string): ChatMessage | undefined {
        return this.messagesById.get(id);
    }

    getMessageIndexById(id: string): number {
        return this.messageIndexById.get(id) ?? -1;
    }

    getToolCallOwnerMessageId(toolCallId: string): string | undefined {
        return this.toolCallOwnerById.get(toolCallId);
    }

    subscribeSlice(slice: ChatStoreSlice, listener: () => void): () => void {
        let listeners = this.sliceListeners.get(slice);
        if (!listeners) {
            listeners = new Set();
            this.sliceListeners.set(slice, listeners);
        }
        listeners.add(listener);
        return () => {
            listeners?.delete(listener);
            if (listeners && listeners.size === 0) {
                this.sliceListeners.delete(slice);
            }
        };
    }

    subscribeMessage(id: string, listener: () => void): () => void {
        let listeners = this.messageListeners.get(id);
        if (!listeners) {
            listeners = new Set();
            this.messageListeners.set(id, listeners);
        }
        listeners.add(listener);
        return () => {
            listeners?.delete(listener);
            if (listeners && listeners.size === 0) {
                this.messageListeners.delete(id);
            }
        };
    }

    private notifySlice(slice: ChatStoreSlice): void {
        const listeners = this.sliceListeners.get(slice);
        if (!listeners) return;
        for (const listener of listeners) {
            listener();
        }
    }

    private notifyMessage(id: string): void {
        const listeners = this.messageListeners.get(id);
        if (!listeners) return;
        for (const listener of listeners) {
            listener();
        }
    }

    private rebuildIndices(messages: ChatMessage[]): string[] {
        const nextOrder: string[] = new Array(messages.length);
        const nextById = new Map<string, ChatMessage>();
        const nextIndexById = new Map<string, number>();
        const nextToolOwner = new Map<string, string>();

        for (let i = 0; i < messages.length; i += 1) {
            const msg = messages[i];
            const key = getMessageKey(msg, i);
            nextOrder[i] = key;
            nextById.set(key, msg);
            nextIndexById.set(key, i);
            if (msg.tool_calls && msg.id) {
                for (let j = 0; j < msg.tool_calls.length; j += 1) {
                    nextToolOwner.set(msg.tool_calls[j].id, msg.id);
                }
            }
        }

        this.messagesById = nextById;
        this.messageIndexById = nextIndexById;
        this.toolCallOwnerById = nextToolOwner;
        return nextOrder;
    }

    /**
     * Fast path for streaming updates to a single existing message.
     * Mutates only that message entry and notifies ONLY listeners for `id`
     * (plus explicit full-`messages` listeners), leaving `messageOrder`
     * untouched so the message list, viewport, panel, composer, and sibling
     * rows do ZERO React work.
     */
    updateMessageById(id: string, updater: (current: ChatMessage) => ChatMessage): boolean {
        const index = this.messageIndexById.get(id);
        if (index === undefined) {
            return false;
        }
        const current = this.state.messages[index];
        if (!current) {
            return false;
        }
        const next = updater(current);
        if (next === current) {
            return false;
        }

        const nextMessages = this.state.messages.slice();
        nextMessages[index] = next;
        this.state = {
            ...this.state,
            messages: nextMessages,
        };
        this.messagesById.set(id, next);
        if (next.tool_calls && next.id) {
            for (let i = 0; i < next.tool_calls.length; i += 1) {
                this.toolCallOwnerById.set(next.tool_calls[i].id, next.id);
            }
        }

        this.notifyMessage(id);
        this.notifySlice('messages');
        return true;
    }

    setMessages(nextMessages: ChatMessage[]): void {
        if (nextMessages === this.state.messages) {
            return;
        }

        const previousById = this.messagesById;
        const previousOrder = this.state.messageOrder;
        const nextOrder = this.rebuildIndices(nextMessages);
        const orderChanged = !sameStringArray(previousOrder, nextOrder);

        const changedIds = new Set<string>();
        for (const [id, msg] of this.messagesById) {
            if (previousById.get(id) !== msg) {
                changedIds.add(id);
            }
        }
        if (orderChanged) {
            for (const id of previousById.keys()) {
                if (!this.messagesById.has(id)) {
                    changedIds.add(id);
                }
            }
        }

        this.state = {
            ...this.state,
            messages: nextMessages,
            messageOrder: orderChanged ? nextOrder : previousOrder,
        };

        for (const id of changedIds) {
            this.notifyMessage(id);
        }
        if (orderChanged) {
            this.notifySlice('messageOrder');
        }
        this.notifySlice('messages');
    }

    updateMessages(updater: (messages: ChatMessage[]) => ChatMessage[]): void {
        const nextMessages = updater(this.state.messages);
        if (nextMessages === this.state.messages) {
            return;
        }
        this.setMessages(nextMessages);
    }

    setLoading(loading: boolean): void {
        if (this.state.loading === loading) return;
        this.state = { ...this.state, loading };
        this.notifySlice('loading');
    }

    setError(error: string | null): void {
        if (this.state.error === error) return;
        this.state = { ...this.state, error };
        this.notifySlice('error');
    }

    setModels(models: ModelInfo[]): void {
        if (this.state.models === models) return;
        this.state = { ...this.state, models };
        this.notifySlice('models');
    }

    setSelectedModelId(selectedModelId: string): void {
        if (this.state.selectedModelId === selectedModelId) return;
        this.state = { ...this.state, selectedModelId };
        this.notifySlice('selectedModelId');
    }

    setChatMode(chatMode: ChatMode): void {
        if (this.state.chatMode === chatMode) return;
        this.state = { ...this.state, chatMode };
        this.notifySlice('chatMode');
    }

    setPendingActions(pendingActions: StructuredAction[] | null): void {
        if (this.state.pendingActions === pendingActions) return;
        this.state = { ...this.state, pendingActions };
        this.notifySlice('pendingActions');
    }

    setPendingApprovalRequest(pendingApprovalRequest: HookApprovalRequest | null): void {
        if (this.state.pendingApprovalRequest === pendingApprovalRequest) return;
        this.state = { ...this.state, pendingApprovalRequest };
        this.notifySlice('pendingApprovalRequest');
    }

    setWaitingForApproval(waitingForApproval: boolean): void {
        if (this.state.waitingForApproval === waitingForApproval) return;
        this.state = { ...this.state, waitingForApproval };
        this.notifySlice('waitingForApproval');
    }

    setToolActivity(toolActivity: ToolActivityState | null): void {
        if (areToolActivitiesEqual(this.state.toolActivity, toolActivity)) return;
        this.state = { ...this.state, toolActivity };
        this.notifySlice('toolActivity');
    }

    setActiveTodos(activeTodos: TodoItem[]): void {
        if (this.state.activeTodos === activeTodos) return;
        this.state = { ...this.state, activeTodos };
        this.notifySlice('activeTodos');
    }

    enqueueRequest(request: QueuedRequest): void {
        this.state = { ...this.state, messageQueue: [...this.state.messageQueue, request] };
        this.notifySlice('messageQueue');
    }

    shiftQueue(): void {
        if (this.state.messageQueue.length === 0) return;
        this.state = { ...this.state, messageQueue: this.state.messageQueue.slice(1) };
        this.notifySlice('messageQueue');
    }

    deleteQueuedRequest(index: number): void {
        if (index < 0 || index >= this.state.messageQueue.length) return;
        this.state = {
            ...this.state,
            messageQueue: this.state.messageQueue.filter((_, i) => i !== index),
        };
        this.notifySlice('messageQueue');
    }

    clearQueue(): void {
        if (this.state.messageQueue.length === 0) return;
        this.state = { ...this.state, messageQueue: [] };
        this.notifySlice('messageQueue');
    }
}

export const chatStore = new ChatStore();

export function useChatMessageOrder(): string[] {
    return useSyncExternalStore(
        (cb) => chatStore.subscribeSlice('messageOrder', cb),
        () => chatStore.getState().messageOrder,
    );
}

export function useChatMessage(id: string): ChatMessage | undefined {
    return useSyncExternalStore(
        (cb) => chatStore.subscribeMessage(id, cb),
        () => chatStore.getMessageById(id),
    );
}

export function useChatMessages(): ChatMessage[] {
    return useSyncExternalStore(
        (cb) => chatStore.subscribeSlice('messages', cb),
        () => chatStore.getState().messages,
    );
}

export function useChatLoading(): boolean {
    return useSyncExternalStore(
        (cb) => chatStore.subscribeSlice('loading', cb),
        () => chatStore.getState().loading,
    );
}

export function useChatError(): string | null {
    return useSyncExternalStore(
        (cb) => chatStore.subscribeSlice('error', cb),
        () => chatStore.getState().error,
    );
}

export function useChatModels(): ModelInfo[] {
    return useSyncExternalStore(
        (cb) => chatStore.subscribeSlice('models', cb),
        () => chatStore.getState().models,
    );
}

export function useChatSelectedModelId(): string {
    return useSyncExternalStore(
        (cb) => chatStore.subscribeSlice('selectedModelId', cb),
        () => chatStore.getState().selectedModelId,
    );
}

export function useChatMode(): ChatMode {
    return useSyncExternalStore(
        (cb) => chatStore.subscribeSlice('chatMode', cb),
        () => chatStore.getState().chatMode,
    );
}

export function useChatPendingActions(): StructuredAction[] | null {
    return useSyncExternalStore(
        (cb) => chatStore.subscribeSlice('pendingActions', cb),
        () => chatStore.getState().pendingActions,
    );
}

export function useChatPendingApprovalRequest(): HookApprovalRequest | null {
    return useSyncExternalStore(
        (cb) => chatStore.subscribeSlice('pendingApprovalRequest', cb),
        () => chatStore.getState().pendingApprovalRequest,
    );
}

export function useChatToolActivity(): ToolActivityState | null {
    return useSyncExternalStore(
        (cb) => chatStore.subscribeSlice('toolActivity', cb),
        () => chatStore.getState().toolActivity,
    );
}

export function useChatActiveTodos(): TodoItem[] {
    return useSyncExternalStore(
        (cb) => chatStore.subscribeSlice('activeTodos', cb),
        () => chatStore.getState().activeTodos,
    );
}

export function useChatMessageQueue(): QueuedRequest[] {
    return useSyncExternalStore(
        (cb) => chatStore.subscribeSlice('messageQueue', cb),
        () => chatStore.getState().messageQueue,
    );
}
