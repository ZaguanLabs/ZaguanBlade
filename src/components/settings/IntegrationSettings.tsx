import { useId, useState } from 'react';
import { useTranslation } from 'react-i18next';
import { ChevronDown, ChevronRight, Plus, Trash2 } from 'lucide-react';
import type { IntegrationConfig, IntegrationDefinition, IntegrationProcess, WorkspaceIntegrationSettings } from '../../types/integrations';
import { newIntegrationProcess, removeIntegration, replaceIntegration } from '../../utils/integrationSettings';
import { IntegrationConnectionTest, type ConnectionTestContext } from './IntegrationConnectionTest';
import { SymbolsIndexSettings } from './SymbolsIndexSettings';
import { McpConnection, type LiveConnectionContext } from './McpConnection';
import { useMcpConnections } from '../../hooks/useMcpConnections';
import { IntegrationEnvironment, IntegrationHeaders, IntegrationSecrets } from './IntegrationEnvironment';
import { McpOAuth } from './McpOAuth';
import {
    SettingsAlert,
    SettingsBadge,
    SettingsGroup,
    SettingsSectionHeader,
    settingsDangerButtonClass,
    settingsInputClass,
    settingsSelectClass,
    settingsSubtleButtonClass,
} from './SettingsPrimitives';

const checkboxLabelClass =
    'inline-flex items-center gap-2 text-[13px] text-(--fg-primary) cursor-pointer select-none [&_input[type=checkbox]]:h-3.5 [&_input[type=checkbox]]:w-3.5 [&_input[type=checkbox]]:cursor-pointer [&_input[type=checkbox]]:accent-(--accent-ai)';

function statusTone(phase: string | undefined): 'success' | 'accent' | 'danger' | 'neutral' {
    if (phase === 'connected') return 'success';
    if (phase === 'connecting' || phase === 'refreshing' || phase === 'stopping') return 'accent';
    if (phase === 'failed' || phase === 'statusUnavailable') return 'danger';
    return 'neutral';
}

function ProcessFields({ process, onChange }: { process: IntegrationProcess; onChange: (process: IntegrationProcess) => void }) {
    const { t } = useTranslation();
    const id = useId();
    return (
        <div className="space-y-3">
            <div className="grid gap-3 sm:grid-cols-2">
                <label className="block space-y-1 text-xs font-medium text-(--fg-secondary)">
                    <span>{t('settings.integrations.command')}</span>
                    <input
                        className={`${settingsInputClass} font-mono`}
                        value={process.command}
                        spellCheck={false}
                        onChange={event => onChange({ ...process, command: event.target.value })}
                    />
                </label>
                <label className="block space-y-1 text-xs font-medium text-(--fg-secondary)">
                    <span>{t('settings.integrations.directory')}</span>
                    <input
                        className={`${settingsInputClass} font-mono`}
                        value={process.cwd ?? ''}
                        spellCheck={false}
                        placeholder={t('settings.integrations.workspaceDirectory')}
                        onChange={event => onChange({ ...process, cwd: event.target.value || null })}
                    />
                </label>
            </div>

            <div className="space-y-1.5">
                <div className="flex items-center justify-between gap-2">
                    <div>
                        <p id={`${id}-args`} className="text-xs font-medium text-(--fg-secondary)">
                            {t('settings.integrations.arguments')}
                        </p>
                        <p className="text-[11px] text-(--fg-tertiary)">{t('settings.integrations.argumentsHelp')}</p>
                    </div>
                    <button
                        type="button"
                        className={settingsSubtleButtonClass}
                        onClick={() => onChange({ ...process, args: [...process.args, ''] })}
                    >
                        <Plus className="h-3.5 w-3.5" aria-hidden="true" />
                        {t('settings.integrations.addArgument')}
                    </button>
                </div>
                {process.args.length > 0 && (
                    <div className="space-y-1.5 pt-1" role="group" aria-labelledby={`${id}-args`}>
                        {process.args.map((argument, index) => (
                            <div key={index} className="flex items-center gap-1.5">
                                <input
                                    className={`${settingsInputClass} font-mono`}
                                    value={argument}
                                    spellCheck={false}
                                    aria-label={t('settings.integrations.argumentNumber', { number: index + 1 })}
                                    onChange={event =>
                                        onChange({
                                            ...process,
                                            args: process.args.map((value, i) => (i === index ? event.target.value : value)),
                                        })
                                    }
                                />
                                <button
                                    type="button"
                                    className="inline-flex h-[30px] w-[30px] shrink-0 items-center justify-center rounded-(--radius-control) border border-(--border-default) text-(--fg-tertiary) transition-colors hover:border-(--state-danger)/40 hover:bg-(--state-danger)/10 hover:text-(--state-danger) cursor-pointer"
                                    aria-label={t('settings.integrations.removeArgument', { number: index + 1 })}
                                    onClick={() => onChange({ ...process, args: process.args.filter((_, i) => i !== index) })}
                                >
                                    <Trash2 className="h-3.5 w-3.5" aria-hidden="true" />
                                </button>
                            </div>
                        ))}
                    </div>
                )}
            </div>

            <IntegrationEnvironment env={process.env} onChange={env => onChange({ ...process, env })} />
        </div>
    );
}

function DefinitionFields({
    entry,
    onChange,
    onRemove,
    config,
    testContext,
    live,
}: {
    entry: IntegrationDefinition;
    onChange: (entry: IntegrationDefinition) => void;
    onRemove: () => void;
    config: IntegrationConfig;
    testContext: ConnectionTestContext;
    live: LiveConnectionContext;
}) {
    const { t } = useTranslation();
    const connection = entry.connection;
    const [credentialVersion, setCredentialVersion] = useState(0);
    const liveKey = live.phase === 'ready'
        ? (live.status?.phase ?? 'disconnected')
        : live.phase === 'failed'
            ? 'statusUnavailable'
            : 'checking';

    return (
        <section className="overflow-hidden rounded-(--radius-dialog) border border-(--border-default) bg-[color-mix(in_srgb,var(--bg-panel)_68%,var(--bg-editor))]">
            <details className="group" open>
                <summary className="flex cursor-pointer list-none items-center gap-3 px-4 py-3 transition-colors hover:bg-(--bg-surface)/40 [&::-webkit-details-marker]:hidden">
                    <ChevronRight
                        className="h-4 w-4 shrink-0 text-(--fg-tertiary) transition-transform duration-150 group-open:rotate-90"
                        aria-hidden="true"
                    />
                    <span className="min-w-0 flex-1 truncate text-[13px] font-semibold text-(--fg-primary)">
                        {entry.name || t(`settings.integrations.${connection.protocol === 'mcp' ? 'newServer' : 'newAgent'}`)}
                    </span>
                    <SettingsBadge tone={connection.protocol === 'mcp' ? statusTone(liveKey) : 'neutral'}>
                        {connection.protocol === 'mcp'
                            ? t(`settings.integrations.connection.${liveKey}`)
                            : t('settings.integrations.notConnected')}
                    </SettingsBadge>
                </summary>

                <div className="space-y-4 border-t border-(--border-subtle) px-4 py-4">
                    {/* Top control strip: Enabled + Remove */}
                    <div className="flex items-center justify-between gap-3">
                        <label className={checkboxLabelClass}>
                            <input
                                type="checkbox"
                                checked={entry.enabled}
                                onChange={event => onChange({ ...entry, enabled: event.target.checked })}
                            />
                            {t('settings.integrations.enabled')}
                        </label>
                        <button
                            type="button"
                            className={settingsDangerButtonClass + ' px-2.5 py-1'}
                            onClick={onRemove}
                            aria-label={t('settings.integrations.removeDefinition', { name: entry.name })}
                        >
                            <Trash2 className="h-3.5 w-3.5" aria-hidden="true" />
                            {t('settings.integrations.remove')}
                        </button>
                    </div>

                    {/* Name & Transport */}
                    <div className={connection.protocol === 'mcp' ? 'grid gap-3 sm:grid-cols-2' : ''}>
                        <label className="block space-y-1 text-xs font-medium text-(--fg-secondary)">
                            <span>{t('settings.integrations.name')}</span>
                            <input
                                className={settingsInputClass}
                                value={entry.name}
                                maxLength={128}
                                onChange={event => onChange({ ...entry, name: event.target.value })}
                            />
                        </label>

                        {connection.protocol === 'mcp' && (
                            <label className="block space-y-1 text-xs font-medium text-(--fg-secondary)">
                                <span>{t('settings.integrations.transport')}</span>
                                <div className="relative">
                                    <select
                                        className={`${settingsSelectClass} w-full`}
                                        value={connection.transport.type}
                                        onChange={event =>
                                            onChange({
                                                ...entry,
                                                connection: {
                                                    protocol: 'mcp',
                                                    transport:
                                                        event.target.value === 'stdio'
                                                            ? { type: 'stdio', process: newIntegrationProcess() }
                                                            : { type: 'streamable_http', url: '', headers: {} },
                                                },
                                            })
                                        }
                                    >
                                        <option value="stdio">{t('settings.integrations.stdio')}</option>
                                        <option value="streamable_http">{t('settings.integrations.http')}</option>
                                    </select>
                                    <ChevronDown
                                        className="pointer-events-none absolute right-2.5 top-1/2 h-3.5 w-3.5 -translate-y-1/2 text-(--fg-tertiary)"
                                        aria-hidden="true"
                                    />
                                </div>
                            </label>
                        )}
                    </div>

                    {/* Protocol-specific fields */}
                    {connection.protocol === 'mcp' ? (
                        connection.transport.type === 'stdio' ? (
                            <ProcessFields
                                process={connection.transport.process}
                                onChange={process =>
                                    onChange({ ...entry, connection: { protocol: 'mcp', transport: { type: 'stdio', process } } })
                                }
                            />
                        ) : (
                            <div className="space-y-3">
                                <label className="block space-y-1 text-xs font-medium text-(--fg-secondary)">
                                    <span>{t('settings.integrations.url')}</span>
                                    <input
                                        className={`${settingsInputClass} font-mono`}
                                        type="url"
                                        value={connection.transport.url}
                                        spellCheck={false}
                                        placeholder="https://example.com/mcp"
                                        onChange={event => {
                                            if (connection.transport.type === 'streamable_http') {
                                                onChange({
                                                    ...entry,
                                                    connection: {
                                                        protocol: 'mcp',
                                                        transport: { ...connection.transport, url: event.target.value },
                                                    },
                                                });
                                            }
                                        }}
                                    />
                                </label>
                                <IntegrationHeaders
                                    headers={connection.transport.headers}
                                    onChange={headers => {
                                        if (connection.transport.type === 'streamable_http') {
                                            onChange({
                                                ...entry,
                                                connection: {
                                                    protocol: 'mcp',
                                                    transport: { ...connection.transport, headers },
                                                },
                                            });
                                        }
                                    }}
                                />
                                <McpOAuth
                                    entry={entry}
                                    oauth={connection.transport.oauth}
                                    revision={testContext.revision}
                                    canSave={testContext.canTest}
                                    onChange={oauth => {
                                        if (connection.transport.type !== 'streamable_http') return;
                                        const { oauth: _previous, ...transport } = connection.transport;
                                        onChange({
                                            ...entry,
                                            connection: {
                                                protocol: 'mcp',
                                                transport: oauth ? { ...transport, oauth } : transport,
                                            },
                                        });
                                    }}
                                />
                            </div>
                        )
                    ) : (
                        <>
                            <ProcessFields
                                process={connection.process}
                                onChange={process => onChange({ ...entry, connection: { ...connection, process } })}
                            />
                            {config.entries.some(candidate => candidate.connection.protocol === 'mcp') ? (
                                <fieldset className="space-y-2 rounded-(--radius-control) border border-(--border-subtle) bg-(--bg-editor)/45 p-3">
                                    <legend className="px-1 text-xs font-medium text-(--fg-secondary)">
                                        {t('settings.integrations.forwardedServers')}
                                    </legend>
                                    <div className="space-y-1.5">
                                        {config.entries
                                            .filter(candidate => candidate.connection.protocol === 'mcp')
                                            .map(server => (
                                                <label
                                                    key={server.id}
                                                    className="flex items-center gap-2 text-xs text-(--fg-primary) cursor-pointer [&_input[type=checkbox]]:h-3.5 [&_input[type=checkbox]]:w-3.5 [&_input[type=checkbox]]:accent-(--accent-ai)"
                                                >
                                                    <input
                                                        type="checkbox"
                                                        checked={connection.mcp_servers.includes(server.id)}
                                                        onChange={event =>
                                                            onChange({
                                                                ...entry,
                                                                connection: {
                                                                    ...connection,
                                                                    mcp_servers: event.target.checked
                                                                        ? [...connection.mcp_servers, server.id]
                                                                        : connection.mcp_servers.filter(id => id !== server.id),
                                                                },
                                                            })
                                                        }
                                                    />
                                                    {server.name}
                                                </label>
                                            ))}
                                    </div>
                                </fieldset>
                            ) : null}
                        </>
                    )}

                    <IntegrationSecrets
                        entry={entry}
                        revision={testContext.revision}
                        canSave={testContext.canTest}
                        onStored={() => setCredentialVersion(version => version + 1)}
                    />
                    <IntegrationConnectionTest key={credentialVersion} entry={entry} {...testContext} />
                    {connection.protocol === 'mcp' ? (
                        <McpConnection key={`live-${credentialVersion}`} entry={entry} {...testContext} live={live} />
                    ) : null}
                </div>
            </details>
        </section>
    );
}

export function IntegrationSettings({
    config,
    onChange,
    workspace,
    onWorkspaceChange,
    ...testContext
}: ConnectionTestContext & {
    config: IntegrationConfig;
    onChange: (config: IntegrationConfig) => void;
    workspace?: WorkspaceIntegrationSettings;
    onWorkspaceChange?: (workspace: WorkspaceIntegrationSettings) => void;
}) {
    const { t } = useTranslation();
    const live = useMcpConnections(testContext.workspacePath);
    const add = (protocol: 'mcp' | 'acp') => {
        const entry: IntegrationDefinition = {
            id: crypto.randomUUID(),
            name: t(`settings.integrations.${protocol === 'mcp' ? 'newServer' : 'newAgent'}`),
            enabled: false,
            connection:
                protocol === 'mcp'
                    ? { protocol: 'mcp', transport: { type: 'stdio', process: newIntegrationProcess() } }
                    : { protocol: 'acp', process: newIntegrationProcess(), mcp_servers: [] },
        };
        onChange({ ...config, entries: [...config.entries, entry] });
    };

    return (
        <div className="space-y-6">
            <SettingsSectionHeader
                title={t('settings.integrations.title')}
                description={t('settings.integrations.description')}
            />

            <p className="text-xs leading-relaxed text-(--fg-tertiary)">
                {t('settings.integrations.scope')} {t('settings.integrations.rollout.help')}
            </p>

            {(['mcp', 'acp'] as const).map(protocol => {
                const entries = config.entries.filter(entry => entry.connection.protocol === protocol);
                const enabled = config[`${protocol}_enabled`] !== false;
                return (
                    <div key={protocol} className="space-y-3">
                        <SettingsGroup
                            title={t(`settings.integrations.${protocol === 'mcp' ? 'servers' : 'agents'}`)}
                            action={
                                <button
                                    type="button"
                                    className={settingsSubtleButtonClass}
                                    onClick={() => add(protocol)}
                                >
                                    <Plus className="h-3.5 w-3.5" aria-hidden="true" />
                                    {t(`settings.integrations.${protocol === 'mcp' ? 'addServer' : 'addAgent'}`)}
                                </button>
                            }
                        >
                            <div className="flex items-center justify-between gap-3 px-4 py-3">
                                <label className={checkboxLabelClass}>
                                    <input
                                        type="checkbox"
                                        checked={enabled}
                                        onChange={event => onChange({ ...config, [`${protocol}_enabled`]: event.target.checked })}
                                    />
                                    {t(`settings.integrations.rollout.${protocol}`)}
                                </label>
                                <span className="font-mono text-[11px] tabular-nums text-(--fg-tertiary)">
                                    {entries.length}
                                </span>
                            </div>

                            {!enabled && (
                                <div className="px-4 py-3">
                                    <SettingsAlert tone="warning">
                                        {t(`settings.integrations.rollout.${protocol}Disabled`)}
                                    </SettingsAlert>
                                </div>
                            )}

                            {entries.length === 0 && (
                                <p className="px-4 py-3 text-xs text-(--fg-tertiary)">
                                    {t(`settings.integrations.${protocol === 'mcp' ? 'noServers' : 'noAgents'}`)}
                                </p>
                            )}
                        </SettingsGroup>

                        {entries.map(entry => (
                            <DefinitionFields
                                key={entry.id}
                                entry={entry}
                                config={config}
                                testContext={!enabled ? { ...testContext, canTest: false, saveFirst: undefined } : testContext}
                                live={{
                                    status: live.statuses.find(status => status.integration_id === entry.id),
                                    phase: live.phase,
                                    update: live.update,
                                    remembered: live.remembered.includes(entry.id),
                                    setRemembered: value => live.setRemembered(entry.id, value),
                                }}
                                onChange={updated => onChange(replaceIntegration(config, updated))}
                                onRemove={() => onChange(removeIntegration(config, entry.id))}
                            />
                        ))}
                    </div>
                );
            })}

            <SymbolsIndexSettings
                config={config}
                workspace={workspace}
                workspacePath={testContext.workspacePath}
                onChange={onChange}
                onWorkspaceChange={onWorkspaceChange}
            />
        </div>
    );
}
