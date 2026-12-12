import { useEffect, useRef, useState } from 'react';
import { useTranslation } from 'react-i18next';
import { invoke } from '@tauri-apps/api/core';
import { ConfirmModal } from '../ui/Modal';
import type { IntegrationDefinition, IntegrationLaunchReview, IntegrationProbeResult } from '../../types/integrations';
import { IntegrationProbeRequest, integrationProbeErrorKey } from '../../utils/integrationProbe';
import { IntegrationToolCatalog } from './IntegrationToolCatalog';
import { LaunchReviewDetails } from './IntegrationLaunchReview';
import { SettingsAlert, settingsSubtleButtonClass } from './SettingsPrimitives';

export interface ConnectionTestContext {
    revision?: string | null;
    workspacePath?: string | null;
    canTest?: boolean;
    /** Saves the unsaved settings without closing them, so a connection can
     * start from the saved configuration. Set only while there is something
     * to save. */
    saveFirst?: () => Promise<boolean>;
}

export function IntegrationConnectionTest({
    entry,
    revision,
    workspacePath,
    canTest,
}: ConnectionTestContext & { entry: IntegrationDefinition }) {
    const { t } = useTranslation();
    const request = useRef<IntegrationProbeRequest | null>(null);
    const launching = useRef(false);
    const [review, setReview] = useState<IntegrationLaunchReview | null>(null);
    const [busy, setBusy] = useState(false);
    const [result, setResult] = useState<IntegrationProbeResult | null>(null);
    const [error, setError] = useState<string | null>(null);
    const isHttp = entry.connection.protocol === 'mcp' && entry.connection.transport.type === 'streamable_http';

    useEffect(() => {
        setReview(null);
        setBusy(false);
        setResult(null);
        setError(null);
        return () => {
            request.current?.dispose();
            request.current = null;
            launching.current = false;
        };
    }, [entry, revision, workspacePath, canTest]);

    const cancel = () => {
        request.current?.dispose();
        request.current = null;
        launching.current = false;
        setReview(null);
        setBusy(false);
    };

    const prepare = async () => {
        if (!canTest || !revision || !workspacePath || request.current) return;
        const current = new IntegrationProbeRequest(invoke);
        request.current = current;
        setBusy(true);
        setError(null);
        setResult(null);
        try {
            const next = await current.prepare(entry.id, revision, workspacePath);
            if (request.current === current) setReview(next);
        } catch (failure) {
            if (request.current === current) {
                setError(integrationProbeErrorKey(failure));
                cancel();
            }
        } finally {
            if (request.current === current) setBusy(false);
        }
    };

    const run = async () => {
        const current = request.current;
        if (!current || busy || launching.current) return;
        launching.current = true;
        setReview(null);
        setBusy(true);
        try {
            const next = await current.run();
            if (request.current === current) setResult(next);
        } catch (failure) {
            if (request.current === current) setError(integrationProbeErrorKey(failure));
        } finally {
            if (request.current === current) {
                request.current = null;
                launching.current = false;
                setBusy(false);
            }
        }
    };

    return (
        <div className="space-y-2 border-t border-(--border-subtle) pt-3">
            <div className="flex flex-wrap items-center gap-2">
                <button
                    type="button"
                    className={settingsSubtleButtonClass}
                    onClick={() => void prepare()}
                    disabled={!canTest || !revision || !workspacePath || busy || !!review}
                >
                    {t(`settings.integrations.test.${busy ? 'testing' : 'button'}`)}
                </button>
                {busy ? (
                    <button type="button" className={settingsSubtleButtonClass} onClick={cancel}>
                        {t('common.cancel')}
                    </button>
                ) : null}
                {!workspacePath || !canTest ? (
                    <span className="text-xs text-(--fg-tertiary)">
                        {t(`settings.integrations.test.${!workspacePath ? 'workspaceNeeded' : 'saveFirst'}`)}
                    </span>
                ) : null}
            </div>
            {error ? <SettingsAlert tone="danger">{t(error)}</SettingsAlert> : null}
            {result ? (
                <SettingsAlert tone="success">
                    <p>{t(`settings.integrations.test.${isHttp ? 'successHttp' : 'success'}`, { version: result.protocol_version })}</p>
                    <p className="mt-0.5 text-(--fg-secondary)">
                        {entry.connection.protocol === 'mcp'
                            ? t('settings.integrations.test.mcpResult', {
                                count: result.tools,
                                resources: t(result.resources ? 'common.yes' : 'common.no'),
                                prompts: t(result.prompts ? 'common.yes' : 'common.no'),
                            })
                            : t('settings.integrations.test.acpResult', { count: result.authentication_methods })}
                    </p>
                </SettingsAlert>
            ) : null}
            {result?.catalog && result.catalog.integration_id === entry.id ? (
                <IntegrationToolCatalog key={result.catalog.revision} catalog={result.catalog} serverName={entry.name} />
            ) : null}
            <ConfirmModal
                isOpen={!!review}
                title={t('settings.integrations.test.reviewTitle', { name: entry.name })}
                confirmLabel={t('settings.integrations.test.allowOnce')}
                onConfirm={() => void run()}
                onCancel={cancel}
                message={<LaunchReviewDetails review={review} purpose="test" />}
            />
        </div>
    );
}
