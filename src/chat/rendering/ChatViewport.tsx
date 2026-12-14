import React, { useCallback, useEffect, useLayoutEffect, useMemo, useRef, useState } from 'react';
import { useTranslation } from 'react-i18next';
import type { ChatMessage as ChatMessageType, HookApprovalRequest, QueuedRequest } from '../../types/chat';
import type { StructuredAction } from '../../types/events';
import { ChatMessage } from '../../components/ChatMessage';
import { ProgressIndicator } from '../../components/ProgressIndicator';
import { estimateChatRowHeight } from '../../utils/chatTimeline';
import { FloatingJumpToBottomButton } from './FloatingJumpToBottomButton';
import { FloatingCommandApprovalPill } from './FloatingCommandApprovalPill';
import { isNearChatBottom, shouldDetachChatAutoScrollOnWheel } from '../../utils/chatScroll';
import { useSmoothWheelScroll } from '../../hooks/useSmoothWheelScroll';
import { readDebugFlag } from '../../utils/debugFlags';
import { recordDebugPerf } from '../../utils/debugPerf';
import {
    computeScrollAnchorDeltaForRowHeightUpdates,
    computeVisibleVirtualRange,
    sameVisibleVirtualRange,
    type MeasuredRowHeight,
    type VisibleVirtualRange,
} from '../../utils/chatVirtualization';
import {
    chatStore,
    useChatLoading,
    useChatMessage,
    useChatMessageOrder,
    useChatPendingActions,
    useChatPendingApprovalRequest,
    useChatToolActivity,
} from '../store/chatStore';
import zbladeAppIcon from '../../assets/zblade-app-icon.png';

const FOLLOW_BOTTOM_THRESHOLD_PX = 48;
const DEFERRED_ROW_MINIMUM_COUNT = 16;
const ALWAYS_UNVIRTUALIZED_TAIL_ROWS = 10;
const MEASURED_HEIGHT_TOLERANCE_PX = 2;
const MEASURED_WIDTH_TOLERANCE_PX = 4;
const EMPTY_VIRTUAL_RANGE: VisibleVirtualRange = {
    startIndex: 0,
    endIndex: 0,
    topSpacerHeight: 0,
    bottomSpacerHeight: 0,
};

interface CachedChatRowHeight {
    message: ChatMessageType;
    viewportWidth: number;
    isContinued: boolean;
    hasPendingUi: boolean;
    height: number;
}

interface ResearchProgress {
    message: string;
    stage: string;
    percent: number;
    isActive: boolean;
}

interface ChatViewportProps {
    researchProgress?: ResearchProgress | null;
    onApproveCommand?: () => void;
    onSkipCommand?: () => void;
    onApproveSingleCommand?: (toolCallId: string) => void;
    onSkipSingleCommand?: (toolCallId: string) => void;
    onApproveApprovalRequest?: () => void;
    onDenyApprovalRequest?: () => void;
    onUndoTool?: (toolCallId: string) => void;
    onStopCommand?: (toolCallId: string) => void;
    onOpenFile?: (path: string) => void;
    workspaceRoot?: string | null;
    onEditLastUserMessage?: () => Promise<QueuedRequest | null>;
    hasOlderMessages?: boolean;
    loadingOlderMessages?: boolean;
    onLoadOlderMessages?: () => Promise<void>;
}

interface SubscribedChatMessageRowProps {
    messageId: string;
    isContinued: boolean;
    isLastMessage: boolean;
    loading: boolean;
    pendingActions?: StructuredAction[];
    pendingApprovalRequest?: HookApprovalRequest;
    onApproveCommand?: () => void;
    onSkipCommand?: () => void;
    onApproveApprovalRequest?: () => void;
    onDenyApprovalRequest?: () => void;
    onApproveSingleCommand?: (toolCallId: string) => void;
    onSkipSingleCommand?: (toolCallId: string) => void;
    onUndoTool?: (toolCallId: string) => void;
    onStopCommand?: (toolCallId: string) => void;
    onOpenFile?: (path: string) => void;
    workspaceRoot?: string | null;
    onEditMessage?: () => Promise<QueuedRequest | null>;
}

const SubscribedChatMessageRow = React.memo<SubscribedChatMessageRowProps>(({
    messageId,
    isContinued,
    isLastMessage,
    loading,
    pendingActions,
    pendingApprovalRequest,
    onApproveCommand,
    onSkipCommand,
    onApproveApprovalRequest,
    onDenyApprovalRequest,
    onApproveSingleCommand,
    onSkipSingleCommand,
    onUndoTool,
    onStopCommand,
    onOpenFile,
    workspaceRoot,
    onEditMessage,
}) => {
    const message = useChatMessage(messageId);
    if (!message) {
        return null;
    }

    const isActive = loading && (
        isLastMessage
        || Boolean(message.streaming && !message.streaming.endTime)
    );

    return (
        <ChatMessage
            message={message}
            pendingActions={pendingActions}
            pendingApprovalRequest={pendingApprovalRequest}
            onApproveCommand={pendingActions ? onApproveCommand : undefined}
            onSkipCommand={pendingActions ? onSkipCommand : undefined}
            onApproveApprovalRequest={pendingApprovalRequest ? onApproveApprovalRequest : undefined}
            onDenyApprovalRequest={pendingApprovalRequest ? onDenyApprovalRequest : undefined}
            onApproveSingleCommand={pendingActions ? onApproveSingleCommand : undefined}
            onSkipSingleCommand={pendingActions ? onSkipSingleCommand : undefined}
            isContinued={isContinued}
            isActive={isActive}
            onUndoTool={onUndoTool}
            onStopCommand={onStopCommand}
            onOpenFile={onOpenFile}
            workspaceRoot={workspaceRoot}
            onEditMessage={onEditMessage}
            showInlineWorkLog={false}
            workDetailsVisible={true}
        />
    );
});
SubscribedChatMessageRow.displayName = 'SubscribedChatMessageRow';

const PendingResponsePill = React.memo(() => {
    const { t } = useTranslation();
    const toolActivity = useChatToolActivity();
    return (
        <div className="px-4 py-3">
            <div
                role="status"
                aria-live="polite"
                className="inline-flex max-w-full items-center gap-3 rounded-[calc(var(--panel-radius)*0.9)] border border-[color-mix(in_srgb,var(--accent-ai)_18%,transparent)] bg-(--bg-surface)/70 px-4 py-3 text-[11px] font-medium text-(--fg-secondary)"
            >
                <span aria-hidden="true" className="h-2 w-2 rounded-full bg-(--accent-ai)" />
                <span className="truncate">{toolActivity?.action ?? t('chat.assistantResponding')}</span>
            </div>
        </div>
    );
});
PendingResponsePill.displayName = 'PendingResponsePill';

function findLastAssistantId(messageOrder: string[]): string | null {
    for (let i = messageOrder.length - 1; i >= 0; i -= 1) {
        const id = messageOrder[i];
        if (chatStore.getMessageById(id)?.role === 'Assistant') {
            return id;
        }
    }
    return null;
}

const ChatViewportComponent: React.FC<ChatViewportProps> = ({
    researchProgress,
    onApproveCommand,
    onSkipCommand,
    onApproveSingleCommand,
    onSkipSingleCommand,
    onApproveApprovalRequest,
    onDenyApprovalRequest,
    onUndoTool,
    onStopCommand,
    onOpenFile,
    workspaceRoot,
    onEditLastUserMessage,
    hasOlderMessages = false,
    loadingOlderMessages = false,
    onLoadOlderMessages,
}) => {
    const { t } = useTranslation();
    recordDebugPerf('ChatViewport.render');
    const compactEmptyStatesV1 = readDebugFlag('compactEmptyStatesV1');

    // Subscribe ONLY to structural messageOrder & coarse lifecycle slices —
    // NEVER to full `messages` or `toolActivity`. Streaming text/reasoning
    // updates only re-render the single active SubscribedChatMessageRow.
    const messageOrder = useChatMessageOrder();
    const loading = useChatLoading();
    const pendingActions = useChatPendingActions();
    const pendingApprovalRequest = useChatPendingApprovalRequest();

    const scrollRef = useRef<HTMLDivElement>(null);
    const contentRef = useRef<HTMLDivElement>(null);
    const [scrollMode, setScrollMode] = useState<'following' | 'detached'>('following');
    const scrollModeRef = useRef<'following' | 'detached'>('following');
    const isUserAtBottomRef = useRef(true);
    const previousFirstMessageIdRef = useRef<string | undefined>(undefined);
    const previousMessageCountRef = useRef(0);
    const prependAnchorRef = useRef<{
        scrollHeight: number;
        scrollTop: number;
        messageCount: number;
        firstMessageId: string | undefined;
    } | null>(null);
    const pendingPrependScrollTopRef = useRef<number | null>(null);
    const scrollTopRef = useRef(0);
    const viewportHeightRef = useRef(0);
    const virtualizedIdsRef = useRef<string[]>([]);
    const virtualizedRowOffsetsRef = useRef<number[]>([]);
    const virtualizedRowHeightsRef = useRef<number[]>([]);
    const virtualizedRowHeightCacheRef = useRef<Map<string, CachedChatRowHeight>>(new Map());
    const measuredRowHeightsRef = useRef<Map<string, MeasuredRowHeight>>(new Map());
    const pendingMeasuredHeightsRef = useRef<Map<string, number>>(new Map());
    const measurementFrameRef = useRef<number | null>(null);
    const rowResizeObserverRef = useRef<ResizeObserver | null>(null);
    const observedRowElementsRef = useRef<Map<string, HTMLDivElement>>(new Map());
    const rowRefCallbacksRef = useRef<Map<string, (element: HTMLDivElement | null) => void>>(new Map());
    const viewportWidthRef = useRef(0);
    const totalVirtualizedHeightRef = useRef(0);
    const visibleRangeFrameRef = useRef<number | null>(null);
    const [measuredRowHeights, setMeasuredRowHeights] = useState<ReadonlyMap<string, MeasuredRowHeight>>(() => new Map());
    const [smoothScrollResetKey, setSmoothScrollResetKey] = useState(0);
    const [viewportMetrics, setViewportMetrics] = useState({ width: 0, height: 0 });
    const [visibleVirtualRange, setVisibleVirtualRange] = useState<VisibleVirtualRange>(EMPTY_VIRTUAL_RANGE);

    const pendingActionTargetId = useMemo(() => {
        if (!pendingActions || pendingActions.length === 0) {
            return null;
        }
        for (let i = pendingActions.length - 1; i >= 0; i -= 1) {
            const ownerId = chatStore.getToolCallOwnerMessageId(pendingActions[i].id);
            if (ownerId) {
                return ownerId;
            }
        }
        return findLastAssistantId(messageOrder);
    }, [messageOrder, pendingActions]);

    const pendingApprovalTargetId = useMemo(() => {
        if (!pendingApprovalRequest) {
            return null;
        }
        return chatStore.getToolCallOwnerMessageId(pendingApprovalRequest.toolCallId)
            ?? findLastAssistantId(messageOrder);
    }, [messageOrder, pendingApprovalRequest]);

    const pendingRunCommandId = useMemo(() => {
        if (!pendingActions || pendingActions.length === 0) {
            return null;
        }
        const runCommand = pendingActions.find(
            (action: StructuredAction) => action.actionKind === 'command' || action.is_generic_tool === false,
        );
        return runCommand?.id ?? null;
    }, [pendingActions]);
    const hasPendingRunCommand = pendingRunCommandId !== null;

    const continuedByIndex = useMemo(() => {
        const flags: boolean[] = new Array(messageOrder.length);
        let prevRole: ChatMessageType['role'] | undefined;
        for (let i = 0; i < messageOrder.length; i += 1) {
            const role = chatStore.getMessageById(messageOrder[i])?.role;
            flags[i] = role === 'Assistant' && prevRole === 'Assistant';
            prevRole = role;
        }
        return flags;
    }, [messageOrder]);

    const firstLiveRowIndex = useMemo(() => {
        const firstTailIndex = Math.max(messageOrder.length - ALWAYS_UNVIRTUALIZED_TAIL_ROWS, 0);
        if (!loading) {
            return firstTailIndex;
        }
        // Keep the latest user turn + active assistant tail unvirtualized while loading
        for (let i = messageOrder.length - 1; i >= 0; i -= 1) {
            const role = chatStore.getMessageById(messageOrder[i])?.role;
            if (role === 'User') {
                return Math.min(i, firstTailIndex);
            }
        }
        return firstTailIndex;
    }, [loading, messageOrder]);

    const shouldVirtualizeRows = messageOrder.length >= DEFERRED_ROW_MINIMUM_COUNT;
    const virtualizedIds = useMemo(
        () => (shouldVirtualizeRows ? messageOrder.slice(0, firstLiveRowIndex) : []),
        [firstLiveRowIndex, messageOrder, shouldVirtualizeRows],
    );
    const liveIds = useMemo(
        () => (shouldVirtualizeRows ? messageOrder.slice(firstLiveRowIndex) : messageOrder),
        [firstLiveRowIndex, messageOrder, shouldVirtualizeRows],
    );

    const virtualizedRowHeights = useMemo(() => {
        const viewportWidth = Math.round(viewportMetrics.width);
        const cache = virtualizedRowHeightCacheRef.current;
        const activeKeys = new Set<string>();
        const heights = virtualizedIds.map((id, index) => {
            activeKeys.add(id);
            const measuredEntry = measuredRowHeights.get(id);
            if (
                measuredEntry
                && measuredEntry.height > 0
                && (viewportWidth === 0 || Math.abs(measuredEntry.width - viewportWidth) <= MEASURED_WIDTH_TOLERANCE_PX)
            ) {
                return measuredEntry.height;
            }

            const message = chatStore.getMessageById(id);
            if (!message) {
                return 88;
            }
            const isContinued = continuedByIndex[index] ?? false;
            const hasPendingUi = id === pendingActionTargetId || id === pendingApprovalTargetId;
            const cached = cache.get(id);
            if (
                cached
                && cached.message === message
                && cached.viewportWidth === viewportWidth
                && cached.isContinued === isContinued
                && cached.hasPendingUi === hasPendingUi
            ) {
                return cached.height;
            }

            const height = estimateChatRowHeight(
                {
                    kind: 'message',
                    key: id,
                    message,
                    isContinued,
                    isActive: false,
                    ...(id === pendingActionTargetId && pendingActions ? { pendingActions } : {}),
                    ...(id === pendingApprovalTargetId && pendingApprovalRequest ? { pendingApprovalRequest } : {}),
                },
                { viewportWidthPx: viewportWidth },
            );
            cache.set(id, {
                message,
                viewportWidth,
                isContinued,
                hasPendingUi,
                height,
            });
            return height;
        });

        if (cache.size > activeKeys.size + 32) {
            for (const key of cache.keys()) {
                if (!activeKeys.has(key)) {
                    cache.delete(key);
                }
            }
        }
        return heights;
    }, [
        continuedByIndex,
        measuredRowHeights,
        pendingActionTargetId,
        pendingActions,
        pendingApprovalRequest,
        pendingApprovalTargetId,
        viewportMetrics.width,
        virtualizedIds,
    ]);

    const virtualizedRowOffsets = useMemo(() => {
        const offsets: number[] = new Array(virtualizedRowHeights.length);
        let runningTotal = 0;
        for (let i = 0; i < virtualizedRowHeights.length; i += 1) {
            offsets[i] = runningTotal;
            runningTotal += virtualizedRowHeights[i];
        }
        return offsets;
    }, [virtualizedRowHeights]);

    const totalVirtualizedHeight = useMemo(
        () => (virtualizedRowHeights.length === 0
            ? 0
            : virtualizedRowOffsets[virtualizedRowOffsets.length - 1] + virtualizedRowHeights[virtualizedRowHeights.length - 1]),
        [virtualizedRowHeights, virtualizedRowOffsets],
    );

    const visibleVirtualSlice = useMemo(
        () => virtualizedIds.slice(visibleVirtualRange.startIndex, visibleVirtualRange.endIndex),
        [virtualizedIds, visibleVirtualRange.endIndex, visibleVirtualRange.startIndex],
    );

    const lastUserMessageId = useMemo(() => {
        for (let index = messageOrder.length - 1; index >= 0; index -= 1) {
            const id = messageOrder[index];
            if (chatStore.getMessageById(id)?.role === 'User') {
                return id;
            }
        }
        return undefined;
    }, [messageOrder]);

    const firstMessageId = messageOrder[0];
    const messageCount = messageOrder.length;
    const lastMessageId = messageOrder[messageCount - 1];
    const lastMessageRole = lastMessageId ? chatStore.getMessageById(lastMessageId)?.role : undefined;
    const showProgressIndicator = Boolean(researchProgress?.isActive);
    const showPendingResponse = loading && lastMessageRole !== 'Assistant' && !showProgressIndicator;

    const scheduleVisibleVirtualRangeUpdate = useCallback((scrollTop?: number, immediate = false) => {
        if (typeof scrollTop === 'number') {
            scrollTopRef.current = scrollTop;
        }

        if (visibleRangeFrameRef.current !== null) {
            return;
        }

        const runUpdate = () => {
            visibleRangeFrameRef.current = null;
            recordDebugPerf('ChatViewport.visibleRangeUpdate');
            const nextRange = computeVisibleVirtualRange(
                scrollTopRef.current,
                viewportHeightRef.current,
                virtualizedRowOffsetsRef.current,
                virtualizedRowHeightsRef.current,
                totalVirtualizedHeightRef.current,
            );
            setVisibleVirtualRange((currentRange) => (
                sameVisibleVirtualRange(currentRange, nextRange) ? currentRange : nextRange
            ));
        };

        if (immediate) {
            runUpdate();
            return;
        }

        visibleRangeFrameRef.current = requestAnimationFrame(runUpdate);
    }, []);

    const setStableScrollMode = useCallback((nextMode: 'following' | 'detached') => {
        if (scrollModeRef.current === nextMode) {
            return;
        }
        scrollModeRef.current = nextMode;
        if (nextMode === 'following') {
            setSmoothScrollResetKey((value) => value + 1);
        }
        setScrollMode(nextMode);
    }, []);

    const syncBottomState = useCallback((element: HTMLDivElement) => {
        const isAtBottom = isNearChatBottom(
            element.scrollHeight,
            element.scrollTop,
            element.clientHeight,
            FOLLOW_BOTTOM_THRESHOLD_PX,
        );

        isUserAtBottomRef.current = isAtBottom;
        setStableScrollMode(isAtBottom ? 'following' : 'detached');
    }, [setStableScrollMode]);

    const scrollToBottom = useCallback((attachFollow = true) => {
        const element = scrollRef.current;
        if (!element) {
            return;
        }

        element.scrollTop = element.scrollHeight;
        scrollTopRef.current = element.scrollTop;
        scheduleVisibleVirtualRangeUpdate(element.scrollTop, true);

        if (attachFollow) {
            isUserAtBottomRef.current = true;
            setStableScrollMode('following');
        }
    }, [setStableScrollMode, scheduleVisibleVirtualRangeUpdate]);

    const scrollToPendingCommand = useCallback(() => {
        const element = scrollRef.current;
        if (!element || !pendingRunCommandId) {
            return;
        }

        const target = element.querySelector(`[data-tool-call-id="${CSS.escape(pendingRunCommandId)}"]`);
        if (target) {
            target.scrollIntoView({ behavior: 'smooth', block: 'center' });
            setStableScrollMode('following');
        }
    }, [pendingRunCommandId, setStableScrollMode]);

    const handleScroll = useCallback((event: React.UIEvent<HTMLDivElement>) => {
        scrollTopRef.current = event.currentTarget.scrollTop;
        scheduleVisibleVirtualRangeUpdate(event.currentTarget.scrollTop);
        syncBottomState(event.currentTarget);
    }, [scheduleVisibleVirtualRangeUpdate, syncBottomState]);

    const handleWheel = useCallback((event: WheelEvent) => {
        const element = scrollRef.current;
        if (!element) {
            return;
        }

        if (shouldDetachChatAutoScrollOnWheel(event.deltaY, element.scrollTop)) {
            isUserAtBottomRef.current = false;
            setStableScrollMode('detached');
        }
    }, [setStableScrollMode]);

    const smoothScrollRef = useSmoothWheelScroll<HTMLDivElement>({
        onWheel: handleWheel,
        disabled: scrollMode === 'following',
        resetKey: smoothScrollResetKey,
        externalRef: scrollRef,
    });

    useLayoutEffect(() => {
        virtualizedIdsRef.current = virtualizedIds;
        virtualizedRowOffsetsRef.current = virtualizedRowOffsets;
        virtualizedRowHeightsRef.current = virtualizedRowHeights;
        totalVirtualizedHeightRef.current = totalVirtualizedHeight;
        viewportHeightRef.current = viewportMetrics.height;
        viewportWidthRef.current = Math.round(viewportMetrics.width);
        if (prependAnchorRef.current === null && pendingPrependScrollTopRef.current === null) {
            scheduleVisibleVirtualRangeUpdate(scrollTopRef.current);
        }
    }, [
        scheduleVisibleVirtualRangeUpdate,
        totalVirtualizedHeight,
        viewportMetrics.height,
        viewportMetrics.width,
        virtualizedIds,
        virtualizedRowHeights,
        virtualizedRowOffsets,
    ]);

    useEffect(() => {
        if (typeof ResizeObserver === 'undefined') {
            return;
        }

        const pendingHeights = pendingMeasuredHeightsRef.current;
        const measuredCache = measuredRowHeightsRef.current;
        const observedElements = observedRowElementsRef.current;

        const flushRowMeasurements = () => {
            measurementFrameRef.current = null;
            if (pendingHeights.size === 0) {
                return;
            }

            const width = viewportWidthRef.current;
            const appliedUpdates = new Map<string, number>();
            for (const [rowId, measuredHeight] of pendingHeights) {
                const previous = measuredCache.get(rowId);
                if (
                    previous
                    && Math.abs(previous.height - measuredHeight) < MEASURED_HEIGHT_TOLERANCE_PX
                    && Math.abs(previous.width - width) <= MEASURED_WIDTH_TOLERANCE_PX
                ) {
                    continue;
                }
                measuredCache.set(rowId, { width, height: measuredHeight });
                appliedUpdates.set(rowId, measuredHeight);
            }
            pendingHeights.clear();

            if (appliedUpdates.size === 0) {
                return;
            }

            // Prune entries no longer in the virtualized prefix to keep memory bounded
            if (measuredCache.size > virtualizedIdsRef.current.length + 64) {
                const activeSet = new Set(virtualizedIdsRef.current);
                for (const key of measuredCache.keys()) {
                    if (!activeSet.has(key)) {
                        measuredCache.delete(key);
                    }
                }
            }

            const scrollElement = scrollRef.current;
            if (scrollElement && scrollModeRef.current === 'detached') {
                const anchorDelta = computeScrollAnchorDeltaForRowHeightUpdates(
                    scrollElement.scrollTop,
                    virtualizedIdsRef.current,
                    virtualizedRowOffsetsRef.current,
                    virtualizedRowHeightsRef.current,
                    appliedUpdates,
                );
                if (anchorDelta !== 0) {
                    scrollElement.scrollTop = Math.max(0, scrollElement.scrollTop + anchorDelta);
                    scrollTopRef.current = scrollElement.scrollTop;
                }
            }

            setMeasuredRowHeights(new Map(measuredCache));
        };

        const observer = new ResizeObserver((entries) => {
            let queuedAny = false;
            for (const entry of entries) {
                const target = entry.target as HTMLElement;
                const rowId = target.dataset.chatRowId;
                if (!rowId) {
                    continue;
                }
                const borderBoxHeight = entry.borderBoxSize?.[0]?.blockSize;
                const nextHeight = Math.ceil((borderBoxHeight ?? entry.contentRect.height) + 4); // +4px flex gap-1
                if (nextHeight <= 0) {
                    continue;
                }
                pendingHeights.set(rowId, nextHeight);
                queuedAny = true;
            }

            if (queuedAny && measurementFrameRef.current === null) {
                measurementFrameRef.current = requestAnimationFrame(flushRowMeasurements);
            }
        });

        rowResizeObserverRef.current = observer;
        for (const el of observedElements.values()) {
            observer.observe(el);
        }

        return () => {
            observer.disconnect();
            rowResizeObserverRef.current = null;
            if (measurementFrameRef.current !== null) {
                cancelAnimationFrame(measurementFrameRef.current);
                measurementFrameRef.current = null;
            }
            pendingHeights.clear();
        };
    }, []);

    const bindMeasuredRowRef = useCallback((rowId: string, element: HTMLDivElement | null) => {
        const previous = observedRowElementsRef.current.get(rowId);
        if (previous === element) {
            return;
        }
        if (previous) {
            rowResizeObserverRef.current?.unobserve(previous);
            observedRowElementsRef.current.delete(rowId);
        }
        if (element) {
            observedRowElementsRef.current.set(rowId, element);
            rowResizeObserverRef.current?.observe(element);
        }
    }, []);

    const getMeasuredRowRef = useCallback((rowId: string) => {
        let callback = rowRefCallbacksRef.current.get(rowId);
        if (!callback) {
            callback = (element: HTMLDivElement | null) => {
                bindMeasuredRowRef(rowId, element);
                if (!element) {
                    rowRefCallbacksRef.current.delete(rowId);
                }
            };
            rowRefCallbacksRef.current.set(rowId, callback);
        }
        return callback;
    }, [bindMeasuredRowRef]);

    const resetMeasurementCaches = useCallback(() => {
        measuredRowHeightsRef.current.clear();
        pendingMeasuredHeightsRef.current.clear();
        virtualizedRowHeightCacheRef.current.clear();
        pendingPrependScrollTopRef.current = null;
        prependAnchorRef.current = null;
        setMeasuredRowHeights((current) => (current.size === 0 ? current : new Map()));
        setVisibleVirtualRange((current) => (
            sameVisibleVirtualRange(current, EMPTY_VIRTUAL_RANGE) ? current : EMPTY_VIRTUAL_RANGE
        ));
    }, []);

    useEffect(() => {
        const element = scrollRef.current;
        if (!element) {
            return;
        }

        setViewportMetrics({ width: element.clientWidth, height: element.clientHeight });
        viewportHeightRef.current = element.clientHeight;
        scrollTopRef.current = element.scrollTop;

        if (typeof ResizeObserver === 'undefined') {
            return;
        }

        let frameId: number | null = null;
        const observer = new ResizeObserver(([entry]) => {
            recordDebugPerf('ChatViewport.widthResizeObserver');
            const nextWidth = Math.round(entry?.contentRect.width ?? element.clientWidth);
            const nextHeight = Math.round(entry?.contentRect.height ?? element.clientHeight);
            if (frameId !== null) {
                cancelAnimationFrame(frameId);
            }
            frameId = requestAnimationFrame(() => {
                frameId = null;
                viewportHeightRef.current = nextHeight;
                setViewportMetrics((currentMetrics) => (
                    currentMetrics.width === nextWidth && currentMetrics.height === nextHeight
                        ? currentMetrics
                        : { width: nextWidth, height: nextHeight }
                ));
                scheduleVisibleVirtualRangeUpdate(scrollTopRef.current);
            });
        });

        observer.observe(element);
        return () => {
            observer.disconnect();
            if (frameId !== null) {
                cancelAnimationFrame(frameId);
            }
        };
    }, [scheduleVisibleVirtualRangeUpdate]);

    useEffect(() => {
        const content = contentRef.current;
        if (!content || typeof ResizeObserver === 'undefined') {
            return;
        }

        const observer = new ResizeObserver(() => {
            recordDebugPerf('ChatViewport.contentResizeObserver');
            if (scrollModeRef.current !== 'following' || !isUserAtBottomRef.current) {
                return;
            }

            const scrollElement = scrollRef.current;
            if (!scrollElement) {
                return;
            }
            recordDebugPerf('ChatViewport.contentResizeFollowBottom');
            scrollElement.scrollTop = scrollElement.scrollHeight;
            scrollTopRef.current = scrollElement.scrollTop;
            scheduleVisibleVirtualRangeUpdate(scrollElement.scrollTop);
        });

        observer.observe(content);
        return () => observer.disconnect();
    }, [scheduleVisibleVirtualRangeUpdate]);

    const handleLoadOlderMessages = useCallback(async () => {
        const element = scrollRef.current;
        if (!element || !onLoadOlderMessages || loadingOlderMessages) {
            return;
        }
        const anchor = {
            scrollHeight: element.scrollHeight,
            scrollTop: element.scrollTop,
            messageCount,
            firstMessageId,
        };
        prependAnchorRef.current = anchor;
        try {
            await onLoadOlderMessages();
        } finally {
            const currentOrder = chatStore.getState().messageOrder;
            if (
                prependAnchorRef.current === anchor
                && currentOrder.length === anchor.messageCount
                && currentOrder[0] === anchor.firstMessageId
            ) {
                prependAnchorRef.current = null;
            }
        }
    }, [firstMessageId, loadingOlderMessages, messageCount, onLoadOlderMessages]);

    useLayoutEffect(() => {
        const element = scrollRef.current;
        if (!element) {
            return;
        }

        if (pendingPrependScrollTopRef.current !== null) {
            element.scrollTop = pendingPrependScrollTopRef.current;
            scrollTopRef.current = element.scrollTop;
            pendingPrependScrollTopRef.current = null;
            return;
        }

        const anchor = prependAnchorRef.current;
        if (
            !anchor
            || (anchor.messageCount === messageCount && anchor.firstMessageId === firstMessageId)
        ) {
            return;
        }

        prependAnchorRef.current = null;
        previousFirstMessageIdRef.current = firstMessageId;
        previousMessageCountRef.current = messageCount;
        isUserAtBottomRef.current = false;
        setStableScrollMode('detached');

        if (shouldVirtualizeRows && anchor.firstMessageId) {
            const anchorIndex = messageOrder.indexOf(anchor.firstMessageId);
            if (anchorIndex > 0 && anchorIndex <= virtualizedIds.length) {
                const prependedHeight = anchorIndex < virtualizedRowOffsets.length
                    ? virtualizedRowOffsets[anchorIndex]
                    : totalVirtualizedHeight;
                const targetScrollTop = Math.max(0, anchor.scrollTop + prependedHeight);
                const nextRange = computeVisibleVirtualRange(
                    targetScrollTop,
                    viewportHeightRef.current,
                    virtualizedRowOffsets,
                    virtualizedRowHeights,
                    totalVirtualizedHeight,
                );
                scrollTopRef.current = targetScrollTop;
                if (visibleRangeFrameRef.current !== null) {
                    cancelAnimationFrame(visibleRangeFrameRef.current);
                    visibleRangeFrameRef.current = null;
                }
                if (!sameVisibleVirtualRange(visibleVirtualRange, nextRange)) {
                    pendingPrependScrollTopRef.current = targetScrollTop;
                    setVisibleVirtualRange(nextRange);
                } else {
                    element.scrollTop = targetScrollTop;
                }
                return;
            }
        }

        element.scrollTop = Math.max(0, anchor.scrollTop + (element.scrollHeight - anchor.scrollHeight));
        scrollTopRef.current = element.scrollTop;
    }, [
        firstMessageId,
        messageCount,
        messageOrder,
        setStableScrollMode,
        shouldVirtualizeRows,
        totalVirtualizedHeight,
        virtualizedIds.length,
        virtualizedRowHeights,
        virtualizedRowOffsets,
        visibleVirtualRange,
    ]);

    useEffect(() => {
        if (messageCount === 0) {
            previousFirstMessageIdRef.current = undefined;
            previousMessageCountRef.current = 0;
            isUserAtBottomRef.current = true;
            resetMeasurementCaches();
            setStableScrollMode('following');
            return;
        }

        if (firstMessageId === previousFirstMessageIdRef.current) {
            return;
        }

        if (previousFirstMessageIdRef.current !== undefined) {
            resetMeasurementCaches();
        }
        previousFirstMessageIdRef.current = firstMessageId;
        previousMessageCountRef.current = messageCount;
        isUserAtBottomRef.current = true;
        setStableScrollMode('following');

        const timer = window.setTimeout(() => scrollToBottom(), 50);
        return () => window.clearTimeout(timer);
    }, [firstMessageId, messageCount, resetMeasurementCaches, scrollToBottom, setStableScrollMode]);

    useEffect(() => {
        if (messageCount === previousMessageCountRef.current) {
            return;
        }

        previousMessageCountRef.current = messageCount;

        if (lastMessageRole === 'User' || isUserAtBottomRef.current) {
            const frameId = requestAnimationFrame(() => scrollToBottom());
            return () => cancelAnimationFrame(frameId);
        }
    }, [lastMessageRole, messageCount, scrollToBottom]);

    useEffect(() => () => {
        if (visibleRangeFrameRef.current !== null) {
            cancelAnimationFrame(visibleRangeFrameRef.current);
            visibleRangeFrameRef.current = null;
        }
    }, []);

    const renderRowById = useCallback((id: string, absoluteIndex: number, measureHeight: boolean) => {
        const rowPendingActions = id === pendingActionTargetId && pendingActions && pendingActions.length > 0
            ? pendingActions
            : undefined;
        const rowPendingApproval = id === pendingApprovalTargetId && pendingApprovalRequest
            ? pendingApprovalRequest
            : undefined;

        return (
            <div
                key={id}
                data-chat-row-id={measureHeight ? id : undefined}
                ref={measureHeight ? getMeasuredRowRef(id) : undefined}
            >
                <SubscribedChatMessageRow
                    messageId={id}
                    isContinued={continuedByIndex[absoluteIndex] ?? false}
                    isLastMessage={absoluteIndex === messageCount - 1}
                    loading={loading}
                    pendingActions={rowPendingActions}
                    pendingApprovalRequest={rowPendingApproval}
                    onApproveCommand={rowPendingActions ? onApproveCommand : undefined}
                    onSkipCommand={rowPendingActions ? onSkipCommand : undefined}
                    onApproveApprovalRequest={rowPendingApproval ? onApproveApprovalRequest : undefined}
                    onDenyApprovalRequest={rowPendingApproval ? onDenyApprovalRequest : undefined}
                    onApproveSingleCommand={rowPendingActions ? onApproveSingleCommand : undefined}
                    onSkipSingleCommand={rowPendingActions ? onSkipSingleCommand : undefined}
                    onUndoTool={onUndoTool}
                    onStopCommand={onStopCommand}
                    onOpenFile={onOpenFile}
                    workspaceRoot={workspaceRoot}
                    onEditMessage={id === lastUserMessageId ? onEditLastUserMessage : undefined}
                />
            </div>
        );
    }, [
        continuedByIndex,
        getMeasuredRowRef,
        lastUserMessageId,
        loading,
        messageCount,
        onApproveApprovalRequest,
        onApproveCommand,
        onApproveSingleCommand,
        onDenyApprovalRequest,
        onEditLastUserMessage,
        onOpenFile,
        onSkipCommand,
        onSkipSingleCommand,
        onStopCommand,
        onUndoTool,
        pendingActionTargetId,
        pendingActions,
        pendingApprovalRequest,
        pendingApprovalTargetId,
        workspaceRoot,
    ]);

    return (
        <div className="relative min-h-0 flex-1">
            {hasOlderMessages && (
                <div className="pointer-events-none absolute inset-x-0 top-2 z-10 flex justify-center">
                    <button
                        type="button"
                        disabled={loadingOlderMessages}
                        onClick={() => void handleLoadOlderMessages()}
                        className="pointer-events-auto rounded-md border border-(--border-subtle) bg-(--bg-surface) px-3 py-1.5 text-xs font-medium text-(--fg-secondary) shadow-(--shadow-sm) transition-colors hover:bg-(--bg-surface-hover) hover:text-(--fg-primary) disabled:cursor-wait disabled:opacity-60"
                    >
                        {loadingOlderMessages
                            ? t('chat.loadingOlderMessages')
                            : t('chat.loadOlderMessages')}
                    </button>
                </div>
            )}
            <div ref={smoothScrollRef} onScroll={handleScroll} className="h-full overflow-y-auto overscroll-contain [overflow-anchor:none] scrollbar-thin scrollbar-thumb-(--bg-surface-hover) scrollbar-track-transparent">
                <div ref={contentRef} className="mx-auto flex w-full max-w-none flex-col gap-1 px-0.5 py-4 md:px-1">
                    {messageCount === 0 && (
                        compactEmptyStatesV1 ? (
                            <div className="mx-3 mt-3 border-b border-(--separator-subtle) px-1 pb-4 text-left">
                                <div className="flex items-center gap-3">
                                    <img src={zbladeAppIcon} alt="" className="h-8 w-8 object-contain" draggable={false} />
                                    <div className="min-w-0">
                                        <h2 className="text-sm font-semibold text-(--fg-primary)">{t('app.name')}</h2>
                                        <p className="mt-1 truncate text-[11px] text-(--fg-tertiary)">
                                            {workspaceRoot || t('chat.emptyState.intro')}
                                        </p>
                                    </div>
                                </div>
                                <p className="mt-3 max-w-md text-xs leading-5 text-(--fg-secondary)">
                                    {t('chat.emptyState.tip')}
                                </p>
                            </div>
                        ) : (
                            <div className="mx-4 mt-10 rounded-(--panel-radius) border border-(--border-subtle) bg-(--bg-surface)/70 px-6 py-8 text-center shadow-(--panel-shadow)">
                                <div className="mx-auto mb-4 flex h-14 w-14 items-center justify-center rounded-[calc(var(--panel-radius)*0.9)] border border-[color-mix(in_srgb,var(--accent-ai)_24%,transparent)] bg-[color-mix(in_srgb,var(--accent-ai)_10%,transparent)] shadow-(--shadow-lg)">
                                    <img src={zbladeAppIcon} alt="" className="h-9 w-9 object-contain" draggable={false} />
                                </div>
                                <h2 className="text-sm font-semibold uppercase tracking-[0.24em] text-(--fg-secondary)">{t('app.name')}</h2>
                                <p className="mx-auto mt-3 max-w-md text-sm leading-6 text-(--fg-tertiary)">
                                    {t('chat.emptyState.intro')}
                                </p>
                                <p className="mx-auto mt-3 max-w-md text-sm leading-6 text-(--fg-secondary)">
                                    {t('chat.emptyState.tip')}
                                </p>
                            </div>
                        )
                    )}

                    {visibleVirtualRange.topSpacerHeight > 0 && (
                        <div style={{ height: `${visibleVirtualRange.topSpacerHeight}px` }} />
                    )}

                    {visibleVirtualSlice.map((id, offset) =>
                        renderRowById(id, visibleVirtualRange.startIndex + offset, true),
                    )}

                    {visibleVirtualRange.bottomSpacerHeight > 0 && (
                        <div style={{ height: `${visibleVirtualRange.bottomSpacerHeight}px` }} />
                    )}

                    {liveIds.map((id, offset) =>
                        renderRowById(id, (shouldVirtualizeRows ? firstLiveRowIndex : 0) + offset, false),
                    )}

                    {showPendingResponse && <PendingResponsePill />}

                    {showProgressIndicator && researchProgress && (
                        <div className="px-4">
                            <ProgressIndicator progress={researchProgress} />
                        </div>
                    )}

                    <div className="h-4" />
                </div>
            </div>
            <FloatingCommandApprovalPill visible={scrollMode === 'detached' && hasPendingRunCommand} onClick={scrollToPendingCommand} />
            <FloatingJumpToBottomButton visible={scrollMode === 'detached'} onClick={() => scrollToBottom()} />
        </div>
    );
};

export const ChatViewport = React.memo(ChatViewportComponent);
