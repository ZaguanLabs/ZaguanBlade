import React from 'react';
import { useTranslation } from 'react-i18next';
import { AlertTriangle } from 'lucide-react';

export type UnsavedPromptContext = 'quit' | 'closeTabs' | 'switchProject';

export interface ShutdownPromptState {
    files: string[];
    overflowCount: number;
    context?: UnsavedPromptContext;
}

export interface ShutdownSaveErrorState {
    message: string;
    context?: UnsavedPromptContext;
}

interface ShutdownDialogsProps {
    shutdownPrompt: ShutdownPromptState | null;
    shutdownSaveError: ShutdownSaveErrorState | null;
    onPromptDecision: (decision: 'save' | 'discard' | 'cancel') => void;
    onSaveErrorAck: () => void;
}

export const ShutdownDialogs: React.FC<ShutdownDialogsProps> = React.memo(({
    shutdownPrompt,
    shutdownSaveError,
    onPromptDecision,
    onSaveErrorAck,
}) => {
    const { t } = useTranslation();

    return (
        <>
            {shutdownPrompt && (
                <div className="fixed inset-0 z-9999 flex items-center justify-center p-4 duration-(--transition-fast)">
                    <button
                        type="button"
                        aria-label={t('common.cancel')}
                        className="absolute inset-0 bg-(--glass-bg) backdrop-blur-sm"
                        onClick={() => onPromptDecision('cancel')}
                    />
                    <div
                        role="dialog"
                        aria-modal="true"
                        aria-labelledby="shutdown-unsaved-title"
                        className="relative w-full max-w-lg overflow-hidden rounded-(--panel-radius) border border-(--border-focus) bg-(--bg-panel) shadow-(--shadow-xl) duration-(--transition-base)"
                    >
                        <div className="flex items-start gap-3 border-b border-(--border-subtle) bg-(--bg-surface)/70 px-5 py-4">
                            <div className="mt-0.5 flex h-9 w-9 shrink-0 items-center justify-center rounded-[calc(var(--panel-radius)*0.7)] border border-[color-mix(in_srgb,var(--accent-warning)_38%,transparent)] bg-[color-mix(in_srgb,var(--accent-warning)_14%,transparent)] text-(--accent-warning)">
                                <AlertTriangle className="h-5 w-5" aria-hidden="true" />
                            </div>
                            <div className="min-w-0">
                                <h2 id="shutdown-unsaved-title" className="text-base font-semibold text-(--fg-primary)">
                                    {t('editor.unsavedChanges')}
                                </h2>
                                <p className="mt-1 text-sm leading-5 text-(--fg-secondary)">
                                    {t('editor.shutdownUnsaved.summary', {
                                        count: shutdownPrompt.files.length + shutdownPrompt.overflowCount,
                                        fileWord: t((shutdownPrompt.files.length + shutdownPrompt.overflowCount) === 1
                                            ? 'editor.shutdownUnsaved.fileSingular'
                                            : 'editor.shutdownUnsaved.filePlural'),
                                    })}
                                </p>
                            </div>
                        </div>
                        <div className="px-5 py-4">
                            <div className="rounded-[calc(var(--panel-radius)*0.75)] border border-(--border-subtle) bg-(--bg-app)/60 p-3">
                                <ul className="space-y-1.5">
                                    {shutdownPrompt.files.map((file) => (
                                        <li key={file} className="flex items-center gap-2 text-sm text-(--fg-primary)">
                                            <span className="h-1.5 w-1.5 shrink-0 rounded-full bg-(--accent-warning)" />
                                            <span className="min-w-0 truncate font-mono text-xs">{file}</span>
                                        </li>
                                    ))}
                                    {shutdownPrompt.overflowCount > 0 && (
                                        <li className="pl-3.5 text-xs text-(--fg-tertiary)">
                                            {t('editor.shutdownUnsaved.overflowPlain', { count: shutdownPrompt.overflowCount })}
                                        </li>
                                    )}
                                </ul>
                            </div>
                            <p className="mt-4 text-sm text-(--fg-secondary)">
                                {t(
                                    shutdownPrompt.context === 'closeTabs'
                                        ? 'editor.shutdownUnsaved.questionCloseTabs'
                                        : shutdownPrompt.context === 'switchProject'
                                        ? 'editor.shutdownUnsaved.questionSwitchProject'
                                        : 'editor.shutdownUnsaved.question'
                                )}
                            </p>
                        </div>
                        <div className="flex flex-col-reverse gap-2 border-t border-(--border-subtle) bg-(--bg-surface)/40 px-5 py-4 sm:flex-row sm:justify-end">
                            <button
                                type="button"
                                onClick={() => onPromptDecision('cancel')}
                                className="rounded-[calc(var(--panel-radius)*0.55)] px-3 py-2 text-xs font-medium text-(--fg-secondary) transition-all duration-(--transition-fast) hover:bg-(--bg-surface-hover) hover:text-(--fg-primary)"
                            >
                                {t('common.cancel')}
                            </button>
                            <button
                                type="button"
                                onClick={() => onPromptDecision('discard')}
                                className="rounded-[calc(var(--panel-radius)*0.55)] px-3 py-2 text-xs font-medium text-(--fg-secondary) transition-all duration-(--transition-fast) hover:bg-[color-mix(in_srgb,var(--state-danger)_14%,transparent)] hover:text-(--state-danger)"
                            >
                                {t('editor.shutdownUnsaved.dontSave')}
                            </button>
                            <button
                                type="button"
                                onClick={() => onPromptDecision('save')}
                                className="rounded-[calc(var(--panel-radius)*0.55)] bg-(--accent-ai) px-3 py-2 text-xs font-semibold text-(--fg-bright) shadow-(--shadow-sm) transition-all duration-(--transition-fast) hover:brightness-110"
                            >
                                {t('common.save')}
                            </button>
                        </div>
                    </div>
                </div>
            )}

            {shutdownSaveError && (
                <div className="fixed inset-0 z-9999 flex items-center justify-center p-4 duration-(--transition-fast)">
                    <button
                        type="button"
                        aria-label={t('common.ok')}
                        className="absolute inset-0 bg-(--glass-bg) backdrop-blur-sm"
                        onClick={onSaveErrorAck}
                    />
                    <div
                        role="alertdialog"
                        aria-modal="true"
                        aria-labelledby="shutdown-save-error-title"
                        className="relative w-full max-w-md overflow-hidden rounded-(--panel-radius) border border-[color-mix(in_srgb,var(--state-danger)_42%,var(--border-focus))] bg-(--bg-panel) shadow-(--shadow-xl) duration-(--transition-base)"
                    >
                        <div className="flex items-start gap-3 border-b border-(--border-subtle) bg-(--bg-surface)/70 px-5 py-4">
                            <div className="mt-0.5 flex h-9 w-9 shrink-0 items-center justify-center rounded-[calc(var(--panel-radius)*0.7)] border border-[color-mix(in_srgb,var(--state-danger)_38%,transparent)] bg-[color-mix(in_srgb,var(--state-danger)_14%,transparent)] text-(--state-danger)">
                                <AlertTriangle className="h-5 w-5" aria-hidden="true" />
                            </div>
                            <div className="min-w-0">
                                <h2 id="shutdown-save-error-title" className="text-base font-semibold text-(--fg-primary)">
                                    {t('editor.saveFailed')}
                                </h2>
                                <p className="mt-1 text-sm leading-5 text-(--fg-secondary)">
                                    {t(
                                        shutdownSaveError.context === 'closeTabs'
                                            ? 'editor.shutdownUnsaved.saveFailedCloseTabs'
                                            : shutdownSaveError.context === 'switchProject'
                                            ? 'editor.shutdownUnsaved.saveFailedSwitchProject'
                                            : 'editor.shutdownUnsaved.saveFailedSummary'
                                    )}
                                </p>
                            </div>
                        </div>
                        <div className="px-5 py-4">
                            <div className="max-h-40 overflow-auto rounded-[calc(var(--panel-radius)*0.65)] border border-(--border-subtle) bg-(--bg-app)/60 p-3 font-mono text-xs text-(--fg-secondary)">
                                {shutdownSaveError.message}
                            </div>
                        </div>
                        <div className="flex justify-end border-t border-(--border-subtle) bg-(--bg-surface)/40 px-5 py-4">
                            <button
                                type="button"
                                onClick={onSaveErrorAck}
                                className="rounded-[calc(var(--panel-radius)*0.55)] bg-(--accent-ai) px-3 py-2 text-xs font-semibold text-(--fg-bright) shadow-(--shadow-sm) transition-all duration-(--transition-fast) hover:brightness-110"
                            >
                                {t('common.ok')}
                            </button>
                        </div>
                    </div>
                </div>
            )}
        </>
    );
});
