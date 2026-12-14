import React, { useEffect, useId, useRef } from 'react';
import { useTranslation } from 'react-i18next';
import { X } from 'lucide-react';

/**
 * ConfirmModal - A reusable modal for confirmation dialogs
 * 
 * Used for:
 * - Delete confirmation
 * - Destructive action warnings
 * - Security and launch-review prompts
 */

interface ConfirmModalProps {
    isOpen: boolean;
    title: string;
    message: string | React.ReactNode;
    confirmLabel?: string;
    cancelLabel?: string;
    confirmVariant?: 'primary' | 'danger';
    onConfirm: () => void;
    onCancel: () => void;
}

const FOCUSABLE_SELECTOR =
    'button:not([disabled]), [href], input:not([disabled]), select:not([disabled]), textarea:not([disabled]), [tabindex]:not([tabindex="-1"])';

export const ConfirmModal: React.FC<ConfirmModalProps> = ({
    isOpen,
    title,
    message,
    confirmLabel,
    cancelLabel,
    confirmVariant = 'primary',
    onConfirm,
    onCancel,
}) => {
    const { t } = useTranslation();
    const titleId = useId();
    const messageId = useId();
    const dialogRef = useRef<HTMLDivElement>(null);
    const cancelButtonRef = useRef<HTMLButtonElement>(null);

    // Capture-phase Escape handling prevents nested ConfirmModals from closing
    // underlying modals (such as SettingsModal). Never bind global Enter -> onConfirm
    // so focused Cancel/Close buttons behave safely via native activation.
    useEffect(() => {
        if (!isOpen) return;

        const previouslyFocused = document.activeElement as HTMLElement | null;
        cancelButtonRef.current?.focus();

        const handleKeyDown = (e: KeyboardEvent) => {
            if (e.key === 'Escape') {
                e.preventDefault();
                e.stopPropagation();
                e.stopImmediatePropagation();
                onCancel();
                return;
            }
            if (e.key === 'Tab' && dialogRef.current) {
                const focusables = Array.from(
                    dialogRef.current.querySelectorAll<HTMLElement>(FOCUSABLE_SELECTOR),
                ).filter((el) => el.offsetParent !== null);
                if (focusables.length === 0) return;
                const first = focusables[0];
                const last = focusables[focusables.length - 1];
                if (e.shiftKey) {
                    if (document.activeElement === first || !dialogRef.current.contains(document.activeElement)) {
                        e.preventDefault();
                        last.focus();
                    }
                } else if (document.activeElement === last || !dialogRef.current.contains(document.activeElement)) {
                    e.preventDefault();
                    first.focus();
                }
            }
        };

        document.addEventListener('keydown', handleKeyDown, true);
        return () => {
            document.removeEventListener('keydown', handleKeyDown, true);
            if (previouslyFocused && typeof previouslyFocused.focus === 'function' && previouslyFocused.isConnected) {
                previouslyFocused.focus();
            }
        };
    }, [isOpen, onCancel]);

    if (!isOpen) return null;

    const confirmButtonClasses = confirmVariant === 'danger'
        ? 'bg-(--state-danger) text-(--fg-bright) hover:brightness-110'
        : 'bg-(--accent-ai) text-(--fg-bright) hover:brightness-110';

    return (
        <div className="fixed inset-0 z-9999 flex items-center justify-center duration-(--transition-fast)">
            {/* Backdrop */}
            <div
                aria-hidden="true"
                className="absolute inset-0 bg-black/70 duration-(--transition-base)"
                onClick={onCancel}
            />

            {/* Modal */}
            <div
                ref={dialogRef}
                role="dialog"
                aria-modal="true"
                aria-labelledby={titleId}
                aria-describedby={messageId}
                className="relative bg-(--surface-overlay) border border-(--focus-ring) rounded-(--radius-dialog) shadow-(--shadow-dialog) w-full max-w-md mx-4 duration-(--transition-base) overflow-hidden"
            >
                {/* Header */}
                <div className="flex items-center justify-between px-4 py-3 border-b border-(--separator-subtle)">
                    <h2 id={titleId} className="text-sm font-semibold text-(--fg-primary)">{title}</h2>
                    <button
                        type="button"
                        aria-label={t('common.close')}
                        onClick={onCancel}
                        className="p-1 text-(--fg-tertiary) hover:text-(--fg-primary) hover:bg-(--row-hover) rounded-(--radius-control) transition-all duration-(--transition-fast)"
                    >
                        <X className="w-4 h-4" aria-hidden="true" />
                    </button>
                </div>

                {/* Content */}
                <div className="p-4">
                    <div id={messageId} className="text-sm text-(--fg-secondary)">
                        {message}
                    </div>
                </div>

                {/* Footer */}
                <div className="flex items-center justify-end gap-2 px-4 py-3 border-t border-(--separator-subtle)">
                    <button
                        ref={cancelButtonRef}
                        type="button"
                        onClick={onCancel}
                        className="px-3 py-1.5 text-xs font-medium text-(--fg-secondary) hover:text-(--fg-primary) hover:bg-(--row-hover) rounded-(--radius-control) transition-all duration-(--transition-fast)"
                    >
                        {cancelLabel ?? t('common.cancel')}
                    </button>
                    <button
                        type="button"
                        onClick={onConfirm}
                        className={`px-3 py-1.5 text-xs font-medium rounded-(--radius-control) transition-all duration-(--transition-fast) ${confirmButtonClasses}`}
                    >
                        {confirmLabel ?? t('common.confirm')}
                    </button>
                </div>
            </div>
        </div>
    );
};
