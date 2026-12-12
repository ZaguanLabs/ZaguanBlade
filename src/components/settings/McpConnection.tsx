import { useEffect, useRef, useState } from 'react';
import { invoke } from '@tauri-apps/api/core';
import { useTranslation } from 'react-i18next';
import type { IntegrationDefinition, IntegrationLaunchReview, McpCatalog, McpConnectionStatus } from '../../types/integrations';
import type { ConnectionTestContext } from './IntegrationConnectionTest';
import { McpConnectionRequest } from '../../utils/mcpConnection';
import { integrationProbeErrorKey } from '../../utils/integrationProbe';
import { ConfirmModal } from '../ui/Modal';
import { IntegrationToolCatalog } from './IntegrationToolCatalog';
import { LaunchReviewDetails } from './IntegrationLaunchReview';
import {
    SettingsAlert,
    SettingsBadge,
    settingsDangerButtonClass,
    settingsSubtleButtonClass,
} from './SettingsPrimitives';

export interface LiveConnectionContext {
    status?: McpConnectionStatus;
    phase: 'loading' | 'ready' | 'failed';
    update: (status: McpConnectionStatus) => void;
    /** Whether this server connects automatically in the workspace. */
    remembered?: boolean;
    setRemembered?: (remembered: boolean) => void;
}

export function McpConnection({
    entry,
    revision,
    workspacePath,
    canTest,
    saveFirst,
    live,
}: ConnectionTestContext & { entry: IntegrationDefinition; live: LiveConnectionContext }) {
    const { t } = useTranslation();
    const request = useRef<McpConnectionRequest | null>(null);
    const operation = useRef(0);
    const [review, setReview] = useState<IntegrationLaunchReview | null>(null);
    const [busy, setBusy] = useState(false);
    const [error, setError] = useState<string | null>(null);
    const [catalog, setCatalog] = useState<McpCatalog | null>(null);
    const [automatic, setAutomatic] = useState(true);
    const [saving, setSaving] = useState(false);
    // Set while unsaved settings are being saved for Connect; the connection
    // starts once the saved revision arrives.
    const connectAfterSave = useRef(false);
    const status = live.status;

    useEffect(() => {
        setReview(null);
        setBusy(false);
        setError(null);
        return () => {
            operation.current += 1;
            request.current?.dispose();
            request.current = null;
        };
    }, [entry, revision, workspacePath, canTest]);

    useEffect(() => {
        let disposed = false;
        setCatalog(null);
        if (live.phase !== 'ready' || status?.phase !== 'connected' || !status.catalog_revision) return;
        void invoke<McpCatalog>('get_mcp_catalog', { connectionId: status.connection_id })
            .then(next => {
                if (!disposed && next.integration_id === entry.id && next.revision === status.catalog_revision) {
                    setCatalog(next);
                }
            })
            .catch(failure => {
                if (!disposed) setError(integrationProbeErrorKey(failure));
            });
        return () => {
            disposed = true;
        };
    }, [entry.id, status?.connection_id, status?.catalog_revision, status?.phase, live.phase]);

    const cancel = () => {
        request.current?.dispose();
        request.current = null;
        operation.current += 1;
        setReview(null);
        setBusy(false);
    };

    const prepare = async () => {
        if (!canTest || !revision || !workspacePath || request.current || busy) return;
        const current = new McpConnectionRequest(invoke);
        request.current = current;
        setBusy(true);
        setError(null);
        try {
            const next = await current.prepare(entry.id, revision, workspacePath);
            if (request.current === current) {
                setAutomatic(true);
                setReview(next);
            }
        } catch (failure) {
            if (request.current === current) {
                setError(integrationProbeErrorKey(failure));
                cancel();
            }
        } finally {
            if (request.current === current) setBusy(false);
        }
    };

    useEffect(() => {
        if (!connectAfterSave.current || !canTest) return;
        connectAfterSave.current = false;
        void prepare();
        // Runs once the save lands; `prepare` is rebuilt every render and reads that render's state.
        // eslint-disable-next-line react-hooks/exhaustive-deps
    }, [canTest, revision]);

    const start = async () => {
        if (canTest) {
            void prepare();
            return;
        }
        if (!saveFirst || saving) return;
        connectAfterSave.current = true;
        setSaving(true);
        setError(null);
        try {
            if (!(await saveFirst())) connectAfterSave.current = false;
        } finally {
            setSaving(false);
        }
    };

    const connect = async () => {
        const current = request.current;
        if (!current || busy) return;
        setBusy(true);
        setReview(null);
        try {
            const next = await current.connect(automatic);
            if (request.current === current && next) {
                live.update(next);
                live.setRemembered?.(automatic);
            }
        } catch (failure) {
            if (request.current === current) setError(integrationProbeErrorKey(failure));
        } finally {
            if (request.current === current) {
                request.current = null;
                setBusy(false);
            }
        }
    };

    const control = async (command: 'disconnect_mcp' | 'refresh_mcp_catalog') => {
        if (!status || busy) return;
        const current = ++operation.current;
        setBusy(true);
        setError(null);
        setCatalog(null);
        live.update({
            ...status,
            phase: command === 'disconnect_mcp' ? 'stopping' : 'refreshing',
            catalog_revision: null,
        });
        try {
            await invoke(command, { connectionId: status.connection_id });
        } catch (failure) {
            if (operation.current === current) setError(integrationProbeErrorKey(failure));
        } finally {
            if (operation.current === current) setBusy(false);
        }
    };

    const forget = async () => {
        if (busy) return;
        setBusy(true);
        setError(null);
        try {
            await invoke('forget_mcp_launch', { integrationId: entry.id });
            live.setRemembered?.(false);
        } catch (failure) {
            setError(integrationProbeErrorKey(failure));
        } finally {
            setBusy(false);
        }
    };

    const active = status && ['connecting', 'connected', 'refreshing', 'stopping'].includes(status.phase);
    const liveKey = live.phase === 'ready'
        ? (status?.phase ?? 'disconnected')
        : live.phase === 'failed'
            ? 'statusUnavailable'
            : 'checking';
    const badgeTone =
        liveKey === 'connected'
            ? 'success'
            : liveKey === 'failed' || liveKey === 'statusUnavailable'
                ? 'danger'
                : liveKey === 'connecting' || liveKey === 'refreshing' || liveKey === 'stopping'
                    ? 'accent'
                    : 'neutral';

    return (
        <section className="space-y-2.5 border-t border-(--border-subtle) pt-3">
            <div className="flex flex-wrap items-center justify-between gap-2">
                <h4 className="text-xs font-semibold text-(--fg-primary)">{t('settings.integrations.connection.title')}</h4>
                <SettingsBadge tone={badgeTone}>
                    <span role="status">{t(`settings.integrations.connection.${liveKey}`)}</span>
                </SettingsBadge>
            </div>
            <p className="text-xs leading-relaxed text-(--fg-tertiary)">{t('settings.integrations.connection.help')}</p>

            <div className="flex flex-wrap gap-2">
                {!active ? (
                    <button
                        type="button"
                        className={settingsSubtleButtonClass}
                        onClick={() => void start()}
                        disabled={
                            live.phase !== 'ready' ||
                            !entry.enabled ||
                            !(canTest || saveFirst) ||
                            saving ||
                            !revision ||
                            !workspacePath ||
                            busy ||
                            !!review
                        }
                    >
                        {t(`settings.integrations.connection.${!canTest && (saveFirst || saving) ? 'saveAndConnect' : 'connect'}`)}
                    </button>
                ) : null}
                {active ? (
                    <button
                        type="button"
                        className={settingsDangerButtonClass + ' px-2.5 py-1'}
                        onClick={() => void control('disconnect_mcp')}
                        disabled={busy || status.phase === 'stopping'}
                    >
                        {t('settings.integrations.connection.disconnect')}
                    </button>
                ) : null}
                {status?.phase === 'connected' ? (
                    <button
                        type="button"
                        className={settingsSubtleButtonClass}
                        onClick={() => void control('refresh_mcp_catalog')}
                        disabled={busy || !canTest}
                    >
                        {t('settings.integrations.connection.refresh')}
                    </button>
                ) : null}
                {busy && request.current ? (
                    <button type="button" className={settingsSubtleButtonClass} onClick={cancel}>
                        {t('common.cancel')}
                    </button>
                ) : null}
            </div>

            {!entry.enabled ? <p className="text-xs text-(--fg-tertiary)">{t('settings.integrations.connection.enableFirst')}</p> : null}
            {live.remembered ? (
                <div className="flex flex-wrap items-center justify-between gap-2 rounded-(--radius-control) border border-(--border-subtle) bg-(--bg-editor)/45 px-3 py-2">
                    <p className="text-xs text-(--fg-tertiary)">{t('settings.integrations.connection.automatic')}</p>
                    <button
                        type="button"
                        className={settingsSubtleButtonClass}
                        onClick={() => void forget()}
                        disabled={busy}
                    >
                        {t('settings.integrations.connection.forget')}
                    </button>
                </div>
            ) : null}
            {error || status?.error ? (
                <SettingsAlert tone="danger">{t(error ?? integrationProbeErrorKey(status?.error))}</SettingsAlert>
            ) : null}
            {catalog && live.phase === 'ready' && status?.phase === 'connected' && catalog.revision === status.catalog_revision ? (
                <IntegrationToolCatalog catalog={catalog} serverName={entry.name} origin="connection" />
            ) : null}
            <ConfirmModal
                isOpen={!!review}
                title={t('settings.integrations.connection.reviewTitle', { name: entry.name })}
                confirmLabel={t('settings.integrations.connection.allow')}
                onConfirm={() => void connect()}
                onCancel={cancel}
                message={
                    <>
                        <LaunchReviewDetails review={review} purpose="connection" />
                        <label className="mt-3 flex items-start gap-2 text-sm text-(--fg-secondary)">
                            <input
                                type="checkbox"
                                className="mt-0.5 accent-(--accent-ai)"
                                checked={automatic}
                                onChange={event => setAutomatic(event.target.checked)}
                            />
                            {t('settings.integrations.connection.remember')}
                        </label>
                    </>
                }
            />
        </section>
    );
}
