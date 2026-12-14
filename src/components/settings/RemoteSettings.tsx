import React, { useEffect, useId, useState } from 'react';
import { useTranslation } from 'react-i18next';
import { invoke } from '@tauri-apps/api/core';
import { listenSafe } from '../../services/tauriEvents';
import {
    Check,
    CheckCircle2,
    ExternalLink,
    Eye,
    EyeOff,
    Loader2,
    RefreshCw,
    Smartphone,
} from 'lucide-react';
import { QRCodeSVG } from 'qrcode.react';
import {
    SettingsAlert,
    SettingsBadge,
    SettingsGroup,
    SettingsSectionHeader,
    settingsDangerButtonClass,
    settingsInputClass,
    settingsPrimaryButtonClass,
    settingsSubtleButtonClass,
} from './SettingsPrimitives';

interface RemoteControlStatusData {
    state: string;
    paired: boolean;
    telegram_chat_id: string | null;
    connected_at: number | null;
    bot_username: string | null;
    pairing_url?: string | null;
    pairing_expires_at?: number | null;
}

interface RemoteSettingsProps {
    onTokenChanged?: () => void | Promise<void>;
    onBusyChange?: (busy: boolean) => void;
}

export const RemoteSettings: React.FC<RemoteSettingsProps> = ({ onTokenChanged, onBusyChange }) => {
    const { t } = useTranslation();
    const [status, setStatus] = useState<RemoteControlStatusData | null>(null);
    const [isLoading, setIsLoading] = useState(false);
    const [error, setError] = useState<string | null>(null);
    const [tokenInput, setTokenInput] = useState('');
    const [showToken, setShowToken] = useState(false);
    const botTokenInputId = useId();

    useEffect(() => {
        if (!isLoading) return;
        onBusyChange?.(true);
        return () => onBusyChange?.(false);
    }, [isLoading, onBusyChange]);

    useEffect(() => {
        let mounted = true;
        void (async () => {
            try {
                const s = await invoke<RemoteControlStatusData>('get_remote_control_status');
                if (mounted) {
                    setStatus(s);
                }
            } catch (e) {
                console.error('[Remote] Failed to load status:', e);
            }
        })();
        const unlisten = listenSafe<RemoteControlStatusData>('remote_control_status', (event) => {
            if (mounted && event.payload) {
                setStatus(event.payload);
            }
        });
        return () => {
            mounted = false;
            unlisten();
        };
    }, []);

    const handleConnectBot = async () => {
        if (!tokenInput.trim() || isLoading) return;
        setIsLoading(true);
        setError(null);
        try {
            const s = await invoke<RemoteControlStatusData>('set_telegram_bot_token', { token: tokenInput });
            setStatus(s);
            setTokenInput('');
            await onTokenChanged?.();
        } catch (e) {
            setError(String(e));
        } finally {
            setIsLoading(false);
        }
    };

    const handleDisconnect = async () => {
        if (isLoading) return;
        setIsLoading(true);
        setError(null);
        try {
            const s = await invoke<RemoteControlStatusData>('disconnect_remote_control');
            setStatus(s);
            await onTokenChanged?.();
        } catch (e) {
            setError(String(e));
        } finally {
            setIsLoading(false);
        }
    };

    const handleRegeneratePairing = async () => {
        if (isLoading) return;
        setIsLoading(true);
        setError(null);
        try {
            const s = await invoke<RemoteControlStatusData>('regenerate_telegram_pairing_token');
            setStatus(s);
        } catch (e) {
            setError(String(e));
        } finally {
            setIsLoading(false);
        }
    };

    const isDisconnected = !status || status.state === 'disconnected';
    const isConnected = status?.state === 'connected';
    const pairingUrl = !status?.paired ? (status?.pairing_url ?? null) : null;

    return (
        <div className="space-y-6">
            <SettingsSectionHeader
                title={t('settings.remote.title')}
                description={t('settings.remote.description')}
            />

            {error && <SettingsAlert tone="danger">{error}</SettingsAlert>}

            {/* Disconnected State */}
            {isDisconnected && (
                <SettingsGroup title={t('settings.remote.setupGroup')}>
                    <div className="flex items-start gap-3 p-4">
                        <div className="flex h-9 w-9 shrink-0 items-center justify-center rounded-(--radius-popover) border border-(--border-default) bg-(--bg-surface) text-(--accent-ai)">
                            <Smartphone className="h-4 w-4" aria-hidden="true" />
                        </div>
                        <div className="min-w-0">
                            <h4 className="text-[13px] font-semibold text-(--fg-primary)">
                                {t('settings.remote.createBotTitle')}
                            </h4>
                            <p className="mt-0.5 text-xs leading-relaxed text-(--fg-tertiary)">
                                {t('settings.remote.createBotDescription')}
                            </p>
                        </div>
                    </div>

                    <div className="space-y-2 bg-(--bg-editor)/45 px-4 py-3 text-xs">
                        <p className="font-medium text-(--fg-secondary)">{t('settings.remote.howToGetToken')}</p>
                        <ol className="list-decimal space-y-1 pl-4 text-(--fg-tertiary)">
                            <li>
                                {t('settings.remote.step1')}{' '}
                                <a
                                    href="https://t.me/BotFather"
                                    target="_blank"
                                    rel="noreferrer"
                                    className="font-medium text-(--accent-ai) hover:underline underline-offset-2"
                                >
                                    @BotFather
                                </a>
                            </li>
                            <li>
                                {t('settings.remote.step2')}{' '}
                                <code className="rounded bg-(--bg-surface) px-1 py-0.5 font-mono text-[11px] text-(--fg-primary)">
                                    /newbot
                                </code>{' '}
                                {t('settings.remote.step2Suffix')}
                            </li>
                            <li>{t('settings.remote.step3')}</li>
                        </ol>
                    </div>

                    <div className="space-y-1.5 p-4">
                        <label htmlFor={botTokenInputId} className="block text-xs font-medium text-(--fg-secondary)">
                            {t('settings.remote.botTokenLabel')}
                        </label>
                        <div className="flex gap-2">
                            <div className="relative flex-1">
                                <input
                                    id={botTokenInputId}
                                    type={showToken ? 'text' : 'password'}
                                    spellCheck={false}
                                    autoComplete="off"
                                    value={tokenInput}
                                    onChange={(e) => setTokenInput(e.target.value)}
                                    onKeyDown={(e) => {
                                        if (e.key === 'Enter' && tokenInput.trim() && !isLoading) {
                                            e.preventDefault();
                                            void handleConnectBot();
                                        }
                                    }}
                                    placeholder="1234567890:AAH..."
                                    className={`${settingsInputClass} pr-9 font-mono`}
                                />
                                <button
                                    type="button"
                                    aria-label={showToken ? t('settings.remote.hideBotToken') : t('settings.remote.showBotToken')}
                                    aria-pressed={showToken}
                                    onClick={() => setShowToken((v) => !v)}
                                    className="absolute right-2 top-1/2 -translate-y-1/2 rounded-(--radius-control) p-1 text-(--fg-tertiary) transition-colors hover:text-(--fg-primary) cursor-pointer"
                                >
                                    {showToken ? (
                                        <EyeOff className="h-3.5 w-3.5" aria-hidden="true" />
                                    ) : (
                                        <Eye className="h-3.5 w-3.5" aria-hidden="true" />
                                    )}
                                </button>
                            </div>
                            <button
                                type="button"
                                onClick={() => void handleConnectBot()}
                                disabled={isLoading || !tokenInput.trim()}
                                className={settingsPrimaryButtonClass}
                            >
                                {isLoading ? (
                                    <Loader2 aria-hidden="true" className="h-3.5 w-3.5 animate-spin" />
                                ) : (
                                    t('settings.remote.connect')
                                )}
                            </button>
                        </div>
                    </div>
                </SettingsGroup>
            )}

            {/* Connected State */}
            {isConnected && (
                <SettingsGroup>
                    {/* Header Row */}
                    <div className="flex flex-wrap items-center justify-between gap-3 p-4">
                        <div className="flex min-w-0 items-center gap-3">
                            <div className="flex h-9 w-9 shrink-0 items-center justify-center rounded-(--radius-popover) border border-[color-mix(in_srgb,var(--accent-green)_32%,transparent)] bg-[color-mix(in_srgb,var(--accent-green)_12%,transparent)] text-(--accent-green)">
                                <CheckCircle2 className="h-4 w-4" aria-hidden="true" />
                            </div>
                            <div className="min-w-0">
                                <div className="flex flex-wrap items-center gap-2">
                                    <span className="text-[13px] font-semibold text-(--fg-primary)">
                                        {t('settings.remote.botConfigured')}
                                    </span>
                                    <SettingsBadge tone={status.paired ? 'success' : 'warning'}>
                                        {status.paired
                                            ? t('settings.remote.statusPaired')
                                            : t('settings.remote.statusWaiting')}
                                    </SettingsBadge>
                                </div>
                                {status.bot_username && (
                                    <div className="mt-0.5 text-xs text-(--fg-secondary)">
                                        {t('settings.remote.botUsername')}{' '}
                                        <span className="font-mono font-medium text-(--fg-primary)">
                                            @{status.bot_username}
                                        </span>
                                    </div>
                                )}
                            </div>
                        </div>

                        <button
                            type="button"
                            onClick={() => void handleDisconnect()}
                            disabled={isLoading}
                            className={settingsDangerButtonClass}
                        >
                            {t('settings.remote.disconnect')}
                        </button>
                    </div>

                    {/* QR + Capabilities Side-by-Side */}
                    <div className="grid gap-5 p-4 sm:grid-cols-[auto_1fr] sm:items-center">
                        {!status.paired && (
                            <div className="flex flex-col items-center gap-2">
                                {pairingUrl ? (
                                    <>
                                        <div className="rounded-(--radius-popover) border border-(--border-default) bg-white p-2.5 shadow-sm">
                                            <QRCodeSVG
                                                value={pairingUrl}
                                                size={136}
                                                fgColor="#111827"
                                                bgColor="#ffffff"
                                                level="M"
                                            />
                                        </div>
                                        <a
                                            href={pairingUrl}
                                            target="_blank"
                                            rel="noreferrer"
                                            className="inline-flex items-center gap-1 font-mono text-[11px] text-(--accent-ai) hover:underline underline-offset-2"
                                        >
                                            @{status.bot_username}
                                            <ExternalLink className="h-3 w-3" aria-hidden="true" />
                                        </a>
                                    </>
                                ) : (
                                    <p className="max-w-[160px] text-center text-xs text-(--fg-tertiary)">
                                        {t('settings.remote.pairingCodeExpired')}
                                    </p>
                                )}
                                <button
                                    type="button"
                                    onClick={() => void handleRegeneratePairing()}
                                    disabled={isLoading}
                                    className={settingsSubtleButtonClass}
                                >
                                    <RefreshCw className="h-3 w-3" aria-hidden="true" />
                                    {t('settings.remote.regeneratePairingCode')}
                                </button>
                            </div>
                        )}

                        <div className="space-y-3">
                            <div>
                                <div className="text-[13px] font-medium text-(--fg-primary)">
                                    {t('settings.remote.openChatTitle')}
                                </div>
                                {status.paired ? (
                                    <p className="mt-0.5 text-xs leading-relaxed text-(--fg-tertiary)">
                                        {t('settings.remote.pairedSessionHint')}
                                    </p>
                                ) : (
                                    <p className="mt-0.5 text-xs leading-relaxed text-(--fg-tertiary)">
                                        {t('settings.remote.qrDescription')}{' '}
                                        <code className="rounded bg-(--bg-surface) px-1 py-0.5 font-mono text-[11px] text-(--fg-primary)">
                                            /start
                                        </code>{' '}
                                        {t('settings.remote.qrDescriptionSuffix')}
                                    </p>
                                )}
                            </div>

                            <div className="space-y-1.5 border-t border-(--border-subtle) pt-2.5">
                                <div className="text-[11px] font-semibold uppercase tracking-[0.08em] text-(--fg-tertiary)">
                                    {t('settings.remote.featuresTitle')}
                                </div>
                                <ul className="space-y-1 text-xs text-(--fg-secondary)">
                                    {[
                                        t('settings.remote.featureCommands'),
                                        t('settings.remote.featureApprovals'),
                                        t('settings.remote.featureOutput'),
                                    ].map((item, i) => (
                                        <li key={i} className="flex items-start gap-2">
                                            <Check className="mt-0.5 h-3 w-3 shrink-0 text-(--accent-ai)" aria-hidden="true" />
                                            <span>{item}</span>
                                        </li>
                                    ))}
                                </ul>
                            </div>
                        </div>
                    </div>
                </SettingsGroup>
            )}

            <p className="text-xs text-(--fg-tertiary)">
                {t('settings.remote.requiresRunning')}
            </p>
        </div>
    );
};
