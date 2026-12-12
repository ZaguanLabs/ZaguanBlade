import React, { useId } from 'react';
import { useTranslation } from 'react-i18next';
import { Cloud, HardDrive } from 'lucide-react';
import { SettingsToggle } from './SettingsToggle';
import type { SettingsState } from './types';

interface ContextSettingsProps {
    settings: SettingsState['context'];
    onChange: (updates: Partial<SettingsState['context']>) => void;
    allowGitIgnoredFiles: boolean;
    onAllowGitIgnoredFilesChange: (value: boolean) => void;
    warmupContextPrefetch: boolean;
    onWarmupContextPrefetchChange: (value: boolean) => void;
}

export const ContextSettings: React.FC<ContextSettingsProps> = ({
    settings,
    onChange,
    allowGitIgnoredFiles,
    onAllowGitIgnoredFilesChange,
    warmupContextPrefetch,
    onWarmupContextPrefetchChange,
}) => {
    const { t } = useTranslation();
    const maxTokensInputId = useId();
    const compressionModelLabelId = useId();

    return (
        <div className="space-y-6">
            <div>
                <h3 className="text-base font-semibold text-(--fg-primary) mb-1">{t('settings.context.title')}</h3>
                <p className="text-sm text-(--fg-tertiary) mb-4">
                    {t('settings.context.description')}
                </p>
            </div>

            {/* Max Tokens */}
            <div>
                <label htmlFor={maxTokensInputId} className="text-sm font-medium text-(--fg-primary) mb-2 block">
                    {t('settings.context.maxContextTokens', { count: settings.maxTokens })}
                </label>
                <input
                    id={maxTokensInputId}
                    type="range"
                    min="2000"
                    max="32000"
                    step="1000"
                    value={settings.maxTokens}
                    onChange={(e) => onChange({ maxTokens: parseInt(e.target.value) })}
                    className="w-full h-1.5 bg-(--bg-app) rounded-full appearance-none cursor-pointer accent-(--accent-ai)"
                />
                <div className="flex justify-between text-[10px] text-(--fg-tertiary) mt-1">
                    <span>2K</span>
                    <span>32K</span>
                </div>
                <p className="text-xs text-(--fg-tertiary) mt-2">
                    {t('settings.context.tokenHelp')}
                </p>
            </div>

            {/* Compression */}
            <div className="border-t border-(--border-subtle) pt-4">
                <div className="flex items-center justify-between mb-3">
                    <div>
                        <div className="text-sm font-medium text-(--fg-primary)">{t('settings.context.enableCompression')}</div>
                        <div className="text-xs text-(--fg-tertiary)">
                            {t('settings.context.compressionDescription')}
                        </div>
                    </div>
                    <SettingsToggle
                        checked={settings.compression.enabled}
                        onChange={(checked) => onChange({ compression: { ...settings.compression, enabled: checked } })}
                    />
                </div>

                {settings.compression.enabled && (
                    <div className="mt-4 space-y-2">
                        <div id={compressionModelLabelId} className="text-xs text-(--fg-secondary)">{t('settings.context.compressionModel')}</div>
                        <div role="group" aria-labelledby={compressionModelLabelId} className="flex gap-3">
                            <button
                                type="button"
                                onClick={() => onChange({ compression: { ...settings.compression, model: 'remote' } })}
                                aria-pressed={settings.compression.model === 'remote'}
                                className={`flex-1 px-3 py-2 rounded-[calc(var(--panel-radius)*0.65)] text-sm transition-colors ${settings.compression.model === 'remote'
                                    ? 'bg-(--accent-ai) text-(--fg-bright)'
                                    : 'bg-(--bg-surface) text-(--fg-secondary) hover:bg-(--bg-surface-hover)'
                                    }`}
                            >
                                <Cloud className="w-4 h-4 inline-block mr-2" aria-hidden="true" />
                                {t('settings.context.compressionRemote')}
                            </button>
                            <button
                                type="button"
                                onClick={() => onChange({ compression: { ...settings.compression, model: 'local' } })}
                                aria-pressed={settings.compression.model === 'local'}
                                className={`flex-1 px-3 py-2 rounded-[calc(var(--panel-radius)*0.65)] text-sm transition-colors ${settings.compression.model === 'local'
                                    ? 'bg-(--accent-ai) text-(--fg-bright)'
                                    : 'bg-(--bg-surface) text-(--fg-secondary) hover:bg-(--bg-surface-hover)'
                                    }`}
                            >
                                <HardDrive className="w-4 h-4 inline-block mr-2" aria-hidden="true" />
                                {t('settings.context.compressionLocal')}
                            </button>
                        </div>
                        <p className="text-xs text-(--fg-tertiary)">
                            {settings.compression.model === 'remote'
                                ? t('settings.context.compressionRemoteHelp')
                                : t('settings.context.compressionLocalHelp')}
                        </p>
                    </div>
                )}
            </div>

            {/* Gitignore Files */}
            <div className="border-t border-(--border-subtle) pt-4">
                <div className="flex items-center justify-between">
                    <div>
                        <div className="text-sm font-medium text-(--fg-primary)">{t('settings.context.allowGitignored')}</div>
                        <div className="text-xs text-(--fg-tertiary)">
                            {t('settings.context.allowGitignoredDescription')}
                        </div>
                    </div>
                    <SettingsToggle
                        checked={allowGitIgnoredFiles}
                        onChange={onAllowGitIgnoredFilesChange}
                    />
                </div>
                <p className="text-xs text-(--fg-tertiary) mt-2">
                    {allowGitIgnoredFiles
                        ? t('settings.context.gitignoredEnabledHelp')
                        : t('settings.context.gitignoredDisabledHelp')}
                </p>
            </div>

            {/* Warmup Context Prefetch */}
            <div className="border-t border-(--border-subtle) pt-4">
                <div className="flex items-center justify-between">
                    <div>
                        <div className="text-sm font-medium text-(--fg-primary)">{t('settings.context.warmupPrefetch')}</div>
                        <div className="text-xs text-(--fg-tertiary)">
                            {t('settings.context.warmupPrefetchDescription')}
                        </div>
                    </div>
                    <SettingsToggle
                        checked={warmupContextPrefetch}
                        onChange={onWarmupContextPrefetchChange}
                    />
                </div>
                <p className="text-xs text-(--fg-tertiary) mt-2">
                    {warmupContextPrefetch
                        ? t('settings.context.warmupPrefetchEnabledHelp')
                        : t('settings.context.warmupPrefetchDisabledHelp')}
                </p>
            </div>
        </div>
    );
};
