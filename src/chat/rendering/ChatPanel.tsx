import { McpTurnPanel } from '../../components/McpTurnPanel';
import { McpChatNotice } from '../../components/McpChatNotice';
import { AcpAgentMenu } from '../../components/AcpAgentMenu';
import { AcpStoredNotice } from '../../components/AcpStoredNotice';
import { AcpStoredTranscript } from '../../components/AcpConversation';
import { storedTurns } from '../../utils/acpConversation';
import { AcpConversationView } from '../../components/AcpConversation';
import { useAcpConversation } from '../../hooks/useAcpConversation';
import React, { useCallback, useEffect, useMemo, useState } from 'react';
import { listenSafe } from '../../services/tauriEvents';
import { useTranslation } from 'react-i18next';
import type { ChatMessage as ChatMessageType, ChatMode, ComposerMention, ImageAttachment, QueuedRequest, ResourceAttachment } from '../../types/chat';
import type { UncommittedChange } from '../../types/uncommitted';
import { GlobalChangeActions } from '../../components/editor/GlobalChangeActions';
import { HistoryTab } from '../../components/HistoryTab';
import { Composer } from '../composer/Composer';
import { useHistory } from '../../hooks/useHistory';
import { useCommandExecution } from '../../hooks/useCommandExecution';
import { ChatHeader } from './ChatHeader';
import { ChatViewport } from './ChatViewport';
import { QueueStrip } from './QueueStrip';
import { TaskStrip } from './TaskStrip';
import {
    chatStore,
    useChatActiveTodos,
    useChatError,
    useChatLoading,
    useChatMessage,
    useChatMessageOrder,
    useChatMessageQueue,
    useChatMessages,
    useChatMode,
    useChatModels,
    useChatSelectedModelId,
} from '../store/chatStore';

interface ResearchProgress {
    message: string;
    stage: string;
    percent: number;
    isActive: boolean;
}

interface ChatPanelProps {
    sendMessage: (text: string, attachments?: ImageAttachment[], mentions?: ComposerMention[], mode?: ChatMode, resources?: ResourceAttachment[]) => void;
    stopGeneration: () => void;
    setSelectedModelId: (modelId: string) => void;
    setChatMode: (mode: ChatMode) => void;
    approveToolDecision: (decision: string) => void;
    respondToApprovalRequest: (approved: boolean) => void;
    approveSingleCommand: (callId: string) => void;
    skipSingleCommand: (callId: string) => void;
    projectId: string;
    onLoadConversation: (messages: ChatMessageType[]) => void;
    onPrependConversation: (messages: ChatMessageType[]) => void;
    researchProgress?: ResearchProgress | null;
    onNewConversation: () => void;
    onUndoTool: (toolCallId: string) => void;
    onOpenFile: (path: string) => void;
    workspaceRoot?: string | null;
    uncommittedChanges: UncommittedChange[];
    onAcceptAllChanges: () => void;
    onRejectAllChanges: () => void;
    deleteQueuedRequest: (index: number) => void;
    editLastUserMessage: () => Promise<QueuedRequest | null>;
    onImplementPlan: (planText: string) => void;
}

type CloudErrorRecovery = {
    messageKey: string;
    primaryLabelKey: string;
    primaryHref: string;
};

function classifyCloudError(error: string | null): CloudErrorRecovery | null {
    if (!error) {
        return null;
    }

    const lower = error.toLowerCase();
    const normalized = lower.replace(/[_-]/g, ' ');
    const mentionsCredits = normalized.includes('credit') || lower.includes('insufficient_credits');
    const isCreditFailure = lower.includes('insufficient_credits')
        || normalized.includes('insufficient credits')
        || (mentionsCredits && (
            normalized.includes('exhaust')
            || normalized.includes('balance')
            || normalized.includes('not enough')
            || normalized.includes('402')
        ));

    if (isCreditFailure) {
        return {
            messageKey: 'chat.cloudError.credits',
            primaryLabelKey: 'chat.cloudError.buyCredits',
            primaryHref: 'https://zaguanai.com/dashboard/usage',
        };
    }

    const isAccountFailure = normalized.includes('invalid api key')
        || normalized.includes('api key has expired')
        || normalized.includes('revoked')
        || normalized.includes('subscription')
        || normalized.includes('unauthorized')
        || normalized.includes('401')
        || normalized.includes('ps live')
        || normalized.includes('ps test');

    if (isAccountFailure) {
        return {
            messageKey: 'chat.cloudError.account',
            primaryLabelKey: 'chat.cloudError.manageAccount',
            primaryHref: 'https://zaguanai.com/dashboard',
        };
    }

    return null;
}

function getPlanTextFromMessage(message: ChatMessageType): string | null {
    const content = message.content?.trim();
    if (content) {
        return content;
    }

    const blockText = (message.blocks || [])
        .filter((block): block is Extract<typeof block, { type: 'text' }> => block.type === 'text')
        .map((block) => block.content.trim())
        .filter(Boolean)
        .join('\n\n')
        .trim();
    if (blockText) {
        return blockText;
    }

    if (message.planSummary?.todos?.length) {
        return message.planSummary.todos
            .map((todo, index) => `${index + 1}. ${todo.content}`)
            .join('\n');
    }

    return null;
}

const ChatMcpNoticeIsland = React.memo<{ workspaceRoot?: string | null }>(({ workspaceRoot }) => {
    const models = useChatModels();
    const selectedModelId = useChatSelectedModelId();
    const provider = useMemo(
        () => models.find((model) => model.id === selectedModelId || model.api_id === selectedModelId)?.provider,
        [models, selectedModelId],
    );
    return <McpChatNotice workspaceRoot={workspaceRoot} provider={provider} />;
});
ChatMcpNoticeIsland.displayName = 'ChatMcpNoticeIsland';

const AcpStoredTranscriptIsland = React.memo<{
    hasOlder: boolean;
    loadingOlder: boolean;
    onLoadOlder: () => void;
    onOpenFile: (path: string) => void;
}>(({ hasOlder, loadingOlder, onLoadOlder, onOpenFile }) => {
    const messages = useChatMessages();
    const turns = useMemo(() => storedTurns(messages), [messages]);
    return (
        <AcpStoredTranscript
            turns={turns}
            hasOlder={hasOlder}
            loadingOlder={loadingOlder}
            onLoadOlder={onLoadOlder}
            onOpenFile={onOpenFile}
        />
    );
});
AcpStoredTranscriptIsland.displayName = 'AcpStoredTranscriptIsland';

const ChatTaskStripIsland = React.memo(() => {
    const activeTodos = useChatActiveTodos();
    return <TaskStrip todos={activeTodos} />;
});
ChatTaskStripIsland.displayName = 'ChatTaskStripIsland';

const ChatQueueStripIsland = React.memo<{
    onEditQueuedRequest: (request: QueuedRequest, index: number) => void;
    onDeleteRequest: (index: number) => void;
}>(({ onEditQueuedRequest, onDeleteRequest }) => {
    const queuedRequests = useChatMessageQueue();
    const handleEdit = useCallback((index: number) => {
        const request = queuedRequests[index];
        if (request) {
            onEditQueuedRequest(request, index);
        }
    }, [onEditQueuedRequest, queuedRequests]);

    return (
        <QueueStrip
            requests={queuedRequests}
            onEditRequest={handleEdit}
            onDeleteRequest={onDeleteRequest}
        />
    );
});
ChatQueueStripIsland.displayName = 'ChatQueueStripIsland';

const ChatErrorBannerIsland = React.memo<{ onOpenLocalAiSettings: () => void }>(({ onOpenLocalAiSettings }) => {
    const { t } = useTranslation();
    const error = useChatError();
    const cloudErrorRecovery = useMemo(() => classifyCloudError(error), [error]);

    if (!error) {
        return null;
    }

    return (
        <div className="px-3 pt-2">
            <div
                role="alert"
                className="flex flex-col gap-2 rounded-[calc(var(--panel-radius)*0.65)] border border-[color-mix(in_srgb,var(--state-danger)_34%,transparent)] bg-[color-mix(in_srgb,var(--state-danger)_8%,var(--bg-surface))] px-3 py-2 text-xs shadow-(--shadow-sm)"
            >
                <div className="min-w-0">
                    <div className="mb-1 text-[11px] font-semibold uppercase tracking-[0.14em] text-(--state-danger)">
                        {t('chat.cloudError.title')}
                    </div>
                    <p className="m-0 break-words text-(--fg-secondary)">{error}</p>
                </div>
                {cloudErrorRecovery && (
                    <div className="flex flex-col gap-2 border-t border-[color-mix(in_srgb,var(--state-danger)_24%,transparent)] pt-2 sm:flex-row sm:items-center sm:justify-between">
                        <p className="m-0 min-w-0 text-(--fg-primary)">
                            {t(cloudErrorRecovery.messageKey)}
                        </p>
                        <div className="flex flex-wrap items-center gap-2">
                            <a
                                href={cloudErrorRecovery.primaryHref}
                                target="_blank"
                                rel="noreferrer"
                                className="inline-flex h-7 items-center rounded-[calc(var(--panel-radius)*0.45)] bg-(--accent-ai) px-2.5 text-[11px] font-semibold text-(--fg-bright) transition-[filter] hover:brightness-110"
                            >
                                {t(cloudErrorRecovery.primaryLabelKey)}
                            </a>
                            <button
                                type="button"
                                onClick={onOpenLocalAiSettings}
                                className="inline-flex h-7 items-center rounded-[calc(var(--panel-radius)*0.45)] border border-(--border-subtle) bg-(--bg-app)/70 px-2.5 text-[11px] font-medium text-(--fg-secondary) transition-colors hover:bg-(--bg-surface-hover) hover:text-(--fg-primary)"
                            >
                                {t('chat.cloudError.useLocalAi')}
                            </button>
                        </div>
                    </div>
                )}
            </div>
        </div>
    );
});
ChatErrorBannerIsland.displayName = 'ChatErrorBannerIsland';

const ImplementPlanBarInner = React.memo<{
    lastAssistantId: string;
    onImplementPlan: (planText: string) => void;
}>(({ lastAssistantId, onImplementPlan }) => {
    const { t } = useTranslation();
    const loading = useChatLoading();
    const models = useChatModels();
    const lastAssistant = useChatMessage(lastAssistantId);
    const canUseAi = models.length > 0;

    const latestPlanText = useMemo(() => {
        if (lastAssistant) {
            const direct = getPlanTextFromMessage(lastAssistant);
            if (direct) {
                return direct;
            }
        }
        const messages = chatStore.getState().messages;
        for (let idx = messages.length - 1; idx >= 0; idx -= 1) {
            if (messages[idx].role !== 'Assistant') continue;
            const planText = getPlanTextFromMessage(messages[idx]);
            if (planText) return planText;
        }
        return null;
    }, [lastAssistant]);

    const handleImplementPlan = useCallback(() => {
        if (!latestPlanText) return;
        onImplementPlan(latestPlanText);
    }, [latestPlanText, onImplementPlan]);

    if (!latestPlanText) {
        return null;
    }

    return (
        <div className="px-3 pb-1 pt-2">
            <div className="flex justify-end">
                <button
                    type="button"
                    onClick={handleImplementPlan}
                    disabled={loading || !canUseAi}
                    className="inline-flex items-center rounded-[calc(var(--panel-radius)*0.45)] border border-(--accent-mention)/30 bg-[color-mix(in_srgb,var(--accent-mention)_12%,transparent)] px-3 py-1.5 text-[11px] font-semibold uppercase tracking-[0.14em] text-(--accent-mention) transition-colors hover:border-(--accent-mention)/50 hover:bg-[color-mix(in_srgb,var(--accent-mention)_20%,transparent)] disabled:cursor-not-allowed disabled:opacity-40"
                >
                    {t('chat.implement')}
                </button>
            </div>
        </div>
    );
});
ImplementPlanBarInner.displayName = 'ImplementPlanBarInner';

const ChatImplementPlanIsland = React.memo<{ onImplementPlan: (planText: string) => void }>(({ onImplementPlan }) => {
    const chatMode = useChatMode();
    const messageOrder = useChatMessageOrder();
    const lastAssistantId = useMemo(() => {
        if (chatMode !== 'planning') {
            return null;
        }
        for (let i = messageOrder.length - 1; i >= 0; i -= 1) {
            const id = messageOrder[i];
            if (chatStore.getMessageById(id)?.role === 'Assistant') {
                return id;
            }
        }
        return null;
    }, [chatMode, messageOrder]);

    if (chatMode !== 'planning' || !lastAssistantId) {
        return null;
    }

    return <ImplementPlanBarInner lastAssistantId={lastAssistantId} onImplementPlan={onImplementPlan} />;
});
ChatImplementPlanIsland.displayName = 'ChatImplementPlanIsland';

const ChatComposerIsland = React.memo<{
    onSend: ChatPanelProps['sendMessage'];
    onStop: () => void;
    setSelectedModelId: (modelId: string) => void;
    setChatMode: (mode: ChatMode) => void;
    prefillRequest: QueuedRequest | null;
    onPrefillConsumed: () => void;
    terminalSnippet: { id: number; text: string } | null;
    onTerminalSnippetConsumed: () => void;
}>(({ onSend, onStop, setSelectedModelId, setChatMode, prefillRequest, onPrefillConsumed, terminalSnippet, onTerminalSnippetConsumed }) => {
    const loading = useChatLoading();
    const models = useChatModels();
    const selectedModelId = useChatSelectedModelId();
    const chatMode = useChatMode();
    const canUseAi = models.length > 0;

    return (
        <Composer
            onSend={onSend}
            onStop={onStop}
            loading={loading}
            models={models}
            selectedModelId={selectedModelId}
            setSelectedModelId={setSelectedModelId}
            chatMode={chatMode}
            setChatMode={setChatMode}
            disabled={!canUseAi}
            prefillRequest={prefillRequest}
            onPrefillConsumed={onPrefillConsumed}
            terminalSnippet={terminalSnippet}
            onTerminalSnippetConsumed={onTerminalSnippetConsumed}
        />
    );
});
ChatComposerIsland.displayName = 'ChatComposerIsland';

const ChatPanelComponent: React.FC<ChatPanelProps> = ({
    sendMessage,
    stopGeneration,
    setSelectedModelId,
    setChatMode,
    approveToolDecision,
    approveSingleCommand,
    skipSingleCommand,
    respondToApprovalRequest,
    projectId,
    onLoadConversation,
    onPrependConversation,
    researchProgress,
    onNewConversation,
    onUndoTool,
    onOpenFile,
    workspaceRoot,
    uncommittedChanges,
    onAcceptAllChanges,
    onRejectAllChanges,
    deleteQueuedRequest,
    editLastUserMessage,
    onImplementPlan,
}) => {
    const [activeTab, setActiveTab] = useState<'chat' | 'history'>('chat');
    const [composerPrefill, setComposerPrefill] = useState<QueuedRequest | null>(null);
    const [terminalSnippet, setTerminalSnippet] = useState<{ id: number; text: string } | null>(null);

    useEffect(() => {
        return listenSafe<{ text?: string }>('terminal-to-chat', (event) => {
            const raw = event.payload?.text?.trim();
            if (!raw) return;
            setActiveTab('chat');
            setTerminalSnippet({ id: Date.now() + Math.random(), text: raw });
        });
    }, []);
    const {
        loadConversation,
        loadOlderMessages,
        resetPagination,
        initializePagination,
        hasOlderMessages,
        loadingOlderMessages,
    } = useHistory();
    const { stopCommandExecution } = useCommandExecution();
    const agent = useAcpConversation();
    const { detach: detachAgent, attach: attachAgent, sync: syncAgent } = agent;

    useEffect(() => {
        resetPagination();
        void initializePagination();
        void syncAgent();
    }, [initializePagination, projectId, resetPagination, syncAgent, workspaceRoot]);

    const loadOlder = useCallback(async () => {
        const olderMessages = await loadOlderMessages();
        if (olderMessages.length > 0) {
            onPrependConversation(olderMessages);
        }
    }, [loadOlderMessages, onPrependConversation]);

    const handleLoadOlderSync = useCallback(() => {
        void loadOlder();
    }, [loadOlder]);

    const handleNewConversation = useCallback(() => {
        resetPagination();
        detachAgent();
        onNewConversation();
        setActiveTab('chat');
    }, [detachAgent, onNewConversation, resetPagination]);

    const handleAgentStarted = useCallback((status: Parameters<typeof attachAgent>[0]) => {
        resetPagination();
        attachAgent(status);
        onLoadConversation([]);
        setActiveTab('chat');
    }, [attachAgent, onLoadConversation, resetPagination]);

    const handleAgentReconnected = useCallback((status: Parameters<typeof attachAgent>[0]) => {
        attachAgent(status, storedTurns(chatStore.getState().messages));
        setActiveTab('chat');
    }, [attachAgent]);

    const openLocalAiSettings = useCallback(() => {
        document.dispatchEvent(new CustomEvent('open-settings', { detail: { section: 'localai' } }));
    }, []);

    const handleEditQueuedRequest = useCallback((request: QueuedRequest, index: number) => {
        setComposerPrefill(request);
        deleteQueuedRequest(index);
    }, [deleteQueuedRequest]);

    const handleEditLastUserMessage = useCallback(async () => {
        const request = await editLastUserMessage();
        if (request) {
            setComposerPrefill(request);
        }
        return request;
    }, [editLastUserMessage]);

    const handleApproveCommand = useCallback(() => approveToolDecision('approve_once'), [approveToolDecision]);
    const handleSkipCommand = useCallback(() => approveToolDecision('reject'), [approveToolDecision]);
    const handleApproveApprovalRequest = useCallback(() => respondToApprovalRequest(true), [respondToApprovalRequest]);
    const handleDenyApprovalRequest = useCallback(() => respondToApprovalRequest(false), [respondToApprovalRequest]);
    const handlePrefillConsumed = useCallback(() => setComposerPrefill(null), []);
    const handleTerminalSnippetConsumed = useCallback(() => setTerminalSnippet(null), []);

    const headerActions = useMemo(
        () => <AcpAgentMenu workspaceRoot={workspaceRoot} onStarted={handleAgentStarted} />,
        [handleAgentStarted, workspaceRoot],
    );

    const handleSelectConversation = useCallback(async (sessionId: string) => {
        const conversationMessages = await loadConversation(sessionId);
        onLoadConversation(conversationMessages);
        await syncAgent();
        setActiveTab('chat');
    }, [loadConversation, onLoadConversation, syncAgent]);

    return (
        <div
            className="flex h-full flex-col bg-(--bg-app) font-sans text-(--fg-primary)"
            data-font-zoom-scope="chat"
            style={{ '--markdown-font-size': 'var(--chat-content-font-size, 13px)' } as React.CSSProperties}
        >
            <ChatHeader
                activeTab={activeTab}
                onTabChange={setActiveTab}
                onNewConversation={handleNewConversation}
                actions={headerActions}
            />

            {activeTab === 'chat' && !agent.chat && !agent.storedOwner && (
                <ChatMcpNoticeIsland workspaceRoot={workspaceRoot} />
            )}
            {activeTab === 'chat' && !agent.chat && <McpTurnPanel workspaceRoot={workspaceRoot} />}

            {activeTab === 'chat' && agent.chat ? (
                <AcpConversationView
                    key={agent.chat.status.conversation_id}
                    chat={agent.chat}
                    busy={agent.busy}
                    error={agent.error}
                    signIn={agent.signIn}
                    send={(text, images) => void agent.send(text, images)}
                    cancel={() => void agent.cancel()}
                    answer={(requestId, optionId) => void agent.answer(requestId, optionId)}
                    answerElicitation={(requestId, choice, content) => void agent.answerElicitation(requestId, choice, content)}
                    authenticate={methodId => void agent.authenticate(methodId)}
                    signInInTerminal={(methodId, method) => void agent.signInInTerminal(methodId, method)}
                    closeSignIn={agent.closeSignIn}
                    configure={change => void agent.configure(change)}
                    end={() => void agent.end()}
                    onOpenFile={onOpenFile}
                />
            ) : activeTab === 'chat' && agent.storedOwner ? (
                <AcpStoredTranscriptIsland
                    hasOlder={hasOlderMessages}
                    loadingOlder={loadingOlderMessages}
                    onLoadOlder={handleLoadOlderSync}
                    onOpenFile={onOpenFile}
                />
            ) : activeTab === 'chat' ? (
                <ChatViewport
                    researchProgress={researchProgress}
                    onApproveCommand={handleApproveCommand}
                    onSkipCommand={handleSkipCommand}
                    onApproveSingleCommand={approveSingleCommand}
                    onSkipSingleCommand={skipSingleCommand}
                    onApproveApprovalRequest={handleApproveApprovalRequest}
                    onDenyApprovalRequest={handleDenyApprovalRequest}
                    onUndoTool={onUndoTool}
                    onStopCommand={stopCommandExecution}
                    onOpenFile={onOpenFile}
                    workspaceRoot={workspaceRoot}
                    onEditLastUserMessage={handleEditLastUserMessage}
                    hasOlderMessages={hasOlderMessages}
                    loadingOlderMessages={loadingOlderMessages}
                    onLoadOlderMessages={loadOlder}
                />
            ) : (
                <HistoryTab
                    projectId={projectId}
                    onSelectConversation={handleSelectConversation}
                />
            )}

            <GlobalChangeActions
                changes={uncommittedChanges}
                onAcceptAll={onAcceptAllChanges}
                onRejectAll={onRejectAllChanges}
            />
            {!agent.chat && (
                <>
                    <ChatTaskStripIsland />
                    <ChatQueueStripIsland
                        onEditQueuedRequest={handleEditQueuedRequest}
                        onDeleteRequest={deleteQueuedRequest}
                    />
                    <ChatErrorBannerIsland onOpenLocalAiSettings={openLocalAiSettings} />
                    {agent.storedOwner && (
                        <AcpStoredNotice
                            stored={agent.storedOwner}
                            workspaceRoot={workspaceRoot}
                            onReconnected={handleAgentReconnected}
                        />
                    )}
                    {!agent.storedOwner && <ChatImplementPlanIsland onImplementPlan={onImplementPlan} />}
                    {!agent.storedOwner && (
                        <ChatComposerIsland
                            onSend={sendMessage}
                            onStop={stopGeneration}
                            setSelectedModelId={setSelectedModelId}
                            setChatMode={setChatMode}
                            prefillRequest={composerPrefill}
                            onPrefillConsumed={handlePrefillConsumed}
                            terminalSnippet={terminalSnippet}
                            onTerminalSnippetConsumed={handleTerminalSnippetConsumed}
                        />
                    )}
                </>
            )}
        </div>
    );
};

export const ChatPanel = React.memo(ChatPanelComponent);
