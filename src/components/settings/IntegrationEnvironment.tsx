import { useEffect, useRef, useState } from 'react';
import { invoke } from '@tauri-apps/api/core';
import { useTranslation } from 'react-i18next';
import { ChevronDown, ChevronRight, Trash2 } from 'lucide-react';
import type { ConfigValue, IntegrationDefinition } from '../../types/integrations';
import { integrationProbeErrorKey } from '../../utils/integrationProbe';
import {
    settingsDangerButtonClass,
    settingsInputClass,
    settingsSelectClass,
    settingsSubtleButtonClass,
} from './SettingsPrimitives';

/** Named configuration values. Each value is plain text or a reference to a
 * credential stored for this integration; credential values are never shown. */
function ConfigValues({
    values,
    onChange,
    labels,
    validName,
    initial,
}: {
    values: Record<string, ConfigValue>;
    onChange: (values: Record<string, ConfigValue>) => void;
    labels: 'environment' | 'headers';
    validName: (name: string) => boolean;
    initial: (name: string) => ConfigValue;
}) {
    const { t } = useTranslation();
    const [name, setName] = useState('');
    const entries = Object.entries(values);
    // Header names are case-insensitive; environment variable names are not.
    const same = (existing: string) =>
        labels === 'headers' ? existing.toLowerCase() === name.toLowerCase() : existing === name;
    const valid = validName(name) && !Object.keys(values).some(same);

    return (
        <details className="group/sub rounded-(--radius-control) border border-(--border-subtle) bg-(--bg-editor)/45">
            <summary className="flex cursor-pointer list-none items-center justify-between gap-2 px-3 py-2 text-xs font-medium text-(--fg-secondary) hover:text-(--fg-primary) [&::-webkit-details-marker]:hidden">
                <span className="flex items-center gap-1.5">
                    <ChevronRight
                        className="h-3.5 w-3.5 text-(--fg-tertiary) transition-transform duration-150 group-open/sub:rotate-90"
                        aria-hidden="true"
                    />
                    {t(`settings.integrations.${labels}.title`)}
                </span>
                {entries.length > 0 && (
                    <span className="font-mono text-[11px] tabular-nums text-(--fg-tertiary)">
                        {entries.length}
                    </span>
                )}
            </summary>

            <div className="space-y-3 border-t border-(--border-subtle) p-3">
                <p className="text-xs text-(--fg-tertiary)">{t(`settings.integrations.${labels}.help`)}</p>

                {entries.map(([key, value]) => (
                    <div
                        key={key}
                        className="space-y-2 rounded-(--radius-control) border border-(--border-default) bg-(--bg-panel)/70 p-2.5"
                    >
                        <div className="flex items-center justify-between gap-2">
                            <span className="font-mono text-xs font-medium text-(--fg-primary) break-all">{key}</span>
                            <button
                                type="button"
                                className={settingsDangerButtonClass + ' px-2 py-0.5 text-[11px]'}
                                aria-label={t('settings.integrations.environment.remove', { name: key })}
                                onClick={() =>
                                    onChange(Object.fromEntries(Object.entries(values).filter(([itemName]) => itemName !== key)))
                                }
                            >
                                <Trash2 className="h-3 w-3" aria-hidden="true" />
                                {t('settings.integrations.remove')}
                            </button>
                        </div>

                        <div className="grid gap-2 sm:grid-cols-[130px_1fr]">
                            <label className="block space-y-1 text-[11px] font-medium text-(--fg-secondary)">
                                <span>{t('settings.integrations.environment.kind')}</span>
                                <div className="relative">
                                    <select
                                        className={`${settingsSelectClass} w-full`}
                                        value={value.kind}
                                        onChange={event =>
                                            onChange({
                                                ...values,
                                                [key]:
                                                    event.target.value === 'secret'
                                                        ? { kind: 'secret', name: key.toLowerCase() }
                                                        : { kind: 'text', value: '' },
                                            })
                                        }
                                    >
                                        <option value="text">{t('settings.integrations.environment.text')}</option>
                                        <option value="secret">{t('settings.integrations.environment.secret')}</option>
                                    </select>
                                    <ChevronDown
                                        className="pointer-events-none absolute right-2 top-1/2 h-3.5 w-3.5 -translate-y-1/2 text-(--fg-tertiary)"
                                        aria-hidden="true"
                                    />
                                </div>
                            </label>

                            <label className="block space-y-1 text-[11px] font-medium text-(--fg-secondary)">
                                <span>{t(`settings.integrations.environment.${value.kind === 'secret' ? 'secretName' : 'value'}`)}</span>
                                <input
                                    className={`${settingsInputClass} font-mono`}
                                    spellCheck={false}
                                    autoComplete="off"
                                    value={value.kind === 'secret' ? value.name : value.value}
                                    onChange={event =>
                                        onChange({
                                            ...values,
                                            [key]:
                                                value.kind === 'secret'
                                                    ? { kind: 'secret', name: event.target.value }
                                                    : { kind: 'text', value: event.target.value },
                                        })
                                    }
                                />
                            </label>
                        </div>
                    </div>
                ))}

                <div className="flex items-end gap-2">
                    <label className="block flex-1 space-y-1 text-xs font-medium text-(--fg-secondary)">
                        <span>{t(`settings.integrations.${labels}.name`)}</span>
                        <input
                            className={`${settingsInputClass} font-mono`}
                            spellCheck={false}
                            autoComplete="off"
                            value={name}
                            onChange={event => setName(event.target.value)}
                        />
                    </label>
                    <button
                        type="button"
                        className={settingsSubtleButtonClass + ' py-1.5'}
                        disabled={!valid || Object.keys(values).length >= (labels === 'headers' ? 64 : 128)}
                        onClick={() => {
                            if (!valid) return;
                            onChange({ ...values, [name]: initial(name) });
                            setName('');
                        }}
                    >
                        {t(`settings.integrations.${labels}.add`)}
                    </button>
                </div>
            </div>
        </details>
    );
}

export function IntegrationEnvironment({
    env,
    onChange,
}: {
    env: Record<string, ConfigValue>;
    onChange: (env: Record<string, ConfigValue>) => void;
}) {
    return (
        <ConfigValues
            values={env}
            onChange={onChange}
            labels="environment"
            validName={name => /^[A-Za-z_][A-Za-z0-9_]*$/.test(name) && name.length <= 128}
            initial={() => ({ kind: 'text', value: '' })}
        />
    );
}

/** Header names the transport sets itself; the backend rejects them too. */
const reservedHeaders = new Set([
    'accept',
    'content-type',
    'content-length',
    'host',
    'connection',
    'transfer-encoding',
    'mcp-session-id',
    'mcp-protocol-version',
    'mcp-method',
    'mcp-name',
    'last-event-id',
]);
const credentialHeaders = new Set(['authorization', 'proxy-authorization', 'cookie']);

export function validHeaderName(name: string): boolean {
    const lower = name.toLowerCase();
    return /^[!#$%&'*+.^_`|~0-9A-Za-z-]{1,128}$/.test(name) && !reservedHeaders.has(lower) && !lower.startsWith('mcp-param-');
}

export function IntegrationHeaders({
    headers,
    onChange,
}: {
    headers: Record<string, ConfigValue>;
    onChange: (headers: Record<string, ConfigValue>) => void;
}) {
    // Authentication headers must reference protected storage, never plain text.
    return (
        <ConfigValues
            values={headers}
            onChange={onChange}
            labels="headers"
            validName={validHeaderName}
            initial={name =>
                credentialHeaders.has(name.toLowerCase())
                    ? { kind: 'secret', name: name.toLowerCase() }
                    : { kind: 'text', value: '' }
            }
        />
    );
}

function SecretField({
    integrationId,
    name,
    revision,
    canSave,
    onStored,
}: {
    integrationId: string;
    name: string;
    revision?: string | null;
    canSave?: boolean;
    onStored: () => void;
}) {
    const { t } = useTranslation();
    const [value, setValue] = useState('');
    const [busy, setBusy] = useState(false);
    const [status, setStatus] = useState<string | null>(null);
    const generation = useRef(0);
    useEffect(() => {
        setValue('');
        setStatus(null);
        setBusy(false);
        const ref = generation;
        ref.current++;
        return () => {
            ref.current++;
        };
    }, [integrationId, name, revision, canSave]);

    const save = async (remove: boolean) => {
        if (!canSave || !revision || busy) return;
        const current = generation.current;
        setBusy(true);
        setStatus(null);
        try {
            await invoke('set_integration_secret', {
                integrationId,
                expectedRevision: revision,
                name,
                value: remove ? null : value,
            });
            if (generation.current === current) {
                setValue('');
                setStatus(`settings.integrations.environment.${remove ? 'deleted' : 'stored'}`);
                onStored();
            }
        } catch (failure) {
            if (generation.current === current) setStatus(integrationProbeErrorKey(failure));
        } finally {
            if (generation.current === current) setBusy(false);
        }
    };

    return (
        <div className="space-y-2 rounded-(--radius-control) border border-(--border-default) bg-(--bg-panel)/70 p-2.5">
            <label className="block space-y-1 text-xs font-medium text-(--fg-secondary)">
                <span>{t('settings.integrations.environment.credential', { name })}</span>
                <input
                    type="password"
                    className={`${settingsInputClass} font-mono`}
                    autoComplete="new-password"
                    spellCheck={false}
                    value={value}
                    disabled={!canSave || busy}
                    onChange={event => setValue(event.target.value)}
                />
            </label>
            <div className="flex gap-2">
                <button
                    type="button"
                    className={settingsSubtleButtonClass}
                    disabled={!canSave || busy || !value}
                    onClick={() => void save(false)}
                >
                    {t('settings.integrations.environment.store')}
                </button>
                <button
                    type="button"
                    className={settingsDangerButtonClass + ' px-2.5 py-1'}
                    disabled={!canSave || busy}
                    onClick={() => void save(true)}
                >
                    {t('settings.integrations.environment.delete')}
                </button>
            </div>
            {status ? (
                <p role="status" className="text-xs text-(--fg-secondary)">
                    {t(status)}
                </p>
            ) : null}
        </div>
    );
}

export function IntegrationSecrets({
    entry,
    revision,
    canSave,
    onStored,
}: {
    entry: IntegrationDefinition;
    revision?: string | null;
    canSave?: boolean;
    onStored: () => void;
}) {
    const { t } = useTranslation();
    const connection = entry.connection;
    const values =
        connection.protocol === 'acp'
            ? connection.process.env
            : connection.transport.type === 'stdio'
                ? connection.transport.process.env
                : connection.transport.headers;
    const names = [...new Set(Object.values(values).flatMap(value => (value.kind === 'secret' ? [value.name] : [])))].filter(Boolean);
    if (!names.length) return null;

    return (
        <details className="group/sec rounded-(--radius-control) border border-(--border-subtle) bg-(--bg-editor)/45">
            <summary className="flex cursor-pointer list-none items-center justify-between gap-2 px-3 py-2 text-xs font-medium text-(--fg-secondary) hover:text-(--fg-primary) [&::-webkit-details-marker]:hidden">
                <span className="flex items-center gap-1.5">
                    <ChevronRight
                        className="h-3.5 w-3.5 text-(--fg-tertiary) transition-transform duration-150 group-open/sec:rotate-90"
                        aria-hidden="true"
                    />
                    {t('settings.integrations.environment.credentials')}
                </span>
                <span className="font-mono text-[11px] tabular-nums text-(--fg-tertiary)">{names.length}</span>
            </summary>
            <div className="space-y-3 border-t border-(--border-subtle) p-3">
                <p className="text-xs text-(--fg-tertiary)">{t('settings.integrations.environment.credentialsHelp')}</p>
                {!canSave ? <p className="text-xs text-(--fg-tertiary)">{t('settings.integrations.environment.saveFirst')}</p> : null}
                {names.map(name => (
                    <SecretField
                        key={name}
                        integrationId={entry.id}
                        name={name}
                        revision={revision}
                        canSave={canSave}
                        onStored={onStored}
                    />
                ))}
            </div>
        </details>
    );
}
