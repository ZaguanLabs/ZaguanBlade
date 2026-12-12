import React, { useState } from 'react';
import { useTranslation } from 'react-i18next';
import { Save, X, FileText } from 'lucide-react';
import { invoke } from '@tauri-apps/api/core';
import { ScrollArea } from './ui/ScrollArea';
import { MarkdownRenderer } from './MarkdownRenderer';

interface DocumentViewerProps {
  documentId: string;
  title: string;
  content: string;
  isEphemeral: boolean;
  suggestedName?: string;
  onClose: () => void;
  onSave?: (path: string) => void;
  onImplementPlan?: (planText: string) => void;
}

export const DocumentViewer: React.FC<DocumentViewerProps> = ({
  documentId,
  title,
  content,
  isEphemeral,
  suggestedName,
  onClose,
  onSave,
  onImplementPlan,
}) => {
  const { t } = useTranslation();
  const [isSaving, setIsSaving] = useState(false);
  const trimmedContent = content.trim();
  const sourceName = `${suggestedName || ''} ${title}`.toLowerCase();
  const looksLikePlanDocument = sourceName.includes('plan') || /^\s*#{1,6}\s*plan\b/im.test(content);
  const canImplementPlan = Boolean(onImplementPlan && trimmedContent && looksLikePlanDocument);

  const handleSave = async () => {
    if (!isEphemeral) return;

    console.debug('[DocumentViewer] Starting save process for:', documentId);

    setIsSaving(true);
    try {
      const filename = suggestedName || 'document.md';
      console.debug('[DocumentViewer] Saving document to project root:', filename);

      const savedPath = await invoke<string>('save_ephemeral_document_to_workspace', {
        id: documentId,
        filename,
      });

      console.debug('[DocumentViewer] Document saved successfully to:', savedPath);
      if (onSave) {
        onSave(savedPath);
      }
    } catch (error) {
      console.error('[DocumentViewer] Failed to save document:', error);
    } finally {
      setIsSaving(false);
    }
  };

  const handleClose = async () => {
    if (isEphemeral) {
      try {
        await invoke('close_ephemeral_document', { id: documentId });
      } catch (error) {
        console.error('Failed to close ephemeral document:', error);
      }
    }
    onClose();
  };

  return (
    <div className="flex flex-col h-full bg-(--bg-editor)">
      {/* Header */}
      <div className="flex items-center justify-between px-4 py-2 border-b border-(--border-subtle) bg-(--bg-panel)/60">
        <div className="flex items-center gap-2">
          <FileText aria-hidden="true" className="w-4 h-4 text-(--accent-mention)" />
          <span className="text-sm font-medium text-(--fg-primary)">{title}</span>
          {isEphemeral && (
            <span className="text-xs px-2 py-0.5 rounded-[calc(var(--panel-radius)*0.35)] bg-[color-mix(in_srgb,var(--accent-warning)_10%,transparent)] text-(--accent-warning) border border-(--accent-warning)/20">
              {t('editor.unsavedBadge')}
            </span>
          )}
        </div>

        <div className="flex items-center gap-2">
          {canImplementPlan && (
            <button
              type="button"
              onClick={() => onImplementPlan?.(trimmedContent)}
              className="flex items-center gap-1.5 px-3 py-1.5 text-xs rounded-[calc(var(--panel-radius)*0.45)] bg-[color-mix(in_srgb,var(--accent-mention)_10%,transparent)] text-(--accent-mention) hover:bg-[color-mix(in_srgb,var(--accent-mention)_18%,transparent)] border border-(--accent-mention)/25 transition-colors"
            >
              {t('chat.implement')}
            </button>
          )}
          {isEphemeral && (
            <button
              type="button"
              onClick={handleSave}
              disabled={isSaving}
              className="flex items-center gap-1.5 px-3 py-1.5 text-xs rounded-[calc(var(--panel-radius)*0.45)] bg-[color-mix(in_srgb,var(--accent-mention)_10%,transparent)] text-(--accent-mention) hover:bg-[color-mix(in_srgb,var(--accent-mention)_18%,transparent)] border border-(--accent-mention)/20 transition-colors disabled:opacity-50"
            >
              <Save aria-hidden="true" className="w-3.5 h-3.5" />
              {isSaving ? t('statusBar.saving') : t('common.save')}
            </button>
          )}
          <button
            type="button"
            onClick={handleClose}
            aria-label={t('common.close')}
            className="p-1.5 rounded-[calc(var(--panel-radius)*0.4)] hover:bg-(--bg-surface-hover) text-(--fg-tertiary) hover:text-(--fg-primary) transition-colors"
          >
            <X aria-hidden="true" className="w-4 h-4" />
          </button>
        </div>
      </div>

      {/* Content */}
      <ScrollArea className="flex-1 overflow-auto">
        <div className="max-w-4xl mx-auto px-6 py-8">
          <MarkdownRenderer content={content} />
        </div>
      </ScrollArea>
    </div>
  );
};
