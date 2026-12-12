import React, { useId } from 'react';
import { useTranslation } from 'react-i18next';
import { Cloud, HardDrive } from 'lucide-react';
import { SettingsToggle } from './SettingsToggle';
import {
    SettingsGroup,
    SettingsRow,
    SettingsSectionHeader,
} from './SettingsPrimitives';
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
    const compressionLabelId = useId();
    const compressionModelLabelId = useId();
    const gitignoreLabelId = useId();
    const warmupLabelId = useId();

    return (
        <div className="space-y-6">
            <SettingsSectionHeader
                title={t('settings.context.title')}
                description={t('settings.context.description')}
            />

            {/* Token Budget & Compression */}
            <SettingsGroup title={t('settings.context.budgetGroup')}>
                <div className="space-y-2.5 p-4">
                    <div className="flex items-center justify-between gap-3">
                        <label htmlFor={maxTokensInputId} className="text-[13px] font-medium text-(--fg-primary)">
                            {t('settings.context.maxContextTokens', { count: settings.maxTokens })}
                        </label>
                        <span className="rounded-(--radius-control) border border-(--border-default) bg-(--bg-surface) px-2 py-0.5 font-mono text-xs tabular-nums text-(--fg-primary)">
                            {Math.round(settings.maxTokens / 1000)}K
                        </span>
                    </div>
                    <input
                        id={maxTokensInputId}
                        type="range"
                        min="2000"
                        max="32000"
                        step="1000"
                        value={settings.maxTokens}
                        onChange={(e) => onChange({ maxTokens: parseInt(e.target.value, 10) })}
                        className="h-1.5 w-full cursor-pointer appearance-none rounded-full bg-(--bg-surface) accent-(--accent-ai)"
                    />
                    <div className="flex justify-between font-mono text-[10px] tabular-nums text-(--fg-tertiary)">
                        <span>2K</span>
                        <span>32K</span>
                    </div>
                    <p className="text-xs leading-relaxed text-(--fg-tertiary)">
                        {t('settings.context.tokenHelp')}
                    </p>
                </div>

                <div>
                    <SettingsRow
                        labelId={compressionLabelId}
                        label={t('settings.context.enableCompression')}
                        description={t('settings.context.compressionDescription')}
                        control={
                            <SettingsToggle
                                checked={settings.compression.enabled}
                                ariaLabelledBy={compressionLabelId}
                                onChange={(checked) => onChange({ compression: { ...settings.compression, enabled: checked } })}
                            />
                        }
                    />

                    {settings.compression.enabled && (
                        <div className="space-y-2.5 border-t border-(--border-subtle) bg-(--bg-editor)/45 px-4 py-3">
                            <div className="flex flex-col gap-2 sm:flex-row sm:items-center sm:justify-between">
                                <span id={compressionModelLabelId} className="text-xs font-medium text-(--fg-secondary)">
                                    {t('settings.context.compressionModel')}
                                </span>
                                <div
                                    role="group"
                                    aria-labelledby={compressionModelLabelId}
                                    className="inline-flex rounded-(--radius-control) border border-(--border-default) bg-(--bg-surface) p-0.5"
                                >
                                    <button
                                        type="button"
                                        onClick={() => onChange({ compression: { ...settings.compression, model: 'remote' } })}
                                        aria-pressed={settings.compression.model === 'remote'}
                                        className={`inline-flex items-center gap-1.5 rounded-[3px] px-3 py-1 text-xs font-medium transition-colors cursor-pointer ${
                                            settings.compression.model === 'remote'
                                                ? 'bg-(--accent-ai) text-(--fg-on-accent)'
                                                : 'text-(--fg-secondary) hover:text-(--fg-primary)'
                                        }`}
                                    >
                                        <Cloud className="h-3.5 w-3.5" aria-hidden="true" />
                                        {t('settings.context.compressionRemote')}
                                    </button>
                                    <button
                                        type="button"
                                        onClick={() => onChange({ compression: { ...settings.compression, model: 'local' } })}
                                        aria-pressed={settings.compression.model === 'local'}
                                        className={`inline-flex items-center gap-1.5 rounded-[3px] px-3 py-1 text-xs font-medium transition-colors cursor-pointer ${
                                            settings.compression.model === 'local'
                                                ? 'bg-(--accent-ai) text-(--fg-on-accent)'
                                                : 'text-(--fg-secondary) hover:text-(--fg-primary)'
                                        }`}
                                    >
                                        <HardDrive className="h-3.5 w-3.5" aria-hidden="true" />
                                        {t('settings.context.compressionLocal')}
                                    </button>
                                </div>
                            </div>
                            <p className="text-xs text-(--fg-tertiary)">
                                {settings.compression.model === 'remote'
                                    ? t('settings.context.compressionRemoteHelp')
                                    : t('settings.context.compressionLocalHelp')}
                            </p>
                        </div>
                    )}
                </div>
            </SettingsGroup>

            {/* File Scope & Prefetch */}
            <SettingsGroup title={t('settings.context.workspaceBehaviorGroup')}>
                <SettingsRow
                    align="start"
                    labelId={gitignoreLabelId}
                    label={t('settings.context.allowGitignored')}
                    description={
                        <>
                            <span>{t('settings.context.allowGitignoredDescription')}</span>
                            <span className="mt-1 block text-(--fg-tertiary)/90">
                                {allowGitIgnoredFiles
                                    ? t('settings.context.gitignoredEnabledHelp')
                                    : t('settings.context.gitignoredDisabledHelp')}
                            </span>
                        </>
                    }
                    control={
                        <SettingsToggle
                            checked={allowGitIgnoredFiles}
                            ariaLabelledBy={gitignoreLabelId}
                            onChange={onAllowGitIgnoredFilesChange}
                        />
                    }
                />

                <SettingsRow
                    align="start"
                    labelId={warmupLabelId}
                    label={t('settings.context.warmupPrefetch')}
                    description={
                        <>
                            <span>{t('settings.context.warmupPrefetchDescription')}</span>
                            <span className="mt-1 block text-(--fg-tertiary)/90">
                                {warmupContextPrefetch
                                    ? t('settings.context.warmupPrefetchEnabledHelp')
                                    : t('settings.context.warmupPrefetchDisabledHelp')}
                            </span>
                        </>
                    }
                    control={
                        <SettingsToggle
                            checked={warmupContextPrefetch}
                            ariaLabelledBy={warmupLabelId}
                            onChange={onWarmupContextPrefetchChange}
                        />
                    }
                />
            </SettingsGroup>
        </div>
    );
};
