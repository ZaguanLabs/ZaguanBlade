import React, { useCallback, useEffect, useId, useState } from 'react';
import { useTranslation } from 'react-i18next';
import { invoke } from '@tauri-apps/api/core';
import { CheckCircle2, Info } from 'lucide-react';
import type { ModelInfo } from '../../types/chat';
import { formatUnknownBackendError } from '../../utils/backendErrors';
import { SettingsToggle } from './SettingsToggle';
import type { SettingsState } from './types';

interface LocalModelPromptStatus {
    id: string;
    name: string;
    provider?: string;
    has_local_prompt: boolean;
    prompt_file: string | null;
    builtin_kind: string;
}

interface LocalAiSettingsProps {
    settings: SettingsState['localAi'];
    onChange: (updates: Partial<SettingsState['localAi']>) => void;
    onRefreshModels?: () => Promise<ModelInfo[]>;
}

export const LocalAiSettings: React.FC<LocalAiSettingsProps> = ({ settings, onChange, onRefreshModels }) => {
    const { t } = useTranslation();
    const [isTestingOllama, setIsTestingOllama] = useState(false);
    const [ollamaTestResult, setOllamaTestResult] = useState<'idle' | 'success' | 'error'>('idle');
    const [ollamaTestMessage, setOllamaTestMessage] = useState<string | null>(null);
    const [isRefreshingOllama, setIsRefreshingOllama] = useState(false);

    const [isTestingOpenAI, setIsTestingOpenAI] = useState(false);
    const [openaiTestResult, setOpenaiTestResult] = useState<'idle' | 'success' | 'error'>('idle');
    const [openaiTestMessage, setOpenaiTestMessage] = useState<string | null>(null);
    const [isRefreshingOpenAI, setIsRefreshingOpenAI] = useState(false);
    const ollamaUrlId = useId();
    const ollamaCloudApiKeyId = useId();
    const openaiCompatUrlId = useId();

    const [modelStatuses, setModelStatuses] = useState<LocalModelPromptStatus[]>([]);
    const [isLoadingModels, setIsLoadingModels] = useState(false);

    const loadModelStatuses = useCallback(async () => {
        setIsLoadingModels(true);
        try {
            const statuses = await invoke<LocalModelPromptStatus[]>('list_local_models_with_prompt_status');
            setModelStatuses(statuses);
        } catch (e) {
            console.error('[Settings] Failed to load local model prompt status:', e);
        } finally {
            setIsLoadingModels(false);
        }
    }, []);

    useEffect(() => {
        void loadModelStatuses();
    }, [loadModelStatuses]);

    const toggleModelVisibility = (id: string, visible: boolean) => {
        const next = visible
            ? settings.hiddenModels.filter((m) => m !== id)
            : [...settings.hiddenModels, id];
        onChange({ hiddenModels: next });
    };

    const handleTestOllamaConnection = async () => {
        setIsTestingOllama(true);
        setOllamaTestResult('idle');
        setOllamaTestMessage(null);
        try {
            await invoke('test_local_ollama_connection', { ollamaUrl: settings.ollamaUrl });
            setOllamaTestResult('success');
            setOllamaTestMessage(t('settings.connectionSuccessful'));
        } catch (e) {
            setOllamaTestResult('error');
            setOllamaTestMessage(formatUnknownBackendError(e));
        } finally {
            setIsTestingOllama(false);
        }
    };

    const handleRefreshOllamaModels = async () => {
        setIsRefreshingOllama(true);
        try {
            await invoke('refresh_local_ollama_models');
            if (onRefreshModels) {
                await onRefreshModels();
            }
            await loadModelStatuses();
        } catch (e) {
            console.error('[Settings] Failed to refresh Ollama models:', e);
        } finally {
            setIsRefreshingOllama(false);
        }
    };

    const handleTestOpenAIConnection = async () => {
        setIsTestingOpenAI(true);
        setOpenaiTestResult('idle');
        setOpenaiTestMessage(null);
        try {
            await invoke('test_local_openai_compat_connection', { serverUrl: settings.openaiCompatUrl });
            setOpenaiTestResult('success');
            setOpenaiTestMessage(t('settings.connectionSuccessful'));
        } catch (e) {
            setOpenaiTestResult('error');
            setOpenaiTestMessage(formatUnknownBackendError(e));
        } finally {
            setIsTestingOpenAI(false);
        }
    };

    const handleRefreshOpenAIModels = async () => {
        setIsRefreshingOpenAI(true);
        try {
            await invoke('refresh_local_openai_compat_models');
            if (onRefreshModels) {
                await onRefreshModels();
            }
            await loadModelStatuses();
        } catch (e) {
            console.error('[Settings] Failed to refresh OpenAI-compatible models:', e);
        } finally {
            setIsRefreshingOpenAI(false);
        }
    };

    return (
        <div className="space-y-6">
            <div>
                <h3 className="text-base font-semibold text-(--fg-primary) mb-1">{t('settings.localAi.title')}</h3>
                <p className="text-sm text-(--fg-tertiary) mb-4">
                    {t('settings.localAi.description')}
                </p>
            </div>

            {/* Ollama Section */}
            <div className="border border-(--border-default) rounded-[calc(var(--panel-radius)+2px)] p-4 space-y-4 bg-[color-mix(in_srgb,var(--bg-panel)_88%,var(--bg-editor))] shadow-(--shadow-sm)">
                <div className="flex items-center justify-between">
                    <div>
                        <div className="text-sm font-medium text-(--fg-primary)">{t('settings.ollama.title')}</div>
                        <div className="text-xs text-(--fg-tertiary)">
                            {t('settings.ollama.description')}
                        </div>
                    </div>
                    <SettingsToggle
                        checked={settings.ollamaEnabled}
                        onChange={(checked) => onChange({ ollamaEnabled: checked })}
                    />
                </div>

                <div className="space-y-2">
                    <label htmlFor={ollamaUrlId} className="text-xs text-(--fg-secondary) block">{t('settings.serverUrl')}</label>
                    <input
                        id={ollamaUrlId}
                        type="text"
                        value={settings.ollamaUrl}
                        onChange={(e) => onChange({ ollamaUrl: e.target.value })}
                        placeholder={t('settings.ollama.urlPlaceholder')}
                        disabled={!settings.ollamaEnabled}
                        className="w-full rounded-[calc(var(--panel-radius)*0.65)] bg-(--bg-surface) border border-(--border-default) py-2 px-3 text-sm text-(--fg-primary) focus:outline-none focus:border-(--accent-ai) placeholder-(--fg-tertiary) disabled:opacity-60"
                    />
                </div>

                <div className="flex items-center gap-3">
                    <button
                        type="button"
                        onClick={handleTestOllamaConnection}
                        disabled={!settings.ollamaEnabled || isTestingOllama}
                        className="rounded-[calc(var(--panel-radius)*0.55)] px-3 py-1.5 text-xs font-medium border border-(--border-default) text-(--fg-secondary) hover:text-(--fg-primary) hover:bg-(--bg-surface-hover) disabled:opacity-50 disabled:cursor-not-allowed"
                    >
                        {isTestingOllama ? t('settings.testing') : t('settings.testConnection')}
                    </button>
                    <button
                        type="button"
                        onClick={handleRefreshOllamaModels}
                        disabled={!settings.ollamaEnabled || isRefreshingOllama}
                        className="rounded-[calc(var(--panel-radius)*0.55)] px-3 py-1.5 text-xs font-medium border border-(--border-default) text-(--fg-secondary) hover:text-(--fg-primary) hover:bg-(--bg-surface-hover) disabled:opacity-50 disabled:cursor-not-allowed"
                    >
                        {isRefreshingOllama ? t('settings.refreshing') : t('settings.refreshModels')}
                    </button>
                    {ollamaTestMessage && (
                        <span
                            className={`text-xs ${ollamaTestResult === 'success'
                                ? 'text-(--accent-mention)'
                                : 'text-(--state-danger)'
                                }`}
                        >
                            {ollamaTestMessage}
                        </span>
                    )}
                </div>
            </div>

            {/* Ollama Cloud Section */}
            <div className="border border-(--border-default) rounded-[calc(var(--panel-radius)+2px)] p-4 space-y-4 bg-[color-mix(in_srgb,var(--bg-panel)_88%,var(--bg-editor))] shadow-(--shadow-sm)">
                <div className="flex items-center justify-between">
                    <div>
                        <div className="text-sm font-medium text-(--fg-primary)">{t('settings.ollamaCloud.title')}</div>
                        <div className="text-xs text-(--fg-tertiary)">
                            {t('settings.ollamaCloud.description')}
                        </div>
                    </div>
                    <SettingsToggle
                        checked={settings.ollamaCloudEnabled}
                        onChange={(checked) => onChange({ ollamaCloudEnabled: checked })}
                    />
                </div>

                <div className="space-y-2">
                    <label htmlFor={ollamaCloudApiKeyId} className="text-xs text-(--fg-secondary) block">{t('settings.apiKey')}</label>
                    <input
                        id={ollamaCloudApiKeyId}
                        type="password"
                        value={settings.ollamaCloudApiKey}
                        onChange={(e) => onChange({ ollamaCloudApiKey: e.target.value })}
                        placeholder={t('settings.apiKeyPlaceholder')}
                        disabled={!settings.ollamaCloudEnabled}
                        className="w-full rounded-[calc(var(--panel-radius)*0.65)] bg-(--bg-surface) border border-(--border-default) py-2 px-3 text-sm text-(--fg-primary) focus:outline-none focus:border-(--accent-ai) placeholder-(--fg-tertiary) disabled:opacity-60"
                    />
                    <p className="text-xs text-(--fg-tertiary) mt-1">
                        {t('settings.ollamaCloud.apiKeyHelp')}
                    </p>
                </div>
            </div>

            {/* OpenAI-compatible Section */}
            <div className="border border-(--border-default) rounded-[calc(var(--panel-radius)+2px)] p-4 space-y-4 bg-[color-mix(in_srgb,var(--bg-panel)_88%,var(--bg-editor))] shadow-(--shadow-sm)">
                <div className="flex items-center justify-between">
                    <div>
                        <div className="text-sm font-medium text-(--fg-primary)">{t('settings.openaiCompat.title')}</div>
                        <div className="text-xs text-(--fg-tertiary)">
                            {t('settings.openaiCompat.description')}
                        </div>
                    </div>
                    <SettingsToggle
                        checked={settings.openaiCompatEnabled}
                        onChange={(checked) => onChange({ openaiCompatEnabled: checked })}
                    />
                </div>

                <div className="space-y-2">
                    <label htmlFor={openaiCompatUrlId} className="text-xs text-(--fg-secondary) block">{t('settings.serverUrl')}</label>
                    <input
                        id={openaiCompatUrlId}
                        type="text"
                        value={settings.openaiCompatUrl}
                        onChange={(e) => onChange({ openaiCompatUrl: e.target.value })}
                        placeholder={t('settings.openaiCompat.urlPlaceholder')}
                        disabled={!settings.openaiCompatEnabled}
                        className="w-full rounded-[calc(var(--panel-radius)*0.65)] bg-(--bg-surface) border border-(--border-default) py-2 px-3 text-sm text-(--fg-primary) focus:outline-none focus:border-(--accent-ai) placeholder-(--fg-tertiary) disabled:opacity-60"
                    />
                    <p className="text-xs text-(--fg-tertiary) mt-1">
                        {t('settings.openaiCompat.apiKeyHelp')}
                    </p>
                </div>

                <div className="flex items-center gap-3">
                    <button
                        type="button"
                        onClick={handleTestOpenAIConnection}
                        disabled={!settings.openaiCompatEnabled || isTestingOpenAI}
                        className="rounded-[calc(var(--panel-radius)*0.55)] px-3 py-1.5 text-xs font-medium border border-(--border-default) text-(--fg-secondary) hover:text-(--fg-primary) hover:bg-(--bg-surface-hover) disabled:opacity-50 disabled:cursor-not-allowed"
                    >
                        {isTestingOpenAI ? t('settings.testing') : t('settings.testConnection')}
                    </button>
                    <button
                        type="button"
                        onClick={handleRefreshOpenAIModels}
                        disabled={!settings.openaiCompatEnabled || isRefreshingOpenAI}
                        className="rounded-[calc(var(--panel-radius)*0.55)] px-3 py-1.5 text-xs font-medium border border-(--border-default) text-(--fg-secondary) hover:text-(--fg-primary) hover:bg-(--bg-surface-hover) disabled:opacity-50 disabled:cursor-not-allowed"
                    >
                        {isRefreshingOpenAI ? t('settings.refreshing') : t('settings.refreshModels')}
                    </button>
                    {openaiTestMessage && (
                        <span
                            className={`text-xs ${openaiTestResult === 'success'
                                ? 'text-(--accent-mention)'
                                : 'text-(--state-danger)'
                                }`}
                        >
                            {openaiTestMessage}
                        </span>
                    )}
                </div>
            </div>

            {/* Models to display in the model selector */}
            <div className="border border-(--border-default) rounded-[calc(var(--panel-radius)+2px)] p-4 space-y-3 bg-[color-mix(in_srgb,var(--bg-panel)_88%,var(--bg-editor))] shadow-(--shadow-sm)">
                <div className="flex items-center justify-between gap-3">
                    <div>
                        <div className="text-sm font-medium text-(--fg-primary)">{t('settings.localAiModels.title')}</div>
                        <div className="text-xs text-(--fg-tertiary)">{t('settings.localAiModels.description')}</div>
                    </div>
                    <button
                        type="button"
                        onClick={loadModelStatuses}
                        disabled={isLoadingModels}
                        className="rounded-[calc(var(--panel-radius)*0.55)] px-3 py-1.5 text-xs font-medium border border-(--border-default) text-(--fg-secondary) hover:text-(--fg-primary) hover:bg-(--bg-surface-hover) disabled:opacity-50 disabled:cursor-not-allowed shrink-0"
                    >
                        {isLoadingModels ? t('settings.refreshing') : t('settings.localAiModels.refresh')}
                    </button>
                </div>

                {modelStatuses.length === 0 ? (
                    <p className="text-xs text-(--fg-tertiary)">
                        {isLoadingModels ? t('settings.localAiModels.loading') : t('settings.localAiModels.empty')}
                    </p>
                ) : (
                    <ul className="rounded-[calc(var(--panel-radius)*0.65)] border border-(--border-default) overflow-hidden divide-y divide-(--border-default)">
                        {modelStatuses.map((model) => {
                            const isVisible = !settings.hiddenModels.includes(model.id);
                            const checkboxId = `model-visible-${model.id}`;
                            return (
                                <li key={model.id} className="flex items-center gap-3 px-3 py-2 bg-(--bg-surface)">
                                    <input
                                        type="checkbox"
                                        id={checkboxId}
                                        checked={isVisible}
                                        onChange={(e) => toggleModelVisibility(model.id, e.target.checked)}
                                        className="h-4 w-4 shrink-0 accent-(--accent-ai) cursor-pointer"
                                    />
                                    <label htmlFor={checkboxId} className="flex-1 min-w-0 cursor-pointer">
                                        <span className="block truncate text-sm text-(--fg-primary)">{model.name}</span>
                                    </label>
                                    {model.has_local_prompt ? (
                                        <span
                                            className="inline-flex items-center gap-1 text-xs text-(--accent-mention) shrink-0 max-w-[45%]"
                                            title={t('settings.localAiModels.customPromptTooltip', { file: model.prompt_file ?? '' })}
                                        >
                                            <CheckCircle2 className="w-3.5 h-3.5 shrink-0" aria-hidden="true" />
                                            <span className="truncate">{model.prompt_file}</span>
                                        </span>
                                    ) : (
                                        <span
                                            className="inline-flex items-center gap-1 text-xs text-(--fg-tertiary) shrink-0"
                                            title={t('settings.localAiModels.builtinPromptTooltip')}
                                        >
                                            <Info className="w-3.5 h-3.5 shrink-0" aria-hidden="true" />
                                            {t('settings.localAiModels.builtinPrompt')}
                                        </span>
                                    )}
                                </li>
                            );
                        })}
                    </ul>
                )}
            </div>
        </div>
    );
};
