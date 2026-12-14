import React, { useCallback, useEffect, useId, useMemo, useRef, useState } from 'react';
import { useTranslation } from 'react-i18next';
import { invoke } from '@tauri-apps/api/core';
import { emit } from '@tauri-apps/api/event';
import {
    Cpu,
    Database,
    Info,
    KeyRound,
    Layers,
    Loader2,
    Plug,
    RotateCcw,
    SlidersHorizontal,
    Smartphone,
    X,
} from 'lucide-react';
import type { BackendSettings, LocalAiConfig, RemoteAiConfig } from '../types/settings';
import type { IntegrationConfigSnapshot } from '../types/integrations';
import type { ModelInfo } from '../types/chat';
import { integrationErrorKey } from '../utils/integrationSettings';
import { saveSettingsChanges, type SettingsPayload } from '../utils/settingsPersistence';
import { projectSettingsFromBackend, projectSettingsToBackend } from '../utils/projectSettings';
import i18n, { normalizeAppLanguage } from '../i18n';
import { formatUnknownBackendError } from '../utils/backendErrors';
import { useOptionalTheme } from '../contexts/ThemeContext';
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
    SettingsAlert,
    settingsPrimaryButtonClass,
    settingsSubtleButtonClass,
} from './settings/SettingsPrimitives';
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

interface NavItem {
    id: SettingsSection;
    label: string;
    icon: React.ReactNode;
}

function getWorkspaceLabel(workspacePath: string | null | undefined): string | null {
    if (!workspacePath) return null;
    const trimmed = workspacePath.replace(/[\\/]+$/, '');
    const parts = trimmed.split(/[\\/]/).filter(Boolean);
    return parts[parts.length - 1] ?? trimmed;
}

function normalizeSection(section: SettingsSection | undefined, hasWorkspace: boolean): SettingsSection {
    const valid: SettingsSection[] = hasWorkspace
        ? ['configuration', 'account', 'localai', 'integrations', 'remote', 'context', 'storage', 'about']
        : ['configuration', 'account', 'localai', 'integrations', 'remote', 'about'];
    if (section && valid.includes(section)) {
        return section;
    }
    return 'configuration';
}

export const SettingsModal: React.FC<SettingsModalProps> = ({
    isOpen,
    onClose,
    initialSection,
    workspacePath,
    onRefreshModels,
}) => {
    const { t } = useTranslation();
    const themeContext = useOptionalTheme();
    const titleId = useId();
    const [settings, setSettings] = useState<SettingsState>(defaultSettings);
    const [loadedSettings, setLoadedSettings] = useState<SettingsState>(defaultSettings);
    const [activeSection, setActiveSection] = useState<SettingsSection>(() =>
        normalizeSection(initialSection, Boolean(workspacePath)),
    );
    const [isLoading, setIsLoading] = useState(false);
    const [isSaving, setIsSaving] = useState(false);
    const [error, setError] = useState<string | null>(null);
    const [showDiscardConfirm, setShowDiscardConfirm] = useState(false);
    const [integrationRevision, setIntegrationRevision] = useState<string | null>(null);
    const [isLoaded, setIsLoaded] = useState(false);
    const [reloadCount, setReloadCount] = useState(0);
    const settingsSession = useRef(0);
    const scrollAreaRef = useRef<HTMLDivElement>(null);
    const committedThemeRef = useRef<string | null>(null);

    const hasWorkspace = Boolean(workspacePath);
    const workspaceName = useMemo(() => getWorkspaceLabel(workspacePath), [workspacePath]);

    // Accurate per-section dirty tracking against loadedSettings
    const dirtySections = useMemo<Partial<Record<SettingsSection, boolean>>>(() => {
        if (!isLoaded) return {};
        const same = (a: unknown, b: unknown) => JSON.stringify(a) === JSON.stringify(b);
        return {
            configuration:
                !same(settings.configuration, loadedSettings.configuration) ||
                (hasWorkspace && Boolean(settings.autoApproveRunCommands) !== Boolean(loadedSettings.autoApproveRunCommands)),
            account: !same(settings.account, loadedSettings.account),
            localai: !same(settings.localAi, loadedSettings.localAi),
            integrations:
                !same(settings.integrationConfig, loadedSettings.integrationConfig) ||
                (hasWorkspace && !same(settings.workspaceIntegrations, loadedSettings.workspaceIntegrations)),
            storage: hasWorkspace && !same(settings.storage, loadedSettings.storage),
            context:
                hasWorkspace &&
                (!same(settings.context, loadedSettings.context) ||
                    Boolean(settings.allowGitIgnoredFiles) !== Boolean(loadedSettings.allowGitIgnoredFiles) ||
                    (settings.warmupContextPrefetch ?? true) !== (loadedSettings.warmupContextPrefetch ?? true)),
        };
    }, [hasWorkspace, isLoaded, loadedSettings, settings]);

    const hasChanges = useMemo(
        () => Object.values(dirtySections).some(Boolean),
        [dirtySections],
    );

    const [childBusyCount, setChildBusyCount] = useState(0);
    const isChildMutating = childBusyCount > 0;
    const handleChildBusyChange = useCallback((busy: boolean) => {
        setChildBusyCount(count => Math.max(0, count + (busy ? 1 : -1)));
    }, []);

    // Live theme preview while editing; restore saved theme on cancel/unmount
    const setThemeId = themeContext?.setThemeId;
    useEffect(() => {
        if (!isOpen || !isLoaded || !setThemeId) return;
        setThemeId(settings.configuration.theme);
    }, [isOpen, isLoaded, settings.configuration.theme, setThemeId]);

    const restoreSavedTheme = useCallback(() => {
        if (setThemeId && committedThemeRef.current) {
            setThemeId(committedThemeRef.current);
        }
    }, [setThemeId]);

    useEffect(() => {
        return () => {
            if (setThemeId && committedThemeRef.current) {
                setThemeId(committedThemeRef.current);
            }
        };
    }, [setThemeId]);

    const closeWithoutSaving = useCallback(() => {
        restoreSavedTheme();
        setShowDiscardConfirm(false);
        onClose();
    }, [onClose, restoreSavedTheme]);

    // Intercept close requests: if there are unsaved changes, confirm before discarding.
    const requestClose = useCallback(() => {
        if (isSaving) return;
        if (hasChanges) {
            setShowDiscardConfirm(true);
        } else {
            closeWithoutSaving();
        }
    }, [closeWithoutSaving, hasChanges, isSaving]);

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
            setIntegrationRevision(null);
            try {
                const [remoteSettings, localSettings, integrations] = await Promise.all([
                    invoke<RemoteAiConfig>('get_remote_ai_settings'),
                    invoke<LocalAiConfig>('get_local_ai_settings'),
                    invoke<IntegrationConfigSnapshot>('get_integration_settings')
                        .catch(err => { throw new Error(i18n.t(integrationErrorKey(err))); }),
                ]);
                let mergedSettings: SettingsState = {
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
                    } catch (err) {
                        // A new workspace has no settings yet. Corrupt or unreadable
                        // files must be reported instead of overwritten with defaults.
                        if (err !== 'Settings file does not exist') throw err;
                    }
                }
                if (cancelled || session !== settingsSession.current) return;
                committedThemeRef.current = mergedSettings.configuration.theme;
                setSettings(mergedSettings);
                setLoadedSettings(mergedSettings);
                setIntegrationRevision(integrations.revision);
                setIsLoaded(true);
                setShowDiscardConfirm(false);
            } catch (err) {
                if (!cancelled && session === settingsSession.current) {
                    setError(formatUnknownBackendError(err));
                }
            } finally {
                if (!cancelled && session === settingsSession.current) setIsLoading(false);
            }
        };
        void loadSettings();
        return () => {
            cancelled = true;
            ++sessionRef.current;
        };
    }, [isOpen, workspacePath, reloadCount]);

    useEffect(() => {
        if (!isOpen) return;
        setActiveSection(normalizeSection(initialSection, hasWorkspace));
    }, [hasWorkspace, initialSection, isOpen]);

    // Reset main scroll position when switching sections
    useEffect(() => {
        scrollAreaRef.current?.scrollTo({ top: 0 });
    }, [activeSection]);

    const updateSettings = <K extends 'storage' | 'context' | 'privacy' | 'editor' | 'configuration' | 'account' | 'localAi'>(
        section: K,
        updates: Partial<SettingsState[K]>,
    ) => {
        setSettings(prev => ({
            ...prev,
            [section]: { ...prev[section], ...updates },
        }));
    };

    const syncSavedRemoteAccount = useCallback((remoteSettings: RemoteAiConfig) => {
        const { account } = backendRemoteToFrontend(remoteSettings);
        setSettings(prev => ({ ...prev, account }));
        setLoadedSettings(prev => ({ ...prev, account }));
    }, []);

    const handleRevert = useCallback(() => {
        if (isSaving || !isLoaded) return;
        setSettings(loadedSettings);
        setError(null);
        restoreSavedTheme();
    }, [isLoaded, isSaving, loadedSettings, restoreSavedTheme]);

    /** Saves every draft change and keeps Settings open. Resolves true once
     * everything is written, false when nothing was saved or saving failed. */
    const saveChanges = useCallback(async (): Promise<boolean> => {
        if (isSaving || isLoading || !isLoaded || !hasChanges || integrationRevision === null || isChildMutating) return false;
        const session = settingsSession.current;

        const settingsSnapshot = settings;
        const loadedSettingsSnapshot = loadedSettings;
        const workspacePathSnapshot = workspacePath;
        const refreshModels = onRefreshModels;

        const committedAccount: SettingsState['account'] = {
            ...settingsSnapshot.account,
            apiKey: '',
            hasApiKey: settingsSnapshot.account.clearApiKey
                ? false
                : settingsSnapshot.account.apiKey.trim().length > 0 || settingsSnapshot.account.hasApiKey,
            clearApiKey: false,
        };
        const committedLocalAi: SettingsState['localAi'] = {
            ...settingsSnapshot.localAi,
            ollamaCloudApiKey: '',
            hasOllamaCloudApiKey: settingsSnapshot.localAi.clearOllamaCloudApiKey
                ? false
                : settingsSnapshot.localAi.ollamaCloudApiKey.trim().length > 0 || settingsSnapshot.localAi.hasOllamaCloudApiKey,
            clearOllamaCloudApiKey: false,
        };

        setIsSaving(true);
        setError(null);

        try {
            const payload = (value: SettingsState): SettingsPayload => ({
                remote: frontendRemoteToBackend(value),
                local: frontendLocalToBackend(value),
                project: projectSettingsToBackend(value),
                integrations: value.integrationConfig,
            });
            await saveSettingsChanges(
                payload(settingsSnapshot),
                payload(loadedSettingsSnapshot),
                workspacePathSnapshot,
                integrationRevision,
                {
                    invoke: async <T,>(command: string, args: Record<string, unknown>): Promise<T> => {
                        try {
                            return await invoke<T>(command, args);
                        } catch (err) {
                            if (command === 'save_integration_settings') {
                                throw Object.assign(new Error(i18n.t(integrationErrorKey(err))), { cause: err });
                            }
                            throw err;
                        }
                    },
                    emit: event => emit(event),
                    changeLanguage: language => i18n.changeLanguage(normalizeAppLanguage(language)),
                    remoteSaved: () => {
                        if (session !== settingsSession.current) return;
                        committedThemeRef.current = settingsSnapshot.configuration.theme;
                        setSettings(prev => ({
                            ...prev,
                            configuration: settingsSnapshot.configuration,
                            account: committedAccount,
                        }));
                        setLoadedSettings(prev => ({
                            ...prev,
                            configuration: settingsSnapshot.configuration,
                            account: committedAccount,
                        }));
                    },
                    localSaved: () => {
                        if (session !== settingsSession.current) return;
                        setSettings(prev => ({ ...prev, localAi: committedLocalAi }));
                        setLoadedSettings(prev => ({ ...prev, localAi: committedLocalAi }));
                    },
                    projectSaved: () => {
                        if (session !== settingsSession.current) return;
                        setLoadedSettings(prev => ({
                            ...prev,
                            storage: settingsSnapshot.storage,
                            context: settingsSnapshot.context,
                            privacy: settingsSnapshot.privacy,
                            editor: settingsSnapshot.editor,
                            allowGitIgnoredFiles: settingsSnapshot.allowGitIgnoredFiles,
                            autoApproveRunCommands: settingsSnapshot.autoApproveRunCommands,
                            warmupContextPrefetch: settingsSnapshot.warmupContextPrefetch,
                            workspaceIntegrations: settingsSnapshot.workspaceIntegrations,
                        }));
                    },
                    integrationSaved: revision => {
                        if (session !== settingsSession.current) return;
                        setIntegrationRevision(revision);
                        setLoadedSettings(prev => ({
                            ...prev,
                            integrationConfig: settingsSnapshot.integrationConfig,
                        }));
                    },
                    refreshModels,
                },
            );

            if (session !== settingsSession.current) return false;
            committedThemeRef.current = settingsSnapshot.configuration.theme;
            const committedSettings: SettingsState = {
                ...settingsSnapshot,
                account: committedAccount,
                localAi: committedLocalAi,
            };
            setSettings(committedSettings);
            setLoadedSettings(committedSettings);
            return true;
        } catch (err) {
            if (session === settingsSession.current) setError(formatUnknownBackendError(err));
            return false;
        } finally {
            if (session === settingsSession.current) setIsSaving(false);
        }
    }, [hasChanges, integrationRevision, isChildMutating, isLoaded, isLoading, isSaving, loadedSettings, onRefreshModels, settings, workspacePath]);

    const handleSaveAndClose = useCallback(() => {
        void saveChanges().then(saved => {
            if (saved) onClose();
        });
    }, [onClose, saveChanges]);

    // Keyboard shortcuts: Escape to close/confirm, Cmd/Ctrl+S to save
    useEffect(() => {
        if (!isOpen) return;

        const handleKeyDown = (e: KeyboardEvent) => {
            if (showDiscardConfirm) return;
            if (e.key === 'Escape') {
                requestClose();
                return;
            }
            if ((e.metaKey || e.ctrlKey) && e.key.toLowerCase() === 's') {
                e.preventDefault();
                if (hasChanges && !isSaving && !isLoading && isLoaded && !isChildMutating) {
                    void saveChanges();
                }
            }
        };

        document.addEventListener('keydown', handleKeyDown);
        return () => document.removeEventListener('keydown', handleKeyDown);
    }, [hasChanges, isChildMutating, isLoaded, isLoading, isOpen, isSaving, requestClose, saveChanges, showDiscardConfirm]);

    if (!isOpen) return null;

    const generalNav: NavItem[] = [
        { id: 'configuration', label: t('settings.navigation.configuration'), icon: <SlidersHorizontal className="h-4 w-4" aria-hidden="true" /> },
        { id: 'account', label: t('settings.navigation.account'), icon: <KeyRound className="h-4 w-4" aria-hidden="true" /> },
    ];

    const aiToolsNav: NavItem[] = [
        { id: 'localai', label: t('settings.navigation.localAi'), icon: <Cpu className="h-4 w-4" aria-hidden="true" /> },
        { id: 'integrations', label: t('settings.navigation.integrations'), icon: <Plug className="h-4 w-4" aria-hidden="true" /> },
        { id: 'remote', label: t('settings.navigation.remote'), icon: <Smartphone className="h-4 w-4" aria-hidden="true" /> },
    ];

    const workspaceNav: NavItem[] = hasWorkspace
        ? [
            { id: 'context', label: t('settings.navigation.context'), icon: <Layers className="h-4 w-4" aria-hidden="true" /> },
            { id: 'storage', label: t('settings.navigation.storage'), icon: <Database className="h-4 w-4" aria-hidden="true" /> },
        ]
        : [];

    const aboutNav: NavItem = {
        id: 'about',
        label: t('settings.navigation.about'),
        icon: <Info className="h-4 w-4" aria-hidden="true" />,
    };

    const renderNavButton = (item: NavItem) => {
        const isActive = activeSection === item.id;
        const isDirty = Boolean(dirtySections[item.id]);
        return (
            <button
                type="button"
                key={item.id}
                onClick={() => setActiveSection(item.id)}
                aria-current={isActive ? 'page' : undefined}
                className={`group relative flex w-full items-center justify-between gap-2 rounded-(--radius-control) px-2.5 py-1.5 text-[13px] transition-colors duration-150 focus:outline-none focus-visible:ring-2 focus-visible:ring-(--border-focus) cursor-pointer ${
                    isActive
                        ? 'bg-(--bg-active) font-medium text-(--fg-primary)'
                        : 'text-(--fg-secondary) hover:bg-(--bg-surface)/70 hover:text-(--fg-primary)'
                }`}
            >
                {isActive && (
                    <span
                        aria-hidden="true"
                        className="absolute left-0 top-1.5 bottom-1.5 w-[2px] rounded-full bg-(--accent-ai)"
                    />
                )}
                <span className="flex min-w-0 items-center gap-2.5">
                    <span className={`shrink-0 transition-colors ${isActive ? 'text-(--accent-ai)' : 'text-(--fg-nav) group-hover:text-(--fg-secondary)'}`}>
                        {item.icon}
                    </span>
                    <span className="truncate">{item.label}</span>
                </span>
                {isDirty && (
                    <span
                        className="h-1.5 w-1.5 shrink-0 rounded-full bg-(--accent-ai)"
                        title={t('settings.unsavedChangesNotice')}
                        aria-label={t('settings.unsavedChangesNotice')}
                    />
                )}
            </button>
        );
    };

    return (
        <div className="fixed inset-0 z-9999 flex items-center justify-center p-4 sm:p-6 overscroll-contain">
            {/* Backdrop */}
            <div
                className="absolute inset-0 bg-black/62 backdrop-blur-[2px]"
                aria-hidden="true"
                onClick={requestClose}
            />

            {/* Modal */}
            <div
                role="dialog"
                aria-modal="true"
                aria-labelledby={titleId}
                className="relative flex h-[min(700px,88vh)] w-full max-w-[920px] flex-col overflow-hidden rounded-(--radius-dialog) border border-(--border-default) bg-(--bg-editor) shadow-(--shadow-xl) overscroll-contain"
            >
                {/* Body: Sidebar + Content */}
                <div className="flex min-h-0 flex-1 overflow-hidden">
                    {/* Sidebar */}
                    <aside className="flex w-52 shrink-0 flex-col border-r border-(--border-default) bg-(--bg-panel) select-none">
                        <div className="px-4 pt-4 pb-3">
                            <h2 id={titleId} className="text-[14px] font-semibold tracking-[-0.01em] text-(--fg-primary)">
                                {t('settings.title')}
                            </h2>
                        </div>

                        <nav
                            aria-label={t('settings.title')}
                            className="flex flex-1 flex-col justify-between overflow-y-auto px-2.5 pb-3"
                        >
                            <div className="space-y-4">
                                <div className="space-y-0.5">
                                    <div className="px-2.5 pb-1 text-[10px] font-semibold uppercase tracking-[0.09em] text-(--fg-tertiary)">
                                        {t('settings.navigationGroups.general')}
                                    </div>
                                    {generalNav.map(renderNavButton)}
                                </div>

                                <div className="space-y-0.5">
                                    <div className="px-2.5 pb-1 text-[10px] font-semibold uppercase tracking-[0.09em] text-(--fg-tertiary)">
                                        {t('settings.navigationGroups.aiAndTools')}
                                    </div>
                                    {aiToolsNav.map(renderNavButton)}
                                </div>

                                {workspaceNav.length > 0 && (
                                    <div className="space-y-0.5">
                                        <div
                                            className="flex items-center justify-between gap-1 px-2.5 pb-1 text-[10px] font-semibold uppercase tracking-[0.09em] text-(--fg-tertiary)"
                                            title={workspacePath ?? undefined}
                                        >
                                            <span className="truncate">{t('settings.navigationGroups.workspace')}</span>
                                            {workspaceName && (
                                                <span className="max-w-[84px] truncate font-normal normal-case tracking-normal text-(--fg-tertiary)/80">
                                                    {workspaceName}
                                                </span>
                                            )}
                                        </div>
                                        {workspaceNav.map(renderNavButton)}
                                    </div>
                                )}
                            </div>

                            <div className="mt-4 border-t border-(--border-subtle) pt-2.5">
                                {renderNavButton(aboutNav)}
                            </div>
                        </nav>
                    </aside>

                    {/* Main Content Column */}
                    <div className="relative flex min-w-0 flex-1 flex-col bg-(--bg-editor)">
                        {/* Floating Close Button aligned with section header */}
                        <button
                            type="button"
                            onClick={requestClose}
                            aria-label={t('common.close')}
                            className="absolute right-4 top-3.5 z-10 rounded-(--radius-control) p-1.5 text-(--fg-tertiary) transition-colors duration-150 hover:bg-(--bg-surface-hover) hover:text-(--fg-primary) focus:outline-none focus-visible:ring-2 focus-visible:ring-(--border-focus) cursor-pointer"
                        >
                            <X className="h-4 w-4" aria-hidden="true" />
                        </button>

                        <ScrollArea ref={scrollAreaRef} className="flex-1 px-6 py-5">
                            {isLoading ? (
                                <div role="status" aria-live="polite" aria-label={t('common.loading')} className="space-y-6 pt-1">
                                    <div className="space-y-2 border-b border-(--border-subtle) pb-4">
                                        <div className="h-5 w-36 rounded bg-(--bg-surface) animate-pulse" />
                                        <div className="h-3.5 w-64 rounded bg-(--bg-surface)/70 animate-pulse" />
                                    </div>
                                    <div className="space-y-3">
                                        <div className="h-3 w-20 rounded bg-(--bg-surface)/60 animate-pulse" />
                                        <div className="h-28 rounded-(--radius-dialog) border border-(--border-subtle) bg-(--bg-panel)/50 animate-pulse" />
                                    </div>
                                    <div className="space-y-3">
                                        <div className="h-3 w-24 rounded bg-(--bg-surface)/60 animate-pulse" />
                                        <div className="h-20 rounded-(--radius-dialog) border border-(--border-subtle) bg-(--bg-panel)/50 animate-pulse" />
                                    </div>
                                </div>
                            ) : (
                                <div className="mx-auto max-w-[640px] pr-2">
                                    {error && (
                                        <SettingsAlert tone="danger" className="mb-4 flex items-center justify-between gap-3">
                                            <span>{error}</span>
                                            {!isLoaded && (
                                                <button
                                                    type="button"
                                                    className="shrink-0 font-medium underline underline-offset-2 hover:brightness-110 cursor-pointer"
                                                    onClick={() => setReloadCount(value => value + 1)}
                                                >
                                                    {t('settings.retryLoading')}
                                                </button>
                                            )}
                                        </SettingsAlert>
                                    )}
                                    {!isLoaded && !error && (
                                        <div className="mb-4">
                                            <button
                                                type="button"
                                                className="text-xs font-medium text-(--accent-ai) hover:underline cursor-pointer"
                                                onClick={() => setReloadCount(value => value + 1)}
                                            >
                                                {t('settings.retryLoading')}
                                            </button>
                                        </div>
                                    )}
                                    <fieldset disabled={isSaving || !isLoaded} className="min-w-0 disabled:opacity-60">
                                        {activeSection === 'configuration' && (
                                            <ConfigurationSettings
                                                settings={settings.configuration}
                                                autoApproveRunCommands={settings.autoApproveRunCommands || false}
                                                workspacePath={workspacePath}
                                                onChange={(updates) => updateSettings('configuration', updates)}
                                                onAutoApproveRunCommandsChange={(value) => {
                                                    setSettings(prev => ({ ...prev, autoApproveRunCommands: value }));
                                                }}
                                            />
                                        )}
                                        {activeSection === 'account' && (
                                            <AccountSettings
                                                settings={settings.account}
                                                onChange={(updates) => updateSettings('account', updates)}
                                                onConnected={syncSavedRemoteAccount}
                                                onBusyChange={handleChildBusyChange}
                                            />
                                        )}
                                        {activeSection === 'localai' && (
                                            <LocalAiSettings
                                                settings={settings.localAi}
                                                onChange={(updates) => updateSettings('localAi', updates)}
                                                onRefreshModels={onRefreshModels}
                                            />
                                        )}
                                        {activeSection === 'integrations' && (
                                            <IntegrationSettings
                                                config={settings.integrationConfig}
                                                revision={integrationRevision}
                                                workspace={settings.workspaceIntegrations}
                                                onWorkspaceChange={workspaceIntegrations => {
                                                    setSettings(previous => ({ ...previous, workspaceIntegrations }));
                                                }}
                                                workspacePath={workspacePath}
                                                canTest={isLoaded && !hasChanges && !isSaving}
                                                saveFirst={isLoaded && hasChanges && !isSaving && integrationRevision !== null ? saveChanges : undefined}
                                                onChange={integrationConfig => {
                                                    setSettings(previous => ({ ...previous, integrationConfig }));
                                                }}
                                            />
                                        )}
                                        {activeSection === 'storage' && hasWorkspace && (
                                            <StorageSettings
                                                settings={settings.storage}
                                                onChange={(updates) => updateSettings('storage', updates)}
                                            />
                                        )}
                                        {activeSection === 'context' && hasWorkspace && (
                                            <ContextSettings
                                                settings={settings.context}
                                                onChange={(updates) => updateSettings('context', updates)}
                                                allowGitIgnoredFiles={settings.allowGitIgnoredFiles || false}
                                                onAllowGitIgnoredFilesChange={(value) => {
                                                    setSettings(prev => ({ ...prev, allowGitIgnoredFiles: value }));
                                                }}
                                                warmupContextPrefetch={settings.warmupContextPrefetch ?? true}
                                                onWarmupContextPrefetchChange={(value) => {
                                                    setSettings(prev => ({ ...prev, warmupContextPrefetch: value }));
                                                }}
                                            />
                                        )}
                                        {activeSection === 'remote' && (
                                            <RemoteSettings onBusyChange={handleChildBusyChange} />
                                        )}
                                        {activeSection === 'about' && <AboutSettings />}
                                    </fieldset>
                                </div>
                            )}
                        </ScrollArea>
                    </div>
                </div>

                {/* Footer */}
                <div className="flex items-center justify-between gap-3 border-t border-(--border-default) bg-(--bg-panel) px-4 py-2.5">
                    <div className="flex items-center gap-2.5 text-xs text-(--fg-tertiary)">
                        {!isLoaded ? (
                            <span>{t('settings.loadingNotice')}</span>
                        ) : hasChanges ? (
                            <>
                                <span className="inline-flex items-center gap-1.5 text-(--fg-secondary)">
                                    <span className="h-1.5 w-1.5 rounded-full bg-(--accent-ai)" aria-hidden="true" />
                                    {t('settings.unsavedChangesNotice')}
                                </span>
                                <button
                                    type="button"
                                    onClick={handleRevert}
                                    disabled={isSaving}
                                    className="inline-flex items-center gap-1 rounded-(--radius-control) px-1.5 py-0.5 text-xs text-(--fg-tertiary) transition-colors hover:bg-(--bg-surface-hover) hover:text-(--fg-primary) disabled:opacity-50 cursor-pointer"
                                >
                                    <RotateCcw className="h-3 w-3" aria-hidden="true" />
                                    {t('settings.revertChanges')}
                                </button>
                            </>
                        ) : (
                            <span>{t('settings.allChangesSaved')}</span>
                        )}
                    </div>

                    <div className="flex items-center gap-2">
                        <button
                            type="button"
                            onClick={requestClose}
                            className={settingsSubtleButtonClass + ' border-transparent px-3 py-1.5 text-[13px]'}
                        >
                            {hasChanges ? t('common.cancel') : t('common.close')}
                        </button>
                        <button
                            type="button"
                            onClick={handleSaveAndClose}
                            disabled={!hasChanges || isSaving || isLoading || !isLoaded || isChildMutating}
                            className={settingsPrimaryButtonClass}
                        >
                            {isSaving && <Loader2 aria-hidden="true" className="h-3.5 w-3.5 animate-spin" />}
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
                onConfirm={closeWithoutSaving}
                onCancel={() => setShowDiscardConfirm(false)}
            />
        </div>
    );
};
