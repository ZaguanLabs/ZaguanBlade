import React, { useEffect, useId, useState } from 'react';
import { useTranslation } from 'react-i18next';
import { invoke } from '@tauri-apps/api/core';
import { CheckCircle2, Loader2, Smartphone } from 'lucide-react';
import { QRCodeSVG } from 'qrcode.react';

interface RemoteControlStatusData {
    state: string;
    paired: boolean;
    telegram_chat_id: string | null;
    connected_at: number | null;
    bot_username: string | null;
}

export const RemoteSettings: React.FC = () => {
    const { t } = useTranslation();
    const [status, setStatus] = useState<RemoteControlStatusData | null>(null);
    const [isLoading, setIsLoading] = useState(false);
    const [error, setError] = useState<string | null>(null);
    const [tokenInput, setTokenInput] = useState('');
    const botTokenInputId = useId();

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
        return () => {
            mounted = false;
        };
    }, []);

    const handleConnectBot = async () => {
        if (!tokenInput.trim()) return;
        setIsLoading(true);
        setError(null);
        try {
            const s = await invoke<RemoteControlStatusData>('set_telegram_bot_token', { token: tokenInput });
            setStatus(s);
            setTokenInput('');
        } catch (e) {
            setError(String(e));
        } finally {
            setIsLoading(false);
        }
    };

    const handleDisconnect = async () => {
        setIsLoading(true);
        setError(null);
        try {
            const s = await invoke<RemoteControlStatusData>('disconnect_remote_control');
            setStatus(s);
        } catch (e) {
            setError(String(e));
        } finally {
            setIsLoading(false);
        }
    };

    const isDisconnected = !status || status.state === 'disconnected';
    const isConnected = status?.state === 'connected';

    const botUrl = status?.bot_username
        ? `https://t.me/${status.bot_username}`
        : null;

    return (
        <div className="space-y-6">
            <div>
                <h3 className="text-base font-semibold text-(--fg-primary) mb-1">{t('settings.remote.title')}</h3>
                <p className="text-sm text-(--fg-tertiary) mb-4">
                    {t('settings.remote.description')}
                </p>
            </div>

            {error && (
                <div className="rounded-[calc(var(--panel-radius)*0.75)] border border-[color-mix(in_srgb,var(--state-danger)_32%,transparent)] bg-[color-mix(in_srgb,var(--state-danger)_10%,transparent)] p-3 text-sm text-(--state-danger)">
                    {error}
                </div>
            )}

            {/* Disconnected State */}
            {isDisconnected && (
                <div className="border border-(--border-default) rounded-[calc(var(--panel-radius)+4px)] p-6 bg-[color-mix(in_srgb,var(--bg-panel)_88%,var(--bg-editor))] shadow-(--panel-shadow)">
                    <div className="flex flex-col gap-5">
                        <div className="flex items-center gap-4">
                            <div className="p-3 rounded-full bg-[color-mix(in_srgb,var(--accent-ai)_12%,transparent)] shrink-0">
                                <Smartphone className="w-8 h-8 text-(--accent-ai)" aria-hidden="true" />
                            </div>
                            <div>
                                <div className="text-sm font-medium text-(--fg-primary) mb-1">{t('settings.remote.createBotTitle')}</div>
                                <div className="text-xs text-(--fg-tertiary)">
                                    {t('settings.remote.createBotDescription')}
                                </div>
                            </div>
                        </div>

                        <div className="text-xs text-(--fg-secondary) space-y-2 bg-[color-mix(in_srgb,var(--bg-surface)_50%,transparent)] p-3 rounded-[calc(var(--panel-radius)*0.75)] border border-(--border-subtle)">
                            <p className="font-medium">{t('settings.remote.howToGetToken')}</p>
                            <ol className="list-decimal pl-4 space-y-1 text-(--fg-tertiary)">
                                <li>{t('settings.remote.step1')} <a href="https://t.me/BotFather" target="_blank" rel="noreferrer" className="text-(--accent-ai) hover:underline">@BotFather</a></li>
                                <li>{t('settings.remote.step2')} <code className="bg-(--bg-editor) px-1 rounded">/newbot</code> {t('settings.remote.step2Suffix')}</li>
                                <li>{t('settings.remote.step3')}</li>
                            </ol>
                        </div>

                        <div className="flex flex-col gap-2">
                            <label htmlFor={botTokenInputId} className="text-xs font-medium text-(--fg-secondary)">{t('settings.remote.botTokenLabel')}</label>
                            <div className="flex gap-3">
                                <input
                                    id={botTokenInputId}
                                    type="password"
                                    value={tokenInput}
                                    onChange={(e) => setTokenInput(e.target.value)}
                                    placeholder="1234567890:AAH..."
                                    className="flex-1 px-3 py-2 bg-(--bg-input) border border-(--border-input) rounded-[calc(var(--panel-radius)*0.75)] text-sm text-(--fg-primary) placeholder:text-(--fg-tertiary) focus:outline-none focus:border-(--border-focus) focus:ring-1 focus:ring-(--border-focus) transition-all"
                                />
                                <button
                                    type="button"
                                    onClick={handleConnectBot}
                                    disabled={isLoading || !tokenInput.trim()}
                                    className="shrink-0 flex items-center gap-2 rounded-[calc(var(--panel-radius)*0.65)] bg-(--accent-ai) px-5 py-2.5 text-sm font-medium text-(--fg-bright) transition-all hover:brightness-110 disabled:cursor-not-allowed disabled:opacity-50"
                                >
                                    {isLoading ? <Loader2 aria-hidden="true" className="w-4 h-4 animate-spin" /> : t('settings.remote.connect')}
                                </button>
                            </div>
                        </div>
                    </div>
                </div>
            )}

            {/* Connected State */}
            {isConnected && (
                <div className="space-y-4">
                    {/* Connection Card */}
                    <div className="border border-[color-mix(in_srgb,var(--state-success)_30%,var(--border-default))] rounded-[calc(var(--panel-radius)+4px)] p-5 bg-[color-mix(in_srgb,var(--state-success)_8%,var(--bg-panel))] shadow-(--panel-shadow)">
                        <div className="flex items-start gap-4">
                            <div className="p-2.5 rounded-[calc(var(--panel-radius)*0.65)] bg-[color-mix(in_srgb,var(--state-success)_18%,transparent)]">
                                <CheckCircle2 className="w-6 h-6 text-[var(--state-success)]" aria-hidden="true" />
                            </div>
                            <div className="flex-1">
                                <div className="text-sm font-medium text-(--fg-primary)">
                                    {t('settings.remote.botConfigured')}
                                </div>
                                {status.bot_username && (
                                    <div className="text-xs text-(--fg-secondary) mt-0.5">
                                        {t('settings.remote.botUsername')} <span className="font-medium text-(--fg-primary)">@{status.bot_username}</span>
                                    </div>
                                )}
                                <div className="text-[10px] text-(--fg-tertiary) mt-1">
                                    {t('settings.remote.statusLabel')} {status.paired ? t('settings.remote.statusPaired') : t('settings.remote.statusWaiting')}
                                </div>
                            </div>
                            <button
                                type="button"
                                onClick={handleDisconnect}
                                disabled={isLoading}
                                className="rounded-[calc(var(--panel-radius)*0.65)] px-3 py-1.5 text-xs font-medium text-(--state-danger) border border-[color-mix(in_srgb,var(--state-danger)_30%,var(--border-default))] bg-[color-mix(in_srgb,var(--state-danger)_8%,transparent)] hover:bg-[color-mix(in_srgb,var(--state-danger)_16%,transparent)] transition-colors disabled:opacity-50"
                            >
                                {t('settings.remote.disconnect')}
                            </button>
                        </div>
                    </div>

                    {/* QR Code to chat with bot */}
                    {botUrl && (
                        <div className="border border-(--border-focus) rounded-[calc(var(--panel-radius)+4px)] p-6 bg-[color-mix(in_srgb,var(--accent-ai)_5%,var(--bg-panel))] shadow-(--panel-shadow)">
                            <div className="flex flex-col items-center gap-5">
                                <div className="text-center">
                                    <div className="text-sm font-medium text-(--fg-primary) mb-1">{t('settings.remote.openChatTitle')}</div>
                                    <div className="text-xs text-(--fg-tertiary)">
                                        {t('settings.remote.qrDescription')} <code className="bg-(--bg-editor) px-1 rounded">/start</code> {t('settings.remote.qrDescriptionSuffix')}
                                    </div>
                                </div>

                                <div className="rounded-[calc(var(--panel-radius)+2px)] border-2 border-(--border-focus) p-3 bg-[#1a1a2e] shadow-(--shadow-lg)">
                                    <QRCodeSVG
                                        value={botUrl}
                                        size={180}
                                        fgColor="#ffffff"
                                        bgColor="#1a1a2e"
                                        level="L"
                                    />
                                </div>

                                <a
                                    href={botUrl}
                                    target="_blank"
                                    rel="noreferrer"
                                    className="text-xs text-(--accent-ai) hover:brightness-110 font-mono break-all text-center max-w-[320px] underline underline-offset-2"
                                >
                                    {botUrl}
                                </a>
                            </div>
                        </div>
                    )}

                    {/* Feature Info */}
                    <div className="border border-(--border-default) rounded-[calc(var(--panel-radius)+2px)] p-4 bg-(--bg-surface) space-y-3">
                        <div className="text-xs font-medium uppercase tracking-[0.16em] text-(--fg-secondary)">
                            {t('settings.remote.featuresTitle')}
                        </div>
                        <div className="space-y-2">
                            {[
                                t('settings.remote.featureCommands'),
                                t('settings.remote.featureApprovals'),
                                t('settings.remote.featureOutput'),
                            ].map((item, i) => (
                                <div key={i} className="flex items-center gap-2 text-xs text-(--fg-secondary)">
                                    <span className="h-1.5 w-1.5 rounded-full bg-(--accent-ai) shrink-0" />
                                    {item}
                                </div>
                            ))}
                        </div>
                    </div>
                </div>
            )}

            {/* Info footer */}
            <div className="flex items-center gap-2 text-[11px] text-(--fg-tertiary)">
                <span className="h-2 w-2 rounded-full bg-(--accent-ai)" />
                <span>{t('settings.remote.requiresRunning')}</span>
            </div>
        </div>
    );
};
