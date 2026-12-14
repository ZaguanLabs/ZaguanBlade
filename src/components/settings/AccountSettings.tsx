import React, { useEffect, useId, useState } from 'react';
import { useTranslation } from 'react-i18next';
import { invoke } from '@tauri-apps/api/core';
import { emit } from '@tauri-apps/api/event';
import {
    Check,
    CheckCircle2,
    ChevronRight,
    Cloud,
    Copy,
    ExternalLink,
    Eye,
    EyeOff,
    Key,
    Loader2,
    LogOut,
} from 'lucide-react';
import { listenSafe } from '../../services/tauriEvents';
import type { RemoteAiConfig } from '../../types/settings';
import { formatUnknownBackendError } from '../../utils/backendErrors';
import {
    SettingsAlert,
    SettingsBadge,
    SettingsGroup,
    SettingsSectionHeader,
    settingsInputClass,
    settingsPrimaryButtonClass,
    settingsSecondaryButtonClass,
    settingsSubtleButtonClass,
} from './SettingsPrimitives';
import type { SettingsState } from './types';

interface AccountSettingsProps {
    settings: SettingsState['account'];
    onChange: (updates: Partial<SettingsState['account']>) => void;
    onConnected: (remoteSettings: RemoteAiConfig) => void;
    onBusyChange?: (busy: boolean) => void;
}

type SsoLoginProgress = {
    status: string;
    user_code?: string;
    verification_uri?: string;
    message?: string;
    email?: string;
    tier?: string;
};

type SsoLoginResult = {
    user_id: string;
    email: string;
    tier?: string;
};

function getSsoStatusText(t: ReturnType<typeof useTranslation>['t'], progress: SsoLoginProgress | null): string | null {
    if (!progress) return null;
    if (progress.message) return progress.message;

    switch (progress.status) {
        case 'starting':
            return t('settings.account.ssoStatus.starting');
        case 'verification_required':
            return t('settings.account.ssoStatus.verificationRequired');
        case 'pending':
            return t('settings.account.ssoStatus.pending');
        case 'pending_subscription':
            return t('settings.account.ssoStatus.pendingSubscription');
        case 'rate_limited':
            return t('settings.account.ssoStatus.rateLimited');
        case 'approved':
            return t('settings.account.ssoStatus.approved');
        case 'cancelled':
            return t('settings.account.ssoStatus.cancelled');
        default:
            return null;
    }
}

export const AccountSettings: React.FC<AccountSettingsProps> = ({ settings, onChange, onConnected, onBusyChange }) => {
    const { t } = useTranslation();
    const [showKey, setShowKey] = useState(false);
    const [isSsoLoading, setIsSsoLoading] = useState(false);
    const [isSigningOut, setIsSigningOut] = useState(false);
    const [ssoProgress, setSsoProgress] = useState<SsoLoginProgress | null>(null);
    const [ssoError, setSsoError] = useState<string | null>(null);
    const [copiedCode, setCopiedCode] = useState(false);
    const apiKeyInputId = useId();
    const hasStoredKey = settings.hasApiKey && !settings.clearApiKey;
    const isConnected = hasStoredKey || settings.apiKey.trim().length > 0;
    const accountLabel = settings.email || settings.userId;
    const statusText = getSsoStatusText(t, ssoProgress);
    const isAccountMutating = isSsoLoading || isSigningOut;

    useEffect(() => {
        if (!isAccountMutating) return;
        onBusyChange?.(true);
        return () => onBusyChange?.(false);
    }, [isAccountMutating, onBusyChange]);

    useEffect(() => {
        return listenSafe<SsoLoginProgress>('sso-login-progress', (event) => {
            setSsoProgress(event.payload);
            if (event.payload.status === 'error') {
                setSsoError(event.payload.message || t('settings.account.ssoFailed'));
                setIsSsoLoading(false);
            }
            if (event.payload.status === 'approved' || event.payload.status === 'cancelled') {
                setIsSsoLoading(false);
            }
        });
    }, [t]);

    const startSsoLogin = async () => {
        if (isSsoLoading) return;
        setIsSsoLoading(true);
        setSsoError(null);
        setCopiedCode(false);
        setSsoProgress({ status: 'starting' });

        try {
            const result = await invoke<SsoLoginResult>('start_sso_login');
            const remoteSettings = await invoke<RemoteAiConfig>('get_remote_ai_settings');
            onConnected(remoteSettings);
            await emit('remote-settings-changed');
            setSsoProgress({
                status: 'approved',
                email: result.email,
                tier: result.tier || remoteSettings.tier,
            });
        } catch (error) {
            const message = formatUnknownBackendError(error);
            if (!message.toLowerCase().includes('cancelled')) {
                setSsoError(message);
            }
        } finally {
            setIsSsoLoading(false);
        }
    };

    const cancelSsoLogin = async () => {
        try {
            await invoke('cancel_sso_login');
        } catch (error) {
            setSsoError(formatUnknownBackendError(error));
        }
    };

    const signOut = async () => {
        if (isSigningOut) return;
        setIsSigningOut(true);
        setSsoError(null);
        try {
            await invoke('sign_out_zaguan');
            const remoteSettings = await invoke<RemoteAiConfig>('get_remote_ai_settings');
            onConnected(remoteSettings);
            await emit('remote-settings-changed');
            setSsoProgress(null);
        } catch (error) {
            setSsoError(formatUnknownBackendError(error));
        } finally {
            setIsSigningOut(false);
        }
    };

    const copyUserCode = async (code: string) => {
        try {
            await navigator.clipboard.writeText(code);
            setCopiedCode(true);
            window.setTimeout(() => setCopiedCode(false), 2000);
        } catch {
            // Clipboard unavailable in restricted environment
        }
    };

    return (
        <div className="space-y-6">
            <SettingsSectionHeader
                title={t('settings.account.title')}
                description={t('settings.account.description')}
            />

            {/* Primary Account & SSO Group */}
            <SettingsGroup>
                {/* Status + Primary SSO Action */}
                <div className="flex flex-col gap-3 p-4 sm:flex-row sm:items-center sm:justify-between">
                    <div className="flex min-w-0 items-start gap-3">
                        <div
                            className={`mt-0.5 flex h-9 w-9 shrink-0 items-center justify-center rounded-(--radius-popover) border ${
                                isConnected
                                    ? 'border-[color-mix(in_srgb,var(--accent-ai)_30%,transparent)] bg-[color-mix(in_srgb,var(--accent-ai)_12%,transparent)] text-(--accent-ai)'
                                    : 'border-(--border-default) bg-(--bg-surface) text-(--fg-secondary)'
                            }`}
                        >
                            {isConnected ? (
                                <CheckCircle2 className="h-4 w-4" aria-hidden="true" />
                            ) : (
                                <Key className="h-4 w-4" aria-hidden="true" />
                            )}
                        </div>
                        <div className="min-w-0">
                            <div className="flex flex-wrap items-center gap-2">
                                <h4 className="text-[13px] font-semibold text-(--fg-primary)">
                                    {isConnected ? t('settings.account.activeSubscription') : t('settings.account.zaguanPro')}
                                </h4>
                                {isConnected && settings.tier && (
                                    <SettingsBadge tone="accent">{settings.tier}</SettingsBadge>
                                )}
                            </div>
                            <p className="mt-0.5 text-xs leading-relaxed text-(--fg-secondary) truncate">
                                {isConnected
                                    ? (accountLabel
                                        ? t('settings.account.connectedAs', { account: accountLabel })
                                        : t('settings.account.subscriptionActive'))
                                    : t('settings.account.subscriptionNeeded')}
                            </p>
                        </div>
                    </div>

                    <div className="flex shrink-0 flex-wrap items-center gap-2">
                        {isSsoLoading && (
                            <button
                                type="button"
                                onClick={cancelSsoLogin}
                                className={settingsSecondaryButtonClass}
                            >
                                {t('settings.account.cancelSso')}
                            </button>
                        )}
                        <button
                            type="button"
                            onClick={startSsoLogin}
                            disabled={isSsoLoading}
                            className={isConnected ? settingsSecondaryButtonClass : settingsPrimaryButtonClass}
                        >
                            {isSsoLoading ? (
                                <Loader2 className="h-3.5 w-3.5 animate-spin" aria-hidden="true" />
                            ) : (
                                <Cloud className="h-3.5 w-3.5" aria-hidden="true" />
                            )}
                            {isConnected ? t('settings.account.reconnectSso') : t('settings.account.signInWithZaguan')}
                        </button>
                        {isConnected && (
                            <button
                                type="button"
                                onClick={signOut}
                                disabled={isSigningOut}
                                className={settingsSubtleButtonClass + ' py-1.5'}
                            >
                                <LogOut className="h-3.5 w-3.5" aria-hidden="true" />
                                {isSigningOut ? t('settings.account.signingOut') : t('settings.account.signOut')}
                            </button>
                        )}
                    </div>
                </div>

                {/* Live SSO Device Verification Drawer */}
                {(statusText || ssoProgress?.user_code || ssoError) && (
                    <div className="space-y-3 bg-(--bg-editor)/60 px-4 py-3.5" aria-live="polite">
                        {statusText && (
                            <div className="text-xs text-(--fg-secondary)">{statusText}</div>
                        )}
                        {ssoProgress?.user_code && (
                            <div className="flex flex-wrap items-center gap-2.5">
                                <span className="text-[11px] font-medium uppercase tracking-[0.08em] text-(--fg-tertiary)">
                                    {t('settings.account.userCode')}
                                </span>
                                <code className="rounded-(--radius-control) border border-(--border-default) bg-(--bg-surface) px-2.5 py-1 font-mono text-sm font-semibold tracking-wider text-(--fg-primary) select-text">
                                    {ssoProgress.user_code}
                                </code>
                                <button
                                    type="button"
                                    onClick={() => void copyUserCode(ssoProgress.user_code!)}
                                    className={settingsSubtleButtonClass}
                                >
                                    {copiedCode ? (
                                        <Check className="h-3 w-3 text-(--accent-green)" aria-hidden="true" />
                                    ) : (
                                        <Copy className="h-3 w-3" aria-hidden="true" />
                                    )}
                                    {copiedCode ? t('settings.account.codeCopied') : t('common.copy')}
                                </button>
                                {ssoProgress.verification_uri && (
                                    <a
                                        href={ssoProgress.verification_uri}
                                        target="_blank"
                                        rel="noreferrer"
                                        className="inline-flex items-center gap-1 text-xs font-medium text-(--accent-ai) hover:underline underline-offset-2"
                                    >
                                        {t('settings.account.openVerification')}
                                        <ExternalLink className="h-3 w-3" aria-hidden="true" />
                                    </a>
                                )}
                            </div>
                        )}
                        {!ssoProgress?.user_code && ssoProgress?.verification_uri && (
                            <a
                                href={ssoProgress.verification_uri}
                                target="_blank"
                                rel="noreferrer"
                                className="inline-flex items-center gap-1 text-xs font-medium text-(--accent-ai) hover:underline underline-offset-2"
                            >
                                {t('settings.account.openVerification')}
                                <ExternalLink className="h-3 w-3" aria-hidden="true" />
                            </a>
                        )}
                        {ssoError && <SettingsAlert tone="danger">{ssoError}</SettingsAlert>}
                    </div>
                )}

                {/* Dashboard / Pricing Quick Links */}
                <div className="flex flex-wrap items-center gap-x-5 gap-y-2 px-4 py-2.5 text-xs">
                    {isConnected ? (
                        <>
                            <a
                                href="https://zaguanai.com/dashboard"
                                target="_blank"
                                rel="noreferrer"
                                className="inline-flex items-center gap-1 font-medium text-(--fg-secondary) transition-colors hover:text-(--accent-ai)"
                            >
                                {t('settings.account.manageSubscription')}
                                <ExternalLink className="h-3 w-3 opacity-60" aria-hidden="true" />
                            </a>
                            <a
                                href="https://zaguanai.com/dashboard/api-keys"
                                target="_blank"
                                rel="noreferrer"
                                className="inline-flex items-center gap-1 font-medium text-(--fg-secondary) transition-colors hover:text-(--accent-ai)"
                            >
                                {t('settings.account.manageDevices')}
                                <ExternalLink className="h-3 w-3 opacity-60" aria-hidden="true" />
                            </a>
                            <a
                                href="https://zaguanai.com/dashboard/usage"
                                target="_blank"
                                rel="noreferrer"
                                className="inline-flex items-center gap-1 font-medium text-(--fg-secondary) transition-colors hover:text-(--accent-ai)"
                            >
                                {t('settings.account.usageCredits')}
                                <ExternalLink className="h-3 w-3 opacity-60" aria-hidden="true" />
                            </a>
                        </>
                    ) : (
                        <div className="flex w-full items-center justify-between gap-3">
                            <span className="text-(--fg-tertiary)">{t('settings.account.ssoDescription')}</span>
                            <a
                                href="https://zaguanai.com/pricing"
                                target="_blank"
                                rel="noreferrer"
                                className="inline-flex shrink-0 items-center gap-1 font-medium text-(--accent-ai) hover:underline underline-offset-2"
                            >
                                {t('settings.account.getSubscription')}
                                <ExternalLink className="h-3 w-3" aria-hidden="true" />
                            </a>
                        </div>
                    )}
                </div>
            </SettingsGroup>

            {/* Manual API Key Disclosure */}
            <SettingsGroup>
                <details className="group" open={!isConnected}>
                    <summary className="flex cursor-pointer list-none items-center justify-between px-4 py-3 text-[13px] font-medium text-(--fg-primary) transition-colors hover:bg-(--bg-surface)/40 [&::-webkit-details-marker]:hidden">
                        <span>{t('settings.account.manualApiKey')}</span>
                        <ChevronRight
                            className="h-4 w-4 text-(--fg-tertiary) transition-transform duration-150 group-open:rotate-90"
                            aria-hidden="true"
                        />
                    </summary>
                    <div className="space-y-3 border-t border-(--border-subtle) px-4 py-3.5">
                        <p className="text-xs leading-relaxed text-(--fg-tertiary)">
                            {t('settings.account.manualApiKeyHint')}
                        </p>
                        <div className="space-y-1.5">
                            <div className="flex items-center justify-between gap-2">
                                <label htmlFor={apiKeyInputId} className="block text-xs font-medium text-(--fg-secondary)">
                                    {t('settings.apiKey')}
                                </label>
                                {hasStoredKey && (
                                    <button
                                        type="button"
                                        onClick={() =>
                                            onChange({
                                                apiKey: '',
                                                hasApiKey: false,
                                                clearApiKey: true,
                                                userId: '',
                                                email: '',
                                                tier: '',
                                            })
                                        }
                                        className="text-[11px] font-medium text-(--fg-tertiary) transition-colors hover:text-(--state-danger) cursor-pointer"
                                    >
                                        {t('settings.account.clearSavedApiKey')}
                                    </button>
                                )}
                            </div>
                            <div className="relative">
                                <input
                                    id={apiKeyInputId}
                                    type={showKey ? 'text' : 'password'}
                                    value={settings.apiKey}
                                    spellCheck={false}
                                    autoComplete="off"
                                    onChange={(e) =>
                                        onChange({
                                            apiKey: e.target.value,
                                            clearApiKey: false,
                                            ...(e.target.value.trim().length > 0
                                                ? { userId: '', email: '', tier: '' }
                                                : {}),
                                        })
                                    }
                                    placeholder={
                                        hasStoredKey
                                            ? t('settings.account.apiKeyStoredPlaceholder')
                                            : t('settings.apiKeyPlaceholder')
                                    }
                                    className={`${settingsInputClass} pr-9 font-mono`}
                                />
                                <button
                                    type="button"
                                    aria-label={showKey ? t('settings.account.hideApiKey') : t('settings.account.showApiKey')}
                                    aria-pressed={showKey}
                                    onClick={() => setShowKey(!showKey)}
                                    className="absolute right-2 top-1/2 -translate-y-1/2 rounded-(--radius-control) p-1 text-(--fg-tertiary) transition-colors hover:text-(--fg-primary) cursor-pointer"
                                >
                                    {showKey ? (
                                        <EyeOff className="h-3.5 w-3.5" aria-hidden="true" />
                                    ) : (
                                        <Eye className="h-3.5 w-3.5" aria-hidden="true" />
                                    )}
                                </button>
                            </div>
                        </div>
                    </div>
                </details>
            </SettingsGroup>
        </div>
    );
};
