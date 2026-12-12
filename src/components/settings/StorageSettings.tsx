import React, { useId } from 'react';
import { useTranslation } from 'react-i18next';
import { Check, HardDrive, Info, Server } from 'lucide-react';
import { SettingsToggle } from './SettingsToggle';
import {
    SettingsGroup,
    SettingsRow,
    SettingsSectionHeader,
} from './SettingsPrimitives';
import type { SettingsState } from './types';

interface StorageSettingsProps {
    settings: SettingsState['storage'];
    onChange: (updates: Partial<SettingsState['storage']>) => void;
}

export const StorageSettings: React.FC<StorageSettingsProps> = ({ settings, onChange }) => {
    const { t } = useTranslation();
    const cacheSizeInputId = useId();
    const syncLabelId = useId();
    const cacheLabelId = useId();

    const modeOptions = [
        {
            id: 'local' as const,
            title: t('settings.storage.local'),
            subtitle: t('settings.storage.localSubtitle'),
            icon: HardDrive,
            bullets: [
                t('settings.storage.localBullet1'),
                t('settings.storage.localBullet2'),
                t('settings.storage.localBullet3'),
            ],
        },
        {
            id: 'server' as const,
            title: t('settings.storage.server'),
            subtitle: t('settings.storage.serverSubtitle'),
            icon: Server,
            bullets: [
                t('settings.storage.serverBullet1'),
                t('settings.storage.serverBullet2'),
                t('settings.storage.serverBullet3'),
            ],
        },
    ];

    return (
        <div className="space-y-6">
            <SettingsSectionHeader
                title={t('settings.storage.title')}
                description={t('settings.storage.description')}
            />

            {/* Mode Selection */}
            <SettingsGroup title={t('settings.storage.modeGroup')}>
                <div className="grid grid-cols-1 gap-3 p-4 sm:grid-cols-2">
                    {modeOptions.map((option) => {
                        const isSelected = settings.mode === option.id;
                        const Icon = option.icon;
                        return (
                            <button
                                key={option.id}
                                type="button"
                                onClick={() => onChange({ mode: option.id })}
                                aria-pressed={isSelected}
                                className={`flex flex-col rounded-(--radius-popover) border p-3.5 text-left transition-all duration-150 focus:outline-none focus-visible:ring-2 focus-visible:ring-(--border-focus) cursor-pointer ${
                                    isSelected
                                        ? 'border-(--accent-ai) bg-[color-mix(in_srgb,var(--accent-ai)_10%,var(--bg-surface))] ring-1 ring-(--accent-ai)/30'
                                        : 'border-(--border-default) bg-(--bg-surface)/50 hover:border-(--fg-tertiary)/60 hover:bg-(--bg-surface)'
                                }`}
                            >
                                <div className="flex items-start justify-between gap-2">
                                    <div className="flex items-center gap-2.5">
                                        <span
                                            className={`flex h-7 w-7 shrink-0 items-center justify-center rounded-(--radius-control) ${
                                                isSelected
                                                    ? 'bg-[color-mix(in_srgb,var(--accent-ai)_20%,transparent)] text-(--accent-ai)'
                                                    : 'bg-(--bg-panel) text-(--fg-secondary)'
                                            }`}
                                        >
                                            <Icon className="h-4 w-4" aria-hidden="true" />
                                        </span>
                                        <div>
                                            <div className="text-[13px] font-semibold text-(--fg-primary)">{option.title}</div>
                                            <div className="text-[11px] text-(--fg-tertiary)">{option.subtitle}</div>
                                        </div>
                                    </div>
                                    {isSelected && (
                                        <span className="flex h-4 w-4 shrink-0 items-center justify-center rounded-full bg-(--accent-ai) text-(--fg-on-accent)">
                                            <Check className="h-2.5 w-2.5" strokeWidth={3} aria-hidden="true" />
                                        </span>
                                    )}
                                </div>

                                <ul className="mt-3 space-y-1 border-t border-(--border-subtle) pt-2.5 text-xs text-(--fg-secondary)">
                                    {option.bullets.map((bullet, idx) => (
                                        <li key={idx} className="flex items-start gap-2">
                                            <Check className="mt-0.5 h-3 w-3 shrink-0 text-(--accent-ai)" aria-hidden="true" />
                                            <span>{bullet}</span>
                                        </li>
                                    ))}
                                </ul>
                            </button>
                        );
                    })}
                </div>

                <div className="flex items-start gap-2.5 bg-(--bg-editor)/45 px-4 py-2.5 text-xs text-(--fg-tertiary)">
                    <Info className="mt-0.5 h-3.5 w-3.5 shrink-0 text-(--fg-tertiary)" aria-hidden="true" />
                    <p className="leading-relaxed">
                        {settings.mode === 'local'
                            ? t('settings.storage.localInfo')
                            : t('settings.storage.serverInfo')}
                    </p>
                </div>
            </SettingsGroup>

            {/* Sync & Cache */}
            <SettingsGroup title={t('settings.storage.cacheAndSyncGroup')}>
                {settings.mode === 'local' && (
                    <SettingsRow
                        labelId={syncLabelId}
                        label={t('settings.storage.syncMetadata')}
                        description={t('settings.storage.syncMetadataDescription')}
                        control={
                            <SettingsToggle
                                checked={settings.syncMetadata}
                                ariaLabelledBy={syncLabelId}
                                onChange={(checked) => onChange({ syncMetadata: checked })}
                            />
                        }
                    />
                )}

                <div>
                    <SettingsRow
                        labelId={cacheLabelId}
                        label={t('settings.storage.enableCache')}
                        description={t('settings.storage.cacheDescription')}
                        control={
                            <SettingsToggle
                                checked={settings.cache.enabled}
                                ariaLabelledBy={cacheLabelId}
                                onChange={(checked) => onChange({ cache: { ...settings.cache, enabled: checked } })}
                            />
                        }
                    />

                    {settings.cache.enabled && (
                        <div className="space-y-2 border-t border-(--border-subtle) bg-(--bg-editor)/45 px-4 py-3">
                            <div className="flex items-center justify-between gap-3">
                                <label htmlFor={cacheSizeInputId} className="text-xs font-medium text-(--fg-secondary)">
                                    {t('settings.storage.maxCacheSize', { size: settings.cache.maxSizeMb })}
                                </label>
                                <span className="font-mono text-xs tabular-nums text-(--fg-primary)">
                                    {settings.cache.maxSizeMb} MB
                                </span>
                            </div>
                            <input
                                id={cacheSizeInputId}
                                type="range"
                                min="10"
                                max="500"
                                step="10"
                                value={settings.cache.maxSizeMb}
                                onChange={(e) => onChange({ cache: { ...settings.cache, maxSizeMb: parseInt(e.target.value, 10) } })}
                                className="h-1.5 w-full cursor-pointer appearance-none rounded-full bg-(--bg-surface) accent-(--accent-ai)"
                            />
                            <div className="flex justify-between font-mono text-[10px] tabular-nums text-(--fg-tertiary)">
                                <span>10 MB</span>
                                <span>500 MB</span>
                            </div>
                        </div>
                    )}
                </div>
            </SettingsGroup>
        </div>
    );
};
