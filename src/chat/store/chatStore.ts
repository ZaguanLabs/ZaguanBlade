import { useCallback, useSyncExternalStore } from 'react';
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
    | 'preferredModelId'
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
    preferredModelId: string;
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

function sameStringArray(a: string[], b: string[]): boolean {
    if (a === b) return true;
    if (a.length !== b.length) return false;
    for (let i = 0; i < a.length; i += 1) {
        if (a[i] !== b[i]) return false;
    }
    return true;
}

function findModel(models: ModelInfo[], id: string): ModelInfo | undefined {
    if (!id) return undefined;
    const lower = id.toLowerCase();
    return models.find(model => model.id === id)
        ?? models.find(model => model.api_id === id)
        ?? models.find(model => model.id.toLowerCase() === lower)
        ?? models.find(model => model.api_id?.toLowerCase() === lower);
}

export class ChatStore {
    private allModels: ModelInfo[] = [];
    private hiddenLocalModels = new Set<string>();
    private state: ChatStoreSnapshot;
    private messagesById = new Map<string, ChatMessage>();
    private messageIndexById = new Map<string, number>();
    private toolCallOwnerById = new Map<string, string>();
    private fallbackKeys = new WeakMap<ChatMessage, string>();
    private nextFallbackKeyIndex = 0;
    private sliceListeners = new Map<ChatStoreSlice, Set<() => void>>();
    private messageListeners = new Map<string, Set<() => void>>();

    constructor(initial?: Partial<ChatStoreSnapshot>) {
        this.state = {
            messages: initial?.messages ?? [],
            messageOrder: initial?.messageOrder ?? [],
            loading: initial?.loading ?? false,
            error: initial?.error ?? null,
            models: [],
            selectedModelId: '',
            preferredModelId: initial?.preferredModelId ?? initial?.selectedModelId ?? '',
            chatMode: initial?.chatMode ?? 'code',
            pendingActions: initial?.pendingActions ?? null,
            pendingApprovalRequest: initial?.pendingApprovalRequest ?? null,
            waitingForApproval: initial?.waitingForApproval ?? false,
            toolActivity: initial?.toolActivity ?? null,
            activeTodos: initial?.activeTodos ?? [],
            messageQueue: initial?.messageQueue ?? [],
        };
        if (initial?.models) this.setModels(initial.models);
        if (this.state.messages.length > 0) {
            this.state.messageOrder = this.rebuildIndices(this.state.messages);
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

    private getMessageKey(message: ChatMessage): string {
        if (message.id) {
            return message.id;
        }
        let fallback = this.fallbackKeys.get(message);
        if (!fallback) {
            fallback = `${message.role}-${this.nextFallbackKeyIndex++}`;
            this.fallbackKeys.set(message, fallback);
        }
        return fallback;
    }

    private rebuildIndices(messages: ChatMessage[]): string[] {
        const nextOrder: string[] = new Array(messages.length);
        const nextById = new Map<string, ChatMessage>();
        const nextIndexById = new Map<string, number>();
        const nextToolOwner = new Map<string, string>();

        for (let i = 0; i < messages.length; i += 1) {
            const msg = messages[i];
            const key = this.getMessageKey(msg);
            nextOrder[i] = key;
            nextById.set(key, msg);
            nextIndexById.set(key, i);
            if (msg.tool_calls) {
                for (let j = 0; j < msg.tool_calls.length; j += 1) {
                    nextToolOwner.set(msg.tool_calls[j].id, key);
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
        // A renamed row or removed tool needs the same reconciliation as a
        // history replacement. Ordinary deltas keep both indices intact.
        // Preserve an anonymous row's assigned fallback key across in-place updates
        // when `id` remains absent, while still reconciling explicit ID changes.
        if (!next.id && !current.id && !this.fallbackKeys.has(next)) {
            this.fallbackKeys.set(next, id);
        }
        const toolsChanged = next.tool_calls !== current.tool_calls;
        if (this.getMessageKey(next) !== id || (toolsChanged && current.tool_calls?.some(
            (tool, i) => tool.id !== next.tool_calls?.[i]?.id,
        ))) {
            this.setMessages(nextMessages);
            return true;
        }

        this.state = { ...this.state, messages: nextMessages };
        this.messagesById.set(id, next);
        if (toolsChanged && next.tool_calls) {
            for (let i = current.tool_calls?.length ?? 0; i < next.tool_calls.length; i += 1) {
                this.toolCallOwnerById.set(next.tool_calls[i].id, id);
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

    setModels(models: ModelInfo[], hiddenLocalModels: string[] = []): void {
        this.allModels = models;
        this.hiddenLocalModels = new Set(hiddenLocalModels);
        this.setSelectedModelId(this.state.preferredModelId);
    }

    setSelectedModelId(preferredId: string): void {
        const previous = this.state;
        const preferred = findModel(this.allModels, preferredId);
        const models = this.hiddenLocalModels.size === 0 ? this.allModels : this.allModels.filter(model =>
            model === preferred
            || (model.provider !== 'ollama' && model.provider !== 'openai-compat')
            || !this.hiddenLocalModels.has(model.id),
        );
        // A saved choice can arrive before discovery. Keep it for autosave, but
        // never warm up or send a request with an unverified ID.
        const preferredModelId = preferred?.id ?? (models.length ? '' : preferredId);
        const current = preferredId ? undefined : models.find(model => model.id === previous.selectedModelId);
        const selectedModelId = preferred?.id ?? current?.id ?? models[0]?.id ?? '';
        this.state = { ...previous, models, selectedModelId, preferredModelId };
        if (previous.models !== models) this.notifySlice('models');
        if (previous.selectedModelId !== selectedModelId) this.notifySlice('selectedModelId');
        if (previous.preferredModelId !== preferredModelId) this.notifySlice('preferredModelId');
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

// React resubscribes whenever the subscribe function changes identity.
// Share the slice callbacks across renders and scope row callbacks to their ID.
function createSliceHook<K extends ChatStoreSlice>(key: K) {
    const subscribe = (notify: () => void) => chatStore.subscribeSlice(key, notify);
    const getSnapshot = () => chatStore.getState()[key];
    return function useChatSlice(): ChatStoreSnapshot[K] {
        return useSyncExternalStore(subscribe, getSnapshot);
    };
}

export function useChatMessage(id: string): ChatMessage | undefined {
    const subscribe = useCallback((notify: () => void) => chatStore.subscribeMessage(id, notify), [id]);
    return useSyncExternalStore(subscribe, () => chatStore.getMessageById(id));
}

export const useChatMessageOrder = createSliceHook('messageOrder');
export const useChatMessages = createSliceHook('messages');
export const useChatLoading = createSliceHook('loading');
export const useChatError = createSliceHook('error');
export const useChatModels = createSliceHook('models');
export const useChatSelectedModelId = createSliceHook('selectedModelId');
export const useChatPreferredModelId = createSliceHook('preferredModelId');
export const useChatMode = createSliceHook('chatMode');
export const useChatPendingActions = createSliceHook('pendingActions');
export const useChatPendingApprovalRequest = createSliceHook('pendingApprovalRequest');
export const useChatToolActivity = createSliceHook('toolActivity');
export const useChatActiveTodos = createSliceHook('activeTodos');
export const useChatMessageQueue = createSliceHook('messageQueue');
