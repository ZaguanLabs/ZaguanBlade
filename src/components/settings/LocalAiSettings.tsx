import React, { useCallback, useEffect, useId, useRef, useState } from 'react';
import { useTranslation } from 'react-i18next';
import { invoke } from '@tauri-apps/api/core';
import { CheckCircle2, Eye, EyeOff, FileCode2, Loader2, RefreshCw } from 'lucide-react';
import type { ModelInfo } from '../../types/chat';
import type { LocalAiConfig } from '../../types/settings';
import { formatUnknownBackendError } from '../../utils/backendErrors';
import { SettingsToggle } from './SettingsToggle';
import {
    SettingsBadge,
    SettingsGroup,
    SettingsRow,
    SettingsSectionHeader,
    settingsInputClass,
    settingsSubtleButtonClass,
} from './SettingsPrimitives';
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

    const [showOllamaCloudKey, setShowOllamaCloudKey] = useState(false);

    const [isTestingOpenAI, setIsTestingOpenAI] = useState(false);
    const [openaiTestResult, setOpenaiTestResult] = useState<'idle' | 'success' | 'error'>('idle');
    const [openaiTestMessage, setOpenaiTestMessage] = useState<string | null>(null);
    const [isRefreshingOpenAI, setIsRefreshingOpenAI] = useState(false);

    const ollamaLabelId = useId();
    const ollamaUrlId = useId();
    const ollamaCloudLabelId = useId();
    const ollamaCloudApiKeyId = useId();
    const openaiLabelId = useId();
    const openaiCompatUrlId = useId();

    const [modelStatuses, setModelStatuses] = useState<LocalModelPromptStatus[]>([]);
    const [isLoadingModels, setIsLoadingModels] = useState(false);
    const settingsRef = useRef(settings);
    settingsRef.current = settings;

    const buildDraftPayload = useCallback((): LocalAiConfig => {
        const current = settingsRef.current;
        return {
            ollama_enabled: current.ollamaEnabled,
            ollama_url: current.ollamaUrl,
            ollama_cloud_enabled: current.ollamaCloudEnabled,
            ollama_cloud_api_key: current.ollamaCloudApiKey,
            has_ollama_cloud_api_key: current.hasOllamaCloudApiKey,
            clear_ollama_cloud_api_key: current.clearOllamaCloudApiKey,
            openai_compat_enabled: current.openaiCompatEnabled,
            openai_compat_url: current.openaiCompatUrl,
            hidden_local_models: current.hiddenModels,
        };
    }, []);

    const loadModelStatuses = useCallback(async (options?: { useDraft?: boolean; throwOnError?: boolean }) => {
        setIsLoadingModels(true);
        try {
            const statuses = await invoke<LocalModelPromptStatus[]>(
                'list_local_models_with_prompt_status',
                options?.useDraft ? { draftSettings: buildDraftPayload() } : {},
            );
            setModelStatuses(statuses);
        } catch (e) {
            console.error('[Settings] Failed to load local model prompt status:', e);
            if (options?.throwOnError) {
                throw e;
            }
        } finally {
            setIsLoadingModels(false);
        }
    }, [buildDraftPayload]);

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
            await invoke('test_local_ollama_connection', {
                ollamaUrl: settings.ollamaUrl,
                ollamaCloudEnabled: settings.ollamaCloudEnabled,
                ...(settings.ollamaCloudApiKey.trim().length > 0
                    ? { ollamaCloudApiKey: settings.ollamaCloudApiKey.trim() }
                    : {}),
            });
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
        setOllamaTestMessage(null);
        try {
            await invoke('refresh_local_ollama_models');
            await loadModelStatuses({ useDraft: true, throwOnError: true });
            if (onRefreshModels) {
                await onRefreshModels();
            }
        } catch (e) {
            setOllamaTestResult('error');
            setOllamaTestMessage(formatUnknownBackendError(e));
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
        setOpenaiTestMessage(null);
        try {
            await invoke('refresh_local_openai_compat_models');
            await loadModelStatuses({ useDraft: true, throwOnError: true });
            if (onRefreshModels) {
                await onRefreshModels();
            }
        } catch (e) {
            setOpenaiTestResult('error');
            setOpenaiTestMessage(formatUnknownBackendError(e));
        } finally {
            setIsRefreshingOpenAI(false);
        }
    };

    const visibleModelCount = modelStatuses.filter((m) => !settings.hiddenModels.includes(m.id)).length;

    return (
        <div className="space-y-6">
            <SettingsSectionHeader
                title={t('settings.localAi.title')}
                description={t('settings.localAi.description')}
            />

            {/* Providers Group with Progressive Disclosure */}
            <SettingsGroup title={t('settings.localAi.providersGroup')}>
                {/* Ollama (Local) */}
                <div>
                    <SettingsRow
                        labelId={ollamaLabelId}
                        label={t('settings.ollama.title')}
                        description={t('settings.ollama.description')}
                        control={
                            <SettingsToggle
                                checked={settings.ollamaEnabled}
                                ariaLabelledBy={ollamaLabelId}
                                onChange={(checked) => onChange({ ollamaEnabled: checked })}
                            />
                        }
                    />
                    {settings.ollamaEnabled && (
                        <div className="space-y-2.5 border-t border-(--border-subtle) bg-(--bg-editor)/45 px-4 py-3">
                            <div className="space-y-1">
                                <label htmlFor={ollamaUrlId} className="block text-xs font-medium text-(--fg-secondary)">
                                    {t('settings.serverUrl')}
                                </label>
                                <input
                                    id={ollamaUrlId}
                                    type="text"
                                    spellCheck={false}
                                    value={settings.ollamaUrl}
                                    onChange={(e) => onChange({ ollamaUrl: e.target.value })}
                                    placeholder={t('settings.ollama.urlPlaceholder')}
                                    className={`${settingsInputClass} font-mono`}
                                />
                            </div>
                            <div className="flex flex-wrap items-center gap-2">
                                <button
                                    type="button"
                                    onClick={handleTestOllamaConnection}
                                    disabled={isTestingOllama}
                                    className={settingsSubtleButtonClass}
                                >
                                    {isTestingOllama && <Loader2 className="h-3 w-3 animate-spin" aria-hidden="true" />}
                                    {isTestingOllama ? t('settings.testing') : t('settings.testConnection')}
                                </button>
                                <button
                                    type="button"
                                    onClick={handleRefreshOllamaModels}
                                    disabled={isRefreshingOllama}
                                    className={settingsSubtleButtonClass}
                                >
                                    <RefreshCw className={`h-3 w-3 ${isRefreshingOllama ? 'animate-spin' : ''}`} aria-hidden="true" />
                                    {isRefreshingOllama ? t('settings.refreshing') : t('settings.refreshModels')}
                                </button>
                                {ollamaTestMessage && (
                                    <span
                                        role="status"
                                        className={`text-xs ${
                                            ollamaTestResult === 'success'
                                                ? 'text-(--accent-green)'
                                                : 'text-(--state-danger)'
                                        }`}
                                    >
                                        {ollamaTestMessage}
                                    </span>
                                )}
                            </div>
                        </div>
                    )}
                </div>

                {/* Ollama Cloud */}
                <div>
                    <SettingsRow
                        labelId={ollamaCloudLabelId}
                        label={t('settings.ollamaCloud.title')}
                        description={t('settings.ollamaCloud.description')}
                        control={
                            <SettingsToggle
                                checked={settings.ollamaCloudEnabled}
                                ariaLabelledBy={ollamaCloudLabelId}
                                onChange={(checked) => onChange({ ollamaCloudEnabled: checked })}
                            />
                        }
                    />
                    {settings.ollamaCloudEnabled && (
                        <div className="space-y-1.5 border-t border-(--border-subtle) bg-(--bg-editor)/45 px-4 py-3">
                            <div className="flex items-center justify-between gap-2">
                                <label htmlFor={ollamaCloudApiKeyId} className="block text-xs font-medium text-(--fg-secondary)">
                                    {t('settings.apiKey')}
                                </label>
                                {settings.hasOllamaCloudApiKey && !settings.clearOllamaCloudApiKey && (
                                    <button
                                        type="button"
                                        onClick={() =>
                                            onChange({
                                                ollamaCloudApiKey: '',
                                                hasOllamaCloudApiKey: false,
                                                clearOllamaCloudApiKey: true,
                                            })
                                        }
                                        className="text-[11px] font-medium text-(--fg-tertiary) transition-colors hover:text-(--state-danger) cursor-pointer"
                                    >
                                        {t('settings.ollamaCloud.clearSavedApiKey')}
                                    </button>
                                )}
                            </div>
                            <div className="relative">
                                <input
                                    id={ollamaCloudApiKeyId}
                                    type={showOllamaCloudKey ? 'text' : 'password'}
                                    spellCheck={false}
                                    autoComplete="off"
                                    value={settings.ollamaCloudApiKey}
                                    onChange={(e) =>
                                        onChange({
                                            ollamaCloudApiKey: e.target.value,
                                            clearOllamaCloudApiKey: false,
                                        })
                                    }
                                    placeholder={
                                        settings.hasOllamaCloudApiKey && !settings.clearOllamaCloudApiKey
                                            ? t('settings.ollamaCloud.apiKeyStoredPlaceholder')
                                            : t('settings.apiKeyPlaceholder')
                                    }
                                    className={`${settingsInputClass} pr-9 font-mono`}
                                />
                                <button
                                    type="button"
                                    aria-label={showOllamaCloudKey ? t('settings.account.hideApiKey') : t('settings.account.showApiKey')}
                                    aria-pressed={showOllamaCloudKey}
                                    onClick={() => setShowOllamaCloudKey((v) => !v)}
                                    className="absolute right-2 top-1/2 -translate-y-1/2 rounded-(--radius-control) p-1 text-(--fg-tertiary) transition-colors hover:text-(--fg-primary) cursor-pointer"
                                >
                                    {showOllamaCloudKey ? (
                                        <EyeOff className="h-3.5 w-3.5" aria-hidden="true" />
                                    ) : (
                                        <Eye className="h-3.5 w-3.5" aria-hidden="true" />
                                    )}
                                </button>
                            </div>
                            <p className="text-xs text-(--fg-tertiary)">
                                {t('settings.ollamaCloud.apiKeyHelp')}
                            </p>
                        </div>
                    )}
                </div>

                {/* OpenAI-compatible Server */}
                <div>
                    <SettingsRow
                        labelId={openaiLabelId}
                        label={t('settings.openaiCompat.title')}
                        description={t('settings.openaiCompat.description')}
                        control={
                            <SettingsToggle
                                checked={settings.openaiCompatEnabled}
                                ariaLabelledBy={openaiLabelId}
                                onChange={(checked) => onChange({ openaiCompatEnabled: checked })}
                            />
                        }
                    />
                    {settings.openaiCompatEnabled && (
                        <div className="space-y-2.5 border-t border-(--border-subtle) bg-(--bg-editor)/45 px-4 py-3">
                            <div className="space-y-1">
                                <label htmlFor={openaiCompatUrlId} className="block text-xs font-medium text-(--fg-secondary)">
                                    {t('settings.serverUrl')}
                                </label>
                                <input
                                    id={openaiCompatUrlId}
                                    type="text"
                                    spellCheck={false}
                                    value={settings.openaiCompatUrl}
                                    onChange={(e) => onChange({ openaiCompatUrl: e.target.value })}
                                    placeholder={t('settings.openaiCompat.urlPlaceholder')}
                                    className={`${settingsInputClass} font-mono`}
                                />
                                <p className="text-xs text-(--fg-tertiary)">
                                    {t('settings.openaiCompat.apiKeyHelp')}
                                </p>
                            </div>
                            <div className="flex flex-wrap items-center gap-2">
                                <button
                                    type="button"
                                    onClick={handleTestOpenAIConnection}
                                    disabled={isTestingOpenAI}
                                    className={settingsSubtleButtonClass}
                                >
                                    {isTestingOpenAI && <Loader2 className="h-3 w-3 animate-spin" aria-hidden="true" />}
                                    {isTestingOpenAI ? t('settings.testing') : t('settings.testConnection')}
                                </button>
                                <button
                                    type="button"
                                    onClick={handleRefreshOpenAIModels}
                                    disabled={isRefreshingOpenAI}
                                    className={settingsSubtleButtonClass}
                                >
                                    <RefreshCw className={`h-3 w-3 ${isRefreshingOpenAI ? 'animate-spin' : ''}`} aria-hidden="true" />
                                    {isRefreshingOpenAI ? t('settings.refreshing') : t('settings.refreshModels')}
                                </button>
                                {openaiTestMessage && (
                                    <span
                                        role="status"
                                        className={`text-xs ${
                                            openaiTestResult === 'success'
                                                ? 'text-(--accent-green)'
                                                : 'text-(--state-danger)'
                                        }`}
                                    >
                                        {openaiTestMessage}
                                    </span>
                                )}
                            </div>
                        </div>
                    )}
                </div>
            </SettingsGroup>

            {/* Discovered Models Visibility */}
            <SettingsGroup
                title={t('settings.localAiModels.title')}
                action={
                    <div className="flex items-center gap-2">
                        {modelStatuses.length > 0 && (
                            <span className="font-mono text-[11px] tabular-nums text-(--fg-tertiary)">
                                {visibleModelCount}/{modelStatuses.length}
                            </span>
                        )}
                        <button
                            type="button"
                            onClick={() => void loadModelStatuses({ useDraft: true })}
                            disabled={isLoadingModels}
                            className="inline-flex items-center gap-1 text-xs font-medium text-(--fg-secondary) transition-colors hover:text-(--fg-primary) disabled:opacity-50 cursor-pointer"
                        >
                            <RefreshCw className={`h-3 w-3 ${isLoadingModels ? 'animate-spin' : ''}`} aria-hidden="true" />
                            {isLoadingModels ? t('settings.refreshing') : t('settings.localAiModels.refresh')}
                        </button>
                    </div>
                }
            >
                <div className="px-4 py-2.5 text-xs text-(--fg-tertiary)">
                    {t('settings.localAiModels.description')}
                </div>

                {modelStatuses.length === 0 ? (
                    <div className="px-4 py-4 text-xs text-(--fg-tertiary)">
                        {isLoadingModels ? t('settings.localAiModels.loading') : t('settings.localAiModels.empty')}
                    </div>
                ) : (
                    <ul className="divide-y divide-(--border-subtle)">
                        {modelStatuses.map((model) => {
                            const isVisible = !settings.hiddenModels.includes(model.id);
                            const checkboxId = `model-visible-${model.id}`;
                            return (
                                <li
                                    key={model.id}
                                    className="flex items-center gap-3 px-4 py-2.5 transition-colors hover:bg-(--bg-surface)/50"
                                >
                                    <input
                                        type="checkbox"
                                        id={checkboxId}
                                        checked={isVisible}
                                        onChange={(e) => toggleModelVisibility(model.id, e.target.checked)}
                                        className="h-3.5 w-3.5 shrink-0 cursor-pointer accent-(--accent-ai)"
                                    />
                                    <label htmlFor={checkboxId} className="min-w-0 flex-1 cursor-pointer">
                                        <span className="block truncate text-[13px] text-(--fg-primary)">{model.name}</span>
                                    </label>
                                    {model.has_local_prompt ? (
                                        <SettingsBadge
                                            tone="success"
                                            className="max-w-[45%] shrink-0"
                                        >
                                            <CheckCircle2 className="h-3 w-3 shrink-0" aria-hidden="true" />
                                            <span
                                                className="truncate font-mono"
                                                title={t('settings.localAiModels.customPromptTooltip', { file: model.prompt_file ?? '' })}
                                            >
                                                {model.prompt_file}
                                            </span>
                                        </SettingsBadge>
                                    ) : (
                                        <span
                                            className="inline-flex shrink-0 items-center gap-1 text-[11px] text-(--fg-tertiary)"
                                            title={t('settings.localAiModels.builtinPromptTooltip')}
                                        >
                                            <FileCode2 className="h-3 w-3 shrink-0 opacity-70" aria-hidden="true" />
                                            {t('settings.localAiModels.builtinPrompt')}
                                        </span>
                                    )}
                                </li>
                            );
                        })}
                    </ul>
                )}
            </SettingsGroup>
        </div>
    );
};
