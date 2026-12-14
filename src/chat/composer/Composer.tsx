import React, { useCallback, useMemo, useRef, useState } from 'react';
import { useTranslation } from 'react-i18next';
import type { CaptureResult } from '../../types/screenshot';
import { X } from 'lucide-react';
import type { ChatMode, ComposerMention, ModelInfo, QueuedRequest, ResourceAttachment } from '../../types/chat';
import { ComposerTextarea, type ComposerTextareaHandle, replaceActiveTrigger } from './ComposerTextarea';
import { ComposerToolbar } from './ComposerToolbar';
import { MentionSuggestions, type ComposerSuggestion } from './MentionSuggestions';
import { useComposerAttachments } from './useComposerAttachments';
import { usePathSuggestions, type WorkspacePathMatch } from './usePathSuggestions';
import { ScreenshotAnnotationModal } from '../../components/image-annotation/ScreenshotAnnotationModal';
import { ScreenshotCapturePreview } from '../../components/image-annotation/ScreenshotCapturePreview';
import { extractBase64FromDataUrl, extractMimeTypeFromDataUrl } from '../../utils/imageUtils';
import { attachRefusal, MAX_RESOURCE_ATTACHMENTS, MAX_RESOURCE_TEXT_BYTES, type ResourceSelection } from '../../utils/mcpResources';
import { McpResourcePicker } from './McpResourcePicker';
import { McpPromptPicker } from './McpPromptPicker';
import { insertionRefusal, type PromptInsertion } from '../../utils/mcpPrompts';

const MAX_COMPOSER_HISTORY = 20;

type PendingCapture = {
    result: CaptureResult;
    name: string;
    dataUrl: string;
};

interface ComposerProps {
    onSend: (text: string, attachments?: ReturnType<typeof useComposerAttachments>['attachments'], mentions?: ComposerMention[], mode?: ChatMode, resources?: ResourceAttachment[]) => void;
    onStop?: () => void;
    disabled?: boolean;
    loading?: boolean;
    models: ModelInfo[];
    selectedModelId: string;
    setSelectedModelId: (modelId: string) => void;
    chatMode: ChatMode;
    setChatMode: (mode: ChatMode) => void;
    prefillRequest?: QueuedRequest | null;
    onPrefillConsumed?: () => void;
    terminalSnippet?: { id: number; text: string } | null;
    onTerminalSnippetConsumed?: () => void;
}

function collectMentions(text: string, selected: Record<string, WorkspacePathMatch>): ComposerMention[] {
    return Object.values(selected)
        .filter((entry) => text.includes(`@${entry.path}`))
        .map((entry) => ({ kind: 'path' as const, path: entry.path, is_dir: entry.is_dir }));
}

const ComposerComponent: React.FC<ComposerProps> = ({
    onSend,
    onStop,
    disabled,
    loading,
    models,
    selectedModelId,
    setSelectedModelId,
    chatMode,
    setChatMode,
    prefillRequest,
    onPrefillConsumed,
    terminalSnippet,
    onTerminalSnippetConsumed,
}) => {
    const { t } = useTranslation();
    const [text, setText] = useState('');
    const [mentionQuery, setMentionQuery] = useState<string | null>(null);
    const [selectedSuggestionIndex, setSelectedSuggestionIndex] = useState(0);
    const [selectedMentions, setSelectedMentions] = useState<Record<string, WorkspacePathMatch>>({});
    const [pendingCapture, setPendingCapture] = useState<PendingCapture | null>(null);
    const [editingCapture, setEditingCapture] = useState<PendingCapture | null>(null);
    const [resources, setResources] = useState<ResourceAttachment[]>([]);
    const [resourcePickerOpen, setResourcePickerOpen] = useState(false);
    const [promptPickerOpen, setPromptPickerOpen] = useState(false);
    const textareaRef = useRef<ComposerTextareaHandle>(null);
    const textareaDomCursorRef = useRef(0);
    const textRef = useRef('');
    const submitLockedRef = useRef(false);
    const submitUnlockTimerRef = useRef<number | null>(null);
    const historyRef = useRef<string[]>([]);
    const historyIndexRef = useRef<number | null>(null);
    const historyDraftRef = useRef('');
    const isLocalOnly = models.length > 0 && models.every((model) => model.provider === 'ollama' || model.provider === 'openai-compat');
    const isGlmModel = selectedModelId.toLowerCase().includes('glm-4') || selectedModelId.toLowerCase().includes('glm-5');
    const imageDisabledReason = isLocalOnly ? t('chat.imageNoSubscription') : isGlmModel ? t('chat.imageNotSupported') : undefined;
    const attachments = useComposerAttachments({
        disabledImages: isLocalOnly || isGlmModel,
        disabledReason: imageDisabledReason,
    });
    const pathSuggestions = usePathSuggestions(mentionQuery ?? '', mentionQuery !== null);
    const suggestions = useMemo<ComposerSuggestion[]>(() => {
        if (mentionQuery === null) {
            return [];
        }
        const commands: ComposerSuggestion[] = (['web', 'research'] as const)
            .filter((name) => name.startsWith(mentionQuery.toLowerCase()))
            .map((name) => ({ kind: 'command', key: `command:${name}`, name }));
        return [
            ...commands,
            ...pathSuggestions.map((entry) => ({ kind: 'path' as const, key: `path:${entry.path}`, entry })),
        ];
    }, [mentionQuery, pathSuggestions]);

    const { replaceAttachments } = attachments;

    React.useEffect(() => {
        setSelectedSuggestionIndex(0);
    }, [mentionQuery]);

    React.useEffect(() => {
        setSelectedSuggestionIndex((current) => (
            suggestions.length === 0 ? 0 : Math.min(current, suggestions.length - 1)
        ));
    }, [suggestions.length]);

    const moveSuggestionSelection = useCallback((delta: 1 | -1) => {
        setSelectedSuggestionIndex((current) => (
            suggestions.length === 0
                ? 0
                : (current + delta + suggestions.length) % suggestions.length
        ));
    }, [suggestions.length]);

    const safeSelectedSuggestionIndex = suggestions.length > 0
        ? Math.min(selectedSuggestionIndex, suggestions.length - 1)
        : 0;

    React.useEffect(() => {
        textRef.current = text;
    }, [text]);

    React.useEffect(() => () => {
        if (submitUnlockTimerRef.current !== null) {
            window.clearTimeout(submitUnlockTimerRef.current);
        }
    }, []);

    const submit = useCallback(() => {
        if (disabled) {
            return;
        }
        if (submitLockedRef.current) {
            return;
        }
        const submittedText = textRef.current;
        const submittedAttachments = attachments.attachments;
        const submittedResources = resources;
        if (!submittedText.trim() && submittedAttachments.length === 0 && submittedResources.length === 0) {
            return;
        }
        submitLockedRef.current = true;
        textRef.current = '';
        if (submitUnlockTimerRef.current !== null) {
            window.clearTimeout(submitUnlockTimerRef.current);
        }
        submitUnlockTimerRef.current = window.setTimeout(() => {
            submitLockedRef.current = false;
            submitUnlockTimerRef.current = null;
        }, 250);
        const trimmedText = submittedText.trim();
        if (trimmedText) {
            const previousHistory = historyRef.current;
            historyRef.current = previousHistory[previousHistory.length - 1] === submittedText
                ? previousHistory
                : [...previousHistory, submittedText].slice(-MAX_COMPOSER_HISTORY);
        }
        historyIndexRef.current = null;
        historyDraftRef.current = '';
        onSend(submittedText, submittedAttachments, collectMentions(submittedText, selectedMentions), chatMode, submittedResources.length > 0 ? submittedResources : undefined);
        setText('');
        setMentionQuery(null);
        setSelectedMentions({});
        setResources([]);
        attachments.clearAttachments();
        requestAnimationFrame(() => textareaRef.current?.resize());
    }, [attachments, chatMode, disabled, onSend, resources, selectedMentions]);

    const attachResource = useCallback((selection: ResourceSelection): string | null => {
        const next = selection.attachment;
        if (next) {
            const refusal = attachRefusal(resources, next);
            if (refusal) {
                return t(`chat.mcpResources.refused.${refusal}`, {
                    max: MAX_RESOURCE_ATTACHMENTS,
                    kb: MAX_RESOURCE_TEXT_BYTES / 1024,
                });
            }
            setResources((current) => [...current, next]);
            attachments.setAttachmentError(null);
        }
        for (const image of selection.images) {
            void attachments.appendDataUrl(image.dataUrl, image.name);
        }
        setResourcePickerOpen(false);
        return null;
    }, [attachments, resources, t]);

    // The prompt lands in the composer for the user to edit and send.
    const insertPrompt = useCallback((insertion: PromptInsertion): string | null => {
        const refusal = insertionRefusal(resources, insertion);
        if (refusal) {
            return t(`chat.mcpResources.refused.${refusal}`, {
                max: MAX_RESOURCE_ATTACHMENTS,
                kb: MAX_RESOURCE_TEXT_BYTES / 1024,
            });
        }
        if (insertion.text) {
            const current = textRef.current;
            const next = current.trim() ? `${current.replace(/\s+$/, '')}\n\n${insertion.text}` : insertion.text;
            textRef.current = next;
            setText(next);
        }
        if (insertion.resources.length > 0) {
            setResources((current) => [...current, ...insertion.resources]);
        }
        attachments.setAttachmentError(null);
        for (const image of insertion.images) {
            void attachments.appendDataUrl(image.dataUrl, image.name);
        }
        setPromptPickerOpen(false);
        requestAnimationFrame(() => {
            textareaRef.current?.focus();
            textareaRef.current?.resize();
        });
        return null;
    }, [attachments, resources, t]);

    const updateTextFromHistory = useCallback((nextText: string) => {
        textRef.current = nextText;
        setText(nextText);
        setMentionQuery(null);
        requestAnimationFrame(() => {
            textareaRef.current?.focus();
            textareaRef.current?.resize();
        });
    }, []);

    const navigateHistory = useCallback((direction: 'previous' | 'next') => {
        const history = historyRef.current;
        if (history.length === 0) {
            return false;
        }

        if (direction === 'previous') {
            const currentIndex = historyIndexRef.current;
            if (currentIndex === 0) {
                return false;
            }
            if (currentIndex === null) {
                historyDraftRef.current = text;
                historyIndexRef.current = history.length - 1;
            } else {
                historyIndexRef.current = currentIndex - 1;
            }
            updateTextFromHistory(history[historyIndexRef.current]);
            return true;
        }

        const currentIndex = historyIndexRef.current;
        if (currentIndex === null) {
            return false;
        }
        if (currentIndex === history.length - 1) {
            historyIndexRef.current = null;
            updateTextFromHistory(historyDraftRef.current);
            historyDraftRef.current = '';
            return true;
        }
        historyIndexRef.current = currentIndex + 1;
        updateTextFromHistory(history[historyIndexRef.current]);
        return true;
    }, [text, updateTextFromHistory]);

    const selectSuggestion = useCallback((suggestion: ComposerSuggestion) => {
        const textarea = document.activeElement instanceof HTMLTextAreaElement ? document.activeElement : null;
        const cursor = textarea?.selectionStart ?? textareaDomCursorRef.current;
        const entry = suggestion.kind === 'path'
            ? suggestion.entry
            : { path: suggestion.name, is_dir: false };
        const next = replaceActiveTrigger(text, cursor, entry);
        textRef.current = next.text;
        textareaDomCursorRef.current = next.cursor;
        setText(next.text);
        if (suggestion.kind === 'path') {
            setSelectedMentions((current) => ({
                ...current,
                [suggestion.entry.path]: suggestion.entry,
            }));
        }
        setMentionQuery(suggestion.kind === 'path' && suggestion.entry.is_dir ? suggestion.entry.path : null);
        requestAnimationFrame(() => {
            textareaRef.current?.focus();
            textareaRef.current?.setSelection(next.cursor, next.cursor);
        });
    }, [text]);

    const capture = useCallback((result: CaptureResult, name: string) => {
        setPendingCapture({
            result,
            name,
            dataUrl: `data:${result.mime_type};base64,${result.data}`,
        });
    }, []);

    const addPendingCapture = useCallback(() => {
        if (!pendingCapture) {
            return;
        }
        void attachments.appendCapture(pendingCapture.result, pendingCapture.name).then((added) => {
            if (added) {
                setPendingCapture(null);
            }
        });
    }, [attachments, pendingCapture]);

    const editPendingCapture = useCallback(() => {
        if (!pendingCapture) {
            return;
        }
        setEditingCapture(pendingCapture);
        setPendingCapture(null);
    }, [pendingCapture]);

    const finishEditingCapture = useCallback((dataUrl: string, name: string) => {
        setPendingCapture({
            dataUrl,
            name,
            result: {
                data: extractBase64FromDataUrl(dataUrl),
                width: editingCapture?.result.width ?? 0,
                height: editingCapture?.result.height ?? 0,
                mime_type: extractMimeTypeFromDataUrl(dataUrl) || 'image/png',
            },
        });
        setEditingCapture(null);
    }, [editingCapture]);

    React.useEffect(() => {
        if (!prefillRequest) {
            return;
        }
        textRef.current = prefillRequest.text;
        textareaDomCursorRef.current = prefillRequest.text.length;
        setText(prefillRequest.text);
        setChatMode(prefillRequest.mode);
        replaceAttachments(prefillRequest.attachments ?? []);
        setResources(prefillRequest.resources ?? []);
        setSelectedMentions(Object.fromEntries((prefillRequest.mentions || []).map((mention) => [
            mention.path,
            { path: mention.path, is_dir: mention.is_dir },
        ])));
        onPrefillConsumed?.();
        requestAnimationFrame(() => textareaRef.current?.focus());
    }, [onPrefillConsumed, prefillRequest, replaceAttachments, setChatMode]);

    React.useEffect(() => {
        if (!terminalSnippet) {
            return;
        }
        const fenced = `\`\`\`\n${terminalSnippet.text}\n\`\`\``;
        const current = textRef.current;
        const next = current.trim() ? `${current.replace(/\s+$/, '')}\n\n${fenced}` : fenced;
        textRef.current = next;
        setText(next);
        onTerminalSnippetConsumed?.();
        requestAnimationFrame(() => {
            textareaRef.current?.focus();
            textareaRef.current?.resize();
        });
    }, [onTerminalSnippetConsumed, terminalSnippet]);

    const activeMentionChips = useMemo(() => collectMentions(text, selectedMentions), [selectedMentions, text]);

    return (
        <>
            <div className="shrink-0 border-t border-(--border-subtle) bg-(--bg-panel)">
                <div className="relative px-2 pb-1 pt-1">
                    <ComposerToolbar
                        loading={loading}
                        disabled={disabled}
                        canSend={text.trim().length > 0 || attachments.attachments.length > 0 || resources.length > 0}
                        chatMode={chatMode}
                        setChatMode={setChatMode}
                        models={models}
                        selectedModelId={selectedModelId}
                        setSelectedModelId={setSelectedModelId}
                        attachments={attachments.attachments}
                        attachmentError={attachments.attachmentError}
                        imagesDisabled={isLocalOnly || isGlmModel}
                        imageDisabledReason={imageDisabledReason}
                        onUploadImage={attachments.uploadImages}
                        onRemoveAttachment={attachments.removeAttachment}
                        onCapture={capture}
                        onAttachmentError={attachments.setAttachmentError}
                        onAttachResource={() => setResourcePickerOpen(true)}
                        onUsePrompt={() => setPromptPickerOpen(true)}
                        onSubmit={submit}
                        onStop={onStop}
                    />
                    {resources.length > 0 && (
                        <ul className="flex flex-wrap gap-1.5 px-2 pb-1" aria-label={t('chat.mcpResources.attached')}>
                            {resources.map((resource) => (
                                <li key={resource.id} title={`${resource.server} · ${resource.uri}`} className="inline-flex max-w-full items-center gap-1 rounded-[calc(var(--panel-radius)*0.45)] border border-[color-mix(in_srgb,var(--accent-ai)_24%,transparent)] bg-[color-mix(in_srgb,var(--accent-ai)_10%,transparent)] px-2 py-1 text-[10px] text-(--fg-secondary)">
                                    <span className="truncate">{resource.server}: {resource.name}</span>
                                    <button type="button" aria-label={t('chat.mcpResources.remove', { name: resource.name })} onClick={() => setResources((current) => current.filter((item) => item.id !== resource.id))} className="text-(--fg-tertiary) hover:text-(--fg-primary)">
                                        <X className="h-3 w-3" aria-hidden="true" />
                                    </button>
                                </li>
                            ))}
                        </ul>
                    )}
                    {activeMentionChips.length > 0 && (
                        <div className="flex flex-wrap gap-1.5 px-2 pb-1">
                            {activeMentionChips.map((mention) => (
                                <span key={mention.path} className="inline-flex max-w-full rounded-[calc(var(--panel-radius)*0.45)] border border-[color-mix(in_srgb,var(--accent-mention)_24%,transparent)] bg-[color-mix(in_srgb,var(--accent-mention)_10%,transparent)] px-2 py-1 text-[10px] text-(--accent-mention)">
                                    @{mention.path}
                                </span>
                            ))}
                        </div>
                    )}
                    <div className="relative px-1.5 pb-0 pt-1.5">
                        <MentionSuggestions
                            suggestions={suggestions}
                            selectedIndex={safeSelectedSuggestionIndex}
                            onSelect={selectSuggestion}
                            onHighlight={setSelectedSuggestionIndex}
                        />
                        <div className="relative overflow-hidden rounded-[calc(var(--panel-radius)*0.75)] border border-(--border-subtle) bg-(--bg-app)">
                            <ComposerTextarea
                                ref={textareaRef}
                                text={text}
                                setText={(value) => {
                                    textRef.current = value;
                                    setText(value);
                                }}
                                disabled={disabled}
                                placeholder={chatMode === 'planning' ? t('chat.composer.planPlaceholder') : t('chat.composer.requestPlaceholder')}
                                ariaLabel={t('chat.composer.inputLabel')}
                                showSuggestions={mentionQuery !== null}
                                suggestions={suggestions}
                                selectedSuggestionIndex={safeSelectedSuggestionIndex}
                                onTriggerChange={setMentionQuery}
                                onSelectSuggestion={selectSuggestion}
                                onMoveSuggestionSelection={moveSuggestionSelection}
                                onCursorChange={(cursor) => {
                                    textareaDomCursorRef.current = cursor;
                                }}
                                onSubmit={submit}
                                onNavigateHistory={navigateHistory}
                                onPasteImages={(files) => void attachments.appendFiles(files)}
                            />
                        </div>
                        <div className="flex items-center justify-between border-t border-(--border-subtle)/40 px-2 py-1 text-[10px] text-(--fg-tertiary)">
                            <span>{t('chat.composer.enterToSend')}</span>
                            <span>{t('chat.composer.shiftEnterForNewline')}</span>
                        </div>
                    </div>
                </div>
            </div>
            {pendingCapture && (
                <ScreenshotCapturePreview
                    dataUrl={pendingCapture.dataUrl}
                    name={pendingCapture.name}
                    onAdd={addPendingCapture}
                    onEdit={editPendingCapture}
                    onCancel={() => setPendingCapture(null)}
                />
            )}
            {resourcePickerOpen && (
                <McpResourcePicker onAttach={attachResource} onClose={() => setResourcePickerOpen(false)} />
            )}
            {promptPickerOpen && (
                <McpPromptPicker onInsert={insertPrompt} onClose={() => setPromptPickerOpen(false)} />
            )}
            {editingCapture && (
                <ScreenshotAnnotationModal
                    dataUrl={editingCapture.dataUrl}
                    name={editingCapture.name}
                    onCancel={() => setEditingCapture(null)}
                    onDone={finishEditingCapture}
                />
            )}
        </>
    );
};

export const Composer = React.memo(ComposerComponent);
