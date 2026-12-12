import { useTranslation } from 'react-i18next';
import { ChevronDown } from 'lucide-react';
import type { IntegrationConfig, WorkspaceIntegrationSettings } from '../../types/integrations';
import { useSymbolsIndexStatus } from '../../hooks/useSymbolsIndexStatus';
import {
    SettingsBadge,
    SettingsGroup,
    settingsSelectClass,
} from './SettingsPrimitives';

export function SymbolsIndexSettings({
    config,
    workspace,
    workspacePath,
    onChange,
    onWorkspaceChange,
}: {
    config: IntegrationConfig;
    workspace?: WorkspaceIntegrationSettings;
    workspacePath?: string | null;
    onChange: (config: IntegrationConfig) => void;
    onWorkspaceChange?: (workspace: WorkspaceIntegrationSettings) => void;
}) {
    const { t } = useTranslation();
    const { status, failed } = useSymbolsIndexStatus(workspacePath);
    const override = workspace?.symbols_index_enabled;
    const statusKey = failed
        ? 'unavailable'
        : status?.health.status === 'stopping'
            ? 'stopping'
            : status
                ? status.enabled
                    ? 'enabled'
                    : 'disabled'
                : 'checking';

    const badgeTone =
        statusKey === 'enabled'
            ? 'success'
            : statusKey === 'unavailable'
                ? 'danger'
                : statusKey === 'stopping'
                    ? 'warning'
                    : 'neutral';

    return (
        <SettingsGroup
            title={t('settings.integrations.index.title')}
            action={
                workspacePath ? (
                    <SettingsBadge tone={badgeTone}>
                        <span role="status">
                            {t('settings.integrations.index.currentStatus', {
                                status: t(`settings.integrations.index.${statusKey}`),
                            })}
                        </span>
                    </SettingsBadge>
                ) : null
            }
        >
            <div className="space-y-3 p-4">
                <p className="text-xs leading-relaxed text-(--fg-secondary)">
                    {t('settings.integrations.index.help')}
                </p>

                <label className="flex items-center gap-2 text-[13px] text-(--fg-primary) cursor-pointer [&_input[type=checkbox]]:h-3.5 [&_input[type=checkbox]]:w-3.5 [&_input[type=checkbox]]:cursor-pointer [&_input[type=checkbox]]:accent-(--accent-ai)">
                    <input
                        type="checkbox"
                        checked={config.symbols_index_enabled ?? true}
                        onChange={event => onChange({ ...config, symbols_index_enabled: event.target.checked })}
                    />
                    {t('settings.integrations.index.globalDefault')}
                </label>

                {workspacePath && onWorkspaceChange ? (
                    <div className="flex flex-wrap items-center justify-between gap-3 border-t border-(--border-subtle) pt-3">
                        <label className="flex w-full items-center justify-between gap-3 text-xs font-medium text-(--fg-secondary)">
                            <span>{t('settings.integrations.index.workspaceOverride')}</span>
                            <div className="relative">
                                <select
                                    className={`${settingsSelectClass} min-w-[140px]`}
                                    value={override == null ? 'inherit' : override ? 'enabled' : 'disabled'}
                                    onChange={event =>
                                        onWorkspaceChange({
                                            disabled_ids: [],
                                            ...workspace,
                                            symbols_index_enabled:
                                                event.target.value === 'inherit' ? null : event.target.value === 'enabled',
                                        })
                                    }
                                >
                                    {(['inherit', 'enabled', 'disabled'] as const).map(value => (
                                        <option key={value} value={value}>
                                            {t(`settings.integrations.index.${value}`)}
                                        </option>
                                    ))}
                                </select>
                                <ChevronDown
                                    className="pointer-events-none absolute right-2.5 top-1/2 h-3.5 w-3.5 -translate-y-1/2 text-(--fg-tertiary)"
                                    aria-hidden="true"
                                />
                            </div>
                        </label>
                    </div>
                ) : null}

                <p className="text-xs text-(--fg-tertiary)">{t('settings.integrations.index.saveHelp')}</p>
            </div>
        </SettingsGroup>
    );
}
