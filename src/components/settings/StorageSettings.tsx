import React, { useId } from 'react';
import { useTranslation } from 'react-i18next';
import { ChevronRight, HardDrive, Info, Server } from 'lucide-react';
import { SettingsToggle } from './SettingsToggle';
import type { SettingsState } from './types';

interface StorageSettingsProps {
    settings: SettingsState['storage'];
    onChange: (updates: Partial<SettingsState['storage']>) => void;
}

export const StorageSettings: React.FC<StorageSettingsProps> = ({ settings, onChange }) => {
    const { t } = useTranslation();
    const cacheSizeInputId = useId();

    return (
        <div className="space-y-6">
            <div>
                <h3 className="text-base font-semibold text-(--fg-primary) mb-1">{t('settings.storage.title')}</h3>
                <p className="text-sm text-(--fg-tertiary) mb-4">
                    {t('settings.storage.description')}
                </p>

                <div className="grid grid-cols-2 gap-4">
                    {/* Local Storage Option */}
                    <button
                        type="button"
                        onClick={() => onChange({ mode: 'local' })}
                        aria-pressed={settings.mode === 'local'}
                        className={`relative rounded-[calc(var(--panel-radius)+2px)] p-4 border text-left transition-all ${settings.mode === 'local'
                            ? 'border-(--border-focus) bg-[color-mix(in_srgb,var(--bg-active)_78%,transparent)] shadow-(--shadow-sm)'
                            : 'border-(--border-default) hover:border-(--border-focus) bg-[color-mix(in_srgb,var(--bg-panel)_86%,var(--bg-editor))]'
                            }`}
                    >
                        <div className="flex items-center gap-3 mb-3">
                            <div className={`rounded-[calc(var(--panel-radius)*0.55)] p-2 ${settings.mode === 'local' ? 'bg-[color-mix(in_srgb,var(--accent-ai)_22%,transparent)]' : 'bg-(--bg-surface)'}`}>
                                <HardDrive className={`w-5 h-5 ${settings.mode === 'local' ? 'text-(--accent-ai)' : 'text-(--fg-secondary)'}`} aria-hidden="true" />
                            </div>
                            <div>
                                <div className="font-medium text-(--fg-primary)">{t('settings.storage.local')}</div>
                                <div className="text-xs text-(--fg-tertiary)">{t('settings.storage.localSubtitle')}</div>
                            </div>
                        </div>
                        <ul className="text-xs text-(--fg-secondary) space-y-1">
                            <li className="flex items-center gap-1.5">
                                <ChevronRight className="w-3 h-3 text-(--accent-ai)" aria-hidden="true" />
                                {t('settings.storage.localBullet1')}
                            </li>
                            <li className="flex items-center gap-1.5">
                                <ChevronRight className="w-3 h-3 text-(--accent-ai)" aria-hidden="true" />
                                {t('settings.storage.localBullet2')}
                            </li>
                            <li className="flex items-center gap-1.5">
                                <ChevronRight className="w-3 h-3 text-(--accent-ai)" aria-hidden="true" />
                                {t('settings.storage.localBullet3')}
                            </li>
                        </ul>
                        {settings.mode === 'local' && (
                            <div className="absolute top-2 right-2 w-2 h-2 rounded-full bg-(--accent-ai)" aria-hidden="true" />
                        )}
                    </button>

                    {/* Server Storage Option */}
                    <button
                        type="button"
                        onClick={() => onChange({ mode: 'server' })}
                        aria-pressed={settings.mode === 'server'}
                        className={`relative rounded-[calc(var(--panel-radius)+2px)] p-4 border text-left transition-all ${settings.mode === 'server'
                            ? 'border-(--border-focus) bg-[color-mix(in_srgb,var(--bg-active)_78%,transparent)] shadow-(--shadow-sm)'
                            : 'border-(--border-default) hover:border-(--border-focus) bg-[color-mix(in_srgb,var(--bg-panel)_86%,var(--bg-editor))]'
                            }`}
                    >
                        <div className="flex items-center gap-3 mb-3">
                            <div className={`rounded-[calc(var(--panel-radius)*0.55)] p-2 ${settings.mode === 'server' ? 'bg-[color-mix(in_srgb,var(--accent-ai)_22%,transparent)]' : 'bg-(--bg-surface)'}`}>
                                <Server className={`w-5 h-5 ${settings.mode === 'server' ? 'text-(--accent-ai)' : 'text-(--fg-secondary)'}`} aria-hidden="true" />
                            </div>
                            <div>
                                <div className="font-medium text-(--fg-primary)">{t('settings.storage.server')}</div>
                                <div className="text-xs text-(--fg-tertiary)">{t('settings.storage.serverSubtitle')}</div>
                            </div>
                        </div>
                        <ul className="text-xs text-(--fg-secondary) space-y-1">
                            <li className="flex items-center gap-1.5">
                                <ChevronRight className="w-3 h-3 text-(--accent-ai)" aria-hidden="true" />
                                {t('settings.storage.serverBullet1')}
                            </li>
                            <li className="flex items-center gap-1.5">
                                <ChevronRight className="w-3 h-3 text-(--accent-ai)" aria-hidden="true" />
                                {t('settings.storage.serverBullet2')}
                            </li>
                            <li className="flex items-center gap-1.5">
                                <ChevronRight className="w-3 h-3 text-(--accent-ai)" aria-hidden="true" />
                                {t('settings.storage.serverBullet3')}
                            </li>
                        </ul>
                        {settings.mode === 'server' && (
                            <div className="absolute top-2 right-2 w-2 h-2 rounded-full bg-(--accent-ai)" aria-hidden="true" />
                        )}
                    </button>
                </div>

                {/* Info box */}
                <div className="mt-4 p-3 bg-(--bg-surface) border border-(--border-default) rounded-[calc(var(--panel-radius)*0.75)] flex gap-3">
                    <Info className="w-4 h-4 text-(--fg-tertiary) shrink-0 mt-0.5" aria-hidden="true" />
                    <p className="text-xs text-(--fg-tertiary)">
                        {settings.mode === 'local'
                            ? t('settings.storage.localInfo')
                            : t('settings.storage.serverInfo')}
                    </p>
                </div>
            </div>

            {/* Sync Metadata Toggle (only for local mode) */}
            {settings.mode === 'local' && (
                <div className="flex items-center justify-between py-3 border-t border-(--border-subtle)">
                    <div>
                        <div className="text-sm font-medium text-(--fg-primary)">{t('settings.storage.syncMetadata')}</div>
                        <div className="text-xs text-(--fg-tertiary)">
                            {t('settings.storage.syncMetadataDescription')}
                        </div>
                    </div>
                    <SettingsToggle
                        checked={settings.syncMetadata}
                        onChange={(checked) => onChange({ syncMetadata: checked })}
                    />
                </div>
            )}

            {/* Cache Settings */}
            <div className="border-t border-(--border-subtle) pt-4">
                <div className="flex items-center justify-between mb-3">
                    <div>
                        <div className="text-sm font-medium text-(--fg-primary)">{t('settings.storage.enableCache')}</div>
                        <div className="text-xs text-(--fg-tertiary)">
                            {t('settings.storage.cacheDescription')}
                        </div>
                    </div>
                    <SettingsToggle
                        checked={settings.cache.enabled}
                        onChange={(checked) => onChange({ cache: { ...settings.cache, enabled: checked } })}
                    />
                </div>

                {settings.cache.enabled && (
                    <div className="mt-3">
                        <label htmlFor={cacheSizeInputId} className="text-xs text-(--fg-secondary) mb-1 block">
                            {t('settings.storage.maxCacheSize', { size: settings.cache.maxSizeMb })}
                        </label>
                        <input
                            id={cacheSizeInputId}
                            type="range"
                            min="10"
                            max="500"
                            step="10"
                            value={settings.cache.maxSizeMb}
                            onChange={(e) => onChange({ cache: { ...settings.cache, maxSizeMb: parseInt(e.target.value) } })}
                            className="w-full h-1.5 bg-(--bg-app) rounded-full appearance-none cursor-pointer accent-(--accent-ai)"
                        />
                        <div className="flex justify-between text-[10px] text-(--fg-tertiary) mt-1">
                            <span>10 MB</span>
                            <span>500 MB</span>
                        </div>
                    </div>
                )}
            </div>
        </div>
    );
};
