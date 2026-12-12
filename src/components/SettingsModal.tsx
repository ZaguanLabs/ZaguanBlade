import React, { useCallback, useEffect, useId, useRef, useState } from 'react';
import { useTranslation } from 'react-i18next';
import { invoke } from '@tauri-apps/api/core';
import { emit } from '@tauri-apps/api/event';
import {
    ChevronRight,
    Database,
    Info,
    Key,
    Loader2,
    Palette,
    Server,
    Smartphone,
    X,
    Zap,
} from 'lucide-react';
import type { BackendSettings, LocalAiConfig, RemoteAiConfig } from '../types/settings';
import type { IntegrationConfigSnapshot } from '../types/integrations';
import type { ModelInfo } from '../types/chat';
import { integrationErrorKey } from '../utils/integrationSettings';
import { saveSettingsChanges, type SettingsPayload } from '../utils/settingsPersistence';
import { projectSettingsFromBackend, projectSettingsToBackend } from '../utils/projectSettings';
import i18n, { normalizeAppLanguage } from '../i18n';
import { formatUnknownBackendError } from '../utils/backendErrors';
import { ScrollArea } from './ui/ScrollArea';
import { ConfirmModal } from './ui/Modal';
import { IntegrationSettings } from './settings/IntegrationSettings';
import { ConfigurationSettings } from './settings/ConfigurationSettings';
import { LocalAiSettings } from './settings/LocalAiSettings';
import { StorageSettings } from './settings/StorageSettings';
import { ContextSettings } from './settings/ContextSettings';
import { AboutSettings } from './settings/AboutSettings';
import { RemoteSettings } from './settings/RemoteSettings';
import { AccountSettings } from './settings/AccountSettings';
import {
    backendLocalToFrontend,
    backendRemoteToFrontend,
    defaultSettings,
    frontendLocalToBackend,
    frontendRemoteToBackend,
    type SettingsSection,
    type SettingsState,
} from './settings/types';

export type { SettingsSection };

interface SettingsModalProps {
    isOpen: boolean;
    onClose: () => void;
    initialSection?: SettingsSection;
    workspacePath?: string | null;
    onRefreshModels?: () => Promise<ModelInfo[]>;
}

export const SettingsModal: React.FC<SettingsModalProps> = ({ isOpen, onClose, initialSection, workspacePath, onRefreshModels }) => {
    const { t } = useTranslation();
    const titleId = useId();
    const subtitleId = useId();
    const [settings, setSettings] = useState<SettingsState>(defaultSettings);
    const [loadedSettings, setLoadedSettings] = useState<SettingsState>(defaultSettings);
    const [activeSection, setActiveSection] = useState<SettingsSection>('configuration');
    const [hasChanges, setHasChanges] = useState(false);
    const [isLoading, setIsLoading] = useState(false);
    const [isSaving, setIsSaving] = useState(false);
    const [error, setError] = useState<string | null>(null);
    const [showDiscardConfirm, setShowDiscardConfirm] = useState(false);
    const [integrationRevision, setIntegrationRevision] = useState<string | null>(null);
    const [isLoaded, setIsLoaded] = useState(false);
    const [reloadCount, setReloadCount] = useState(0);
    const settingsSession = useRef(0);

    // Intercept close requests: if there are unsaved changes, confirm before discarding.
    const requestClose = useCallback(() => {
        if (isSaving) return;
        if (hasChanges) {
            setShowDiscardConfirm(true);
        } else {
            onClose();
        }
    }, [hasChanges, isSaving, onClose]);

    useEffect(() => {
        if (!isOpen) return;

        const handleKeyDown = (e: KeyboardEvent) => {
            // While the discard confirm is open, let it own Escape (it cancels itself).
            if (e.key === 'Escape' && !showDiscardConfirm) {
                requestClose();
            }
        };

        document.addEventListener('keydown', handleKeyDown);
        return () => document.removeEventListener('keydown', handleKeyDown);
    }, [isOpen, showDiscardConfirm, requestClose]);

    useEffect(() => {
        if (!isOpen) return;

        const sessionRef = settingsSession;
        const session = ++sessionRef.current;
        let cancelled = false;
        const loadSettings = async () => {
            setIsLoading(true);
            setIsLoaded(false);
            setIsSaving(false);
            setError(null);
            setHasChanges(false);
            setIntegrationRevision(null);
            try {
                const [remoteSettings, localSettings, integrations] = await Promise.all([
                    invoke<RemoteAiConfig>('get_remote_ai_settings'),
                    invoke<LocalAiConfig>('get_local_ai_settings'),
                    invoke<IntegrationConfigSnapshot>('get_integration_settings')
                        .catch(error => { throw new Error(i18n.t(integrationErrorKey(error))); }),
                ]);
                let mergedSettings = {
                    ...defaultSettings,
                    ...backendRemoteToFrontend(remoteSettings),
                    ...backendLocalToFrontend(localSettings),
                    integrationConfig: integrations.config,
                };
                if (workspacePath) {
                    try {
                        const backendSettings = await invoke<BackendSettings>('load_project_settings', {
                            projectPath: workspacePath,
                        });
                        mergedSettings = { ...mergedSettings, ...projectSettingsFromBackend(backendSettings) };
                    } catch (error) {
                        // A new workspace has no settings yet. Corrupt or unreadable
                        // files must be reported instead of overwritten with defaults.
                        if (error !== 'Settings file does not exist') throw error;
                    }
                }
                if (cancelled || session !== settingsSession.current) return;
                setSettings(mergedSettings);
                setLoadedSettings(mergedSettings);
                setIntegrationRevision(integrations.revision);
                setIsLoaded(true);
                setShowDiscardConfirm(false);
            } catch (error) {
                if (!cancelled && session === settingsSession.current) {
                    setError(formatUnknownBackendError(error));
                }
            } finally {
                if (!cancelled && session === settingsSession.current) setIsLoading(false);
            }
        };
        void loadSettings();
        return () => { cancelled = true; ++sessionRef.current; };
    }, [isOpen, workspacePath, reloadCount]);

    useEffect(() => {
        if (!isOpen) return;
        setActiveSection(initialSection ?? 'configuration');
    }, [initialSection, isOpen]);

    const updateSettings = <K extends 'storage' | 'context' | 'privacy' | 'editor' | 'configuration' | 'account' | 'localAi'>(
        section: K,
        updates: Partial<SettingsState[K]>
    ) => {
        setSettings(prev => ({
            ...prev,
            [section]: { ...prev[section], ...updates },
        }));
        setHasChanges(true);
    };

    const syncSavedRemoteAccount = useCallback((remoteSettings: RemoteAiConfig) => {
        const { account } = backendRemoteToFrontend(remoteSettings);
        setSettings(prev => ({ ...prev, account }));
        setLoadedSettings(prev => ({ ...prev, account }));
    }, []);

    /** Saves every draft change and keeps Settings open. Resolves true once
     * everything is written, false when nothing was saved or saving failed. */
    const saveChanges = async (): Promise<boolean> => {
        if (isSaving || isLoading || !isLoaded || !hasChanges || integrationRevision === null) return false;
        const session = settingsSession.current;

        const settingsSnapshot = settings;
        const loadedSettingsSnapshot = loadedSettings;
        const workspacePathSnapshot = workspacePath;
        const refreshModels = onRefreshModels;

        setIsSaving(true);
        setError(null);

        try {
            const payload = (value: SettingsState): SettingsPayload => ({
                remote: frontendRemoteToBackend(value),
                local: frontendLocalToBackend(value),
                project: projectSettingsToBackend(value),
                integrations: value.integrationConfig,
            });
            await saveSettingsChanges(payload(settingsSnapshot), payload(loadedSettingsSnapshot), workspacePathSnapshot, integrationRevision, {
                invoke: async <T,>(command: string, args: Record<string, unknown>): Promise<T> => {
                    try { return await invoke<T>(command, args); }
                    catch (error) {
                        if (command === 'save_integration_settings') {
                            throw Object.assign(new Error(i18n.t(integrationErrorKey(error))), { cause: error });
                        }
                        throw error;
                    }
                },
                emit: event => emit(event),
                changeLanguage: language => i18n.changeLanguage(normalizeAppLanguage(language)),
                integrationSaved: revision => {
                    if (session === settingsSession.current) setIntegrationRevision(revision);
                },
                refreshModels,
            });

            if (session !== settingsSession.current) return false;
            setLoadedSettings(settingsSnapshot);
            setHasChanges(false);
            return true;
        } catch (error) {
            if (session === settingsSession.current) setError(formatUnknownBackendError(error));
            return false;
        } finally {
            if (session === settingsSession.current) setIsSaving(false);
        }
    };

    const handleSave = () => {
        void saveChanges().then(saved => { if (saved) onClose(); });
    };

    if (!isOpen) return null;

    const sections: { id: SettingsSection; label: string; icon: React.ReactNode }[] = [
        { id: 'configuration', label: t('settings.navigation.configuration'), icon: <Palette className="w-4 h-4" aria-hidden="true" /> },
        { id: 'account', label: t('settings.navigation.account'), icon: <Key className="w-4 h-4" aria-hidden="true" /> },
        { id: 'integrations', label: t('settings.navigation.integrations'), icon: <Server className="w-4 h-4" aria-hidden="true" /> },
        { id: 'localai', label: t('settings.navigation.localAi'), icon: <Server className="w-4 h-4" aria-hidden="true" /> },
        { id: 'storage', label: t('settings.navigation.storage'), icon: <Database className="w-4 h-4" aria-hidden="true" /> },
        ...(workspacePath ? [
            { id: 'context', label: t('settings.navigation.context'), icon: <Zap className="w-4 h-4" aria-hidden="true" /> },
        ] as const : []),
        { id: 'remote', label: t('settings.navigation.remote'), icon: <Smartphone className="w-4 h-4" aria-hidden="true" /> },
        { id: 'about', label: t('settings.navigation.about'), icon: <Info className="w-4 h-4" aria-hidden="true" /> },
    ];

    return (
        <div className="fixed inset-0 z-9999 flex items-center justify-center p-6">
            {/* Backdrop */}
            <div
                className="absolute inset-0 bg-black/72"
                aria-hidden="true"
                onClick={requestClose}
            />

            {/* Modal */}
            <div
                role="dialog"
                aria-modal="true"
                aria-labelledby={titleId}
                aria-describedby={subtitleId}
                className="relative w-full max-w-[980px] h-[min(760px,92vh)] flex flex-col duration-150 rounded-(--panel-radius) border border-(--border-default) bg-(--bg-panel) shadow-(--shadow-xl) overflow-hidden"
            >
                {/* Header */}
                <div className="flex items-start justify-between px-6 py-4 border-b border-(--border-default) bg-[color-mix(in_srgb,var(--bg-panel)_82%,var(--bg-surface))]">
                    <div>
                        <h2 id={titleId} className="text-lg font-semibold text-(--fg-primary)">{t('settings.title')}</h2>
                        <p id={subtitleId} className="text-xs text-(--fg-tertiary) mt-0.5">{t('settings.subtitle')}</p>
                    </div>
                    <button
                        type="button"
                        onClick={requestClose}
                        aria-label={t('common.close')}
                        className="rounded-[calc(var(--panel-radius)*0.35)] p-1.5 text-(--fg-tertiary) hover:text-(--fg-primary) hover:bg-(--bg-surface-hover) transition-colors"
                    >
                        <X className="w-5 h-5" aria-hidden="true" />
                    </button>
                </div>

                {/* Content */}
                <div className="flex flex-1 overflow-hidden">
                    {/* Sidebar */}
                    <div className="w-56 border-r border-(--border-default) py-3 px-2 bg-[color-mix(in_srgb,var(--bg-app)_82%,var(--bg-panel))]">
                        {sections.map(section => (
                            <button
                                type="button"
                                key={section.id}
                                onClick={() => setActiveSection(section.id)}
                                aria-current={activeSection === section.id ? 'page' : undefined}
                                className={`w-full flex items-center justify-between gap-3 rounded-[calc(var(--panel-radius)*0.65)] px-3 py-2.5 text-sm transition-colors border ${activeSection === section.id
                                    ? 'bg-(--bg-active) text-(--fg-primary) border-(--border-focus)'
                                    : 'text-(--fg-secondary) border-transparent hover:bg-(--bg-surface) hover:text-(--fg-primary)'
                                    }`}
                            >
                                <span className="flex items-center gap-2.5">
                                    {section.icon}
                                    {section.label}
                                </span>
                                {activeSection === section.id && <ChevronRight className="w-3.5 h-3.5 text-(--accent-ai)" aria-hidden="true" />}
                            </button>
                        ))}
                    </div>

                    {/* Main Content */}
                    <ScrollArea className="flex-1 p-6 bg-(--bg-editor)">
                        {isLoading ? (
                            <div role="status" aria-live="polite" aria-label={t('common.loading')} className="flex items-center justify-center h-full">
                                <Loader2 aria-hidden="true" className="w-6 h-6 text-(--fg-tertiary) animate-spin" />
                            </div>
                        ) : (
                            <>
                                {error && (
                                    <div role="alert" className="mb-4 rounded-[calc(var(--panel-radius)*0.75)] border border-[color-mix(in_srgb,var(--state-danger)_32%,transparent)] bg-[color-mix(in_srgb,var(--state-danger)_10%,transparent)] p-3 text-sm text-(--state-danger)">
                                        {error}
                                    </div>
                                )}
                                {!isLoaded ? <button type="button" className="mb-4 text-sm text-(--accent-ai)" onClick={() => setReloadCount(value => value + 1)}>
                                    {t('settings.retryLoading')}
                                </button> : null}
                                <fieldset disabled={isSaving || !isLoaded} className="min-w-0 disabled:opacity-60">
                                    {activeSection === 'integrations' && (
                                        <IntegrationSettings config={settings.integrationConfig} revision={integrationRevision}
                                            workspace={settings.workspaceIntegrations} onWorkspaceChange={workspaceIntegrations => {
                                                setSettings(previous => ({ ...previous, workspaceIntegrations })); setHasChanges(true);
                                            }}
                                            workspacePath={workspacePath} canTest={isLoaded && !hasChanges && !isSaving}
                                            saveFirst={isLoaded && hasChanges && !isSaving && integrationRevision !== null ? saveChanges : undefined} onChange={integrationConfig => {
                                            setSettings(previous => ({ ...previous, integrationConfig }));
                                            setHasChanges(true);
                                        }} />
                                    )}
                                    {activeSection === 'configuration' && (
                                        <ConfigurationSettings
                                            settings={settings.configuration}
                                            autoApproveRunCommands={settings.autoApproveRunCommands || false}
                                            onChange={(updates) => updateSettings('configuration', updates)}
                                            onAutoApproveRunCommandsChange={(value) => {
                                                setSettings(prev => ({ ...prev, autoApproveRunCommands: value }));
                                                setHasChanges(true);
                                            }}
                                        />
                                    )}
                                    {activeSection === 'storage' && (
                                        <StorageSettings
                                            settings={settings.storage}
                                            onChange={(updates) => updateSettings('storage', updates)}
                                        />
                                    )}
                                    {activeSection === 'localai' && (
                                        <LocalAiSettings
                                            settings={settings.localAi}
                                            onChange={(updates) => updateSettings('localAi', updates)}
                                            onRefreshModels={onRefreshModels}
                                        />
                                    )}
                                    {activeSection === 'context' && (
                                        <ContextSettings
                                            settings={settings.context}
                                            onChange={(updates) => updateSettings('context', updates)}
                                            allowGitIgnoredFiles={settings.allowGitIgnoredFiles || false}
                                            onAllowGitIgnoredFilesChange={(value) => {
                                                setSettings(prev => ({ ...prev, allowGitIgnoredFiles: value }));
                                                setHasChanges(true);
                                            }}
                                            warmupContextPrefetch={settings.warmupContextPrefetch ?? true}
                                            onWarmupContextPrefetchChange={(value) => {
                                                setSettings(prev => ({ ...prev, warmupContextPrefetch: value }));
                                                setHasChanges(true);
                                            }}
                                        />
                                    )}
                                    {activeSection === 'account' && (
                                        <AccountSettings
                                            settings={settings.account}
                                            onChange={(updates) => updateSettings('account', updates)}
                                            onConnected={syncSavedRemoteAccount}
                                        />
                                    )}
                                    {activeSection === 'remote' && <RemoteSettings />}
                                    {activeSection === 'about' && <AboutSettings />}
                                </fieldset>
                            </>
                        )}
                    </ScrollArea>
                </div>

                {/* Footer */}
                <div className="flex items-center justify-between gap-3 px-6 py-3 border-t border-(--border-default) bg-[color-mix(in_srgb,var(--bg-panel)_84%,var(--bg-surface))]">
                    <div className="text-xs text-(--fg-tertiary)">
                        {!isLoaded ? t('settings.loadingNotice') : hasChanges ? t('settings.unsavedChangesNotice') : t('settings.allChangesSaved')}
                    </div>
                    <div className="flex items-center gap-2">
                        <button
                            type="button"
                            onClick={requestClose}
                            className="rounded-[calc(var(--panel-radius)*0.65)] px-4 py-2 text-sm font-medium text-(--fg-secondary) hover:text-(--fg-primary) hover:bg-(--bg-surface-hover) transition-colors"
                        >
                            {hasChanges ? t('common.cancel') : t('common.close')}
                        </button>
                        <button
                            type="button"
                            onClick={handleSave}
                            disabled={!hasChanges || isSaving || isLoading || !isLoaded}
                            className="flex items-center gap-2 rounded-[calc(var(--panel-radius)*0.65)] bg-(--accent-ai) px-4 py-2 text-sm font-medium text-(--fg-bright) transition-colors hover:brightness-110 disabled:cursor-not-allowed disabled:opacity-50"
                        >
                            {isSaving && <Loader2 aria-hidden="true" className="w-4 h-4 animate-spin" />}
                            {isSaving ? t('statusBar.saving') : t('settings.saveChanges')}
                        </button>
                    </div>
                </div>
            </div>

            <ConfirmModal
                isOpen={showDiscardConfirm}
                title={t('settings.discardChanges.title')}
                message={t('settings.discardChanges.message')}
                confirmLabel={t('settings.discardChanges.confirm')}
                cancelLabel={t('settings.discardChanges.keepEditing')}
                confirmVariant="danger"
                onConfirm={() => { setShowDiscardConfirm(false); onClose(); }}
                onCancel={() => setShowDiscardConfirm(false)}
            />
        </div>
    );
};
