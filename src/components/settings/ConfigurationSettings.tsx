import React, { useId } from 'react';
import { useTranslation } from 'react-i18next';
import { Check, ChevronDown, Minus, Plus, RotateCcw, ShieldAlert } from 'lucide-react';
import { supportedAppLanguages, languageI18nKey, type AppLanguage } from '../../i18n';
import { availableThemes, normalizeThemeId, type AppTheme } from '../../themes';
import {
    DEFAULT_CHAT_FONT_SIZE,
    DEFAULT_EDITOR_FONT_SIZE,
    MAX_CONTENT_FONT_SIZE,
    MIN_CONTENT_FONT_SIZE,
} from '../../contexts/DisplaySettingsContext';
import { SettingsToggle } from './SettingsToggle';
import {
    SettingsBadge,
    SettingsGroup,
    SettingsRow,
    SettingsSectionHeader,
    settingsSelectClass,
} from './SettingsPrimitives';
import type { SettingsState } from './types';

interface ConfigurationSettingsProps {
    settings: SettingsState['configuration'];
    autoApproveRunCommands: boolean;
    workspacePath?: string | null;
    onChange: (settings: Partial<SettingsState['configuration']>) => void;
    onAutoApproveRunCommandsChange: (value: boolean) => void;
}

function getThemeI18nLabel(t: ReturnType<typeof useTranslation>['t'], theme: { id: string; label: string }) {
    return t(`settings.configurationSection.themes.${theme.id}.label`, theme.label);
}

function clampContentFontSize(value: number, fallback: number) {
    if (!Number.isFinite(value)) {
        return fallback;
    }
    return Math.max(MIN_CONTENT_FONT_SIZE, Math.min(MAX_CONTENT_FONT_SIZE, Math.round(value)));
}

const ThemePreviewTile: React.FC<{
    theme: AppTheme;
    label: string;
    isSelected: boolean;
    onSelect: () => void;
}> = ({ theme, label, isSelected, onSelect }) => {
    const bgApp = theme.tokens['--bg-app'];
    const bgPanel = theme.tokens['--bg-panel'];
    const bgEditor = theme.tokens['--bg-editor'];
    const bgSurface = theme.tokens['--bg-surface'];
    const fgSecondary = theme.tokens['--fg-secondary'];
    const borderDefault = theme.tokens['--border-default'];
    const accent = theme.tokens['--accent-ai'];

    return (
        <button
            type="button"
            onClick={onSelect}
            aria-pressed={isSelected}
            className={`group flex flex-col overflow-hidden rounded-(--radius-popover) border text-left transition-all duration-150 focus:outline-none focus-visible:ring-2 focus-visible:ring-(--border-focus) cursor-pointer ${
                isSelected
                    ? 'border-(--accent-ai) bg-[color-mix(in_srgb,var(--accent-ai)_10%,var(--bg-surface))] ring-1 ring-(--accent-ai)/35'
                    : 'border-(--border-default) bg-(--bg-surface)/60 hover:border-(--fg-tertiary)/60 hover:bg-(--bg-surface)'
            }`}
        >
            {/* Mini IDE Chrome Preview */}
            <div
                aria-hidden="true"
                className="flex h-12 w-full overflow-hidden border-b"
                style={{ backgroundColor: bgApp, borderColor: borderDefault }}
            >
                {/* Mini sidebar */}
                <div
                    className="flex w-7 shrink-0 flex-col gap-1 border-r p-1.5"
                    style={{ backgroundColor: bgPanel, borderColor: borderDefault }}
                >
                    <span className="h-1 w-full rounded-full" style={{ backgroundColor: accent }} />
                    <span className="h-1 w-3/4 rounded-full opacity-45" style={{ backgroundColor: fgSecondary }} />
                    <span className="h-1 w-4/5 rounded-full opacity-30" style={{ backgroundColor: fgSecondary }} />
                </div>
                {/* Mini editor */}
                <div className="flex flex-1 flex-col justify-between p-2" style={{ backgroundColor: bgEditor }}>
                    <div className="space-y-1">
                        <div className="flex items-center gap-1">
                            <span className="h-1 w-6 rounded-full" style={{ backgroundColor: accent }} />
                            <span className="h-1 w-8 rounded-full opacity-45" style={{ backgroundColor: fgSecondary }} />
                        </div>
                        <div className="flex items-center gap-1 pl-2">
                            <span className="h-1 w-10 rounded-full opacity-35" style={{ backgroundColor: fgSecondary }} />
                        </div>
                    </div>
                    <div className="flex items-center justify-end">
                        <span
                            className="h-1.5 w-5 rounded-full"
                            style={{ backgroundColor: bgSurface, border: `1px solid ${borderDefault}` }}
                        />
                    </div>
                </div>
            </div>

            {/* Label row */}
            <div className="flex items-center justify-between gap-1.5 px-2.5 py-2">
                <span className="truncate text-xs font-medium text-(--fg-primary)">{label}</span>
                {isSelected ? (
                    <span className="flex h-4 w-4 shrink-0 items-center justify-center rounded-full bg-(--accent-ai) text-(--fg-on-accent)">
                        <Check className="h-2.5 w-2.5" strokeWidth={3} aria-hidden="true" />
                    </span>
                ) : (
                    <span
                        aria-hidden="true"
                        className="h-2.5 w-2.5 shrink-0 rounded-full border border-(--border-default)"
                        style={{ backgroundColor: accent }}
                    />
                )}
            </div>
        </button>
    );
};

const FontSizeRow: React.FC<{
    label: string;
    value: number;
    onChange: (value: number) => void;
    decreaseLabel: string;
    increaseLabel: string;
}> = ({ label, value, onChange, decreaseLabel, increaseLabel }) => {
    const inputId = useId();
    return (
        <div className="space-y-2">
            <div className="flex items-center justify-between gap-3">
                <label htmlFor={inputId} className="text-[13px] font-medium text-(--fg-primary)">
                    {label}
                </label>
                <div className="inline-flex items-center rounded-(--radius-control) border border-(--border-default) bg-(--bg-surface)">
                    <button
                        type="button"
                        onClick={() => onChange(value - 1)}
                        disabled={value <= MIN_CONTENT_FONT_SIZE}
                        aria-label={decreaseLabel}
                        className="px-2 py-1 text-(--fg-secondary) transition-colors hover:bg-(--bg-surface-hover) hover:text-(--fg-primary) disabled:cursor-not-allowed disabled:opacity-35 cursor-pointer"
                    >
                        <Minus className="h-3 w-3" aria-hidden="true" />
                    </button>
                    <span className="min-w-[42px] px-1.5 text-center font-mono text-xs tabular-nums text-(--fg-primary)">
                        {value}px
                    </span>
                    <button
                        type="button"
                        onClick={() => onChange(value + 1)}
                        disabled={value >= MAX_CONTENT_FONT_SIZE}
                        aria-label={increaseLabel}
                        className="px-2 py-1 text-(--fg-secondary) transition-colors hover:bg-(--bg-surface-hover) hover:text-(--fg-primary) disabled:cursor-not-allowed disabled:opacity-35 cursor-pointer"
                    >
                        <Plus className="h-3 w-3" aria-hidden="true" />
                    </button>
                </div>
            </div>
            <input
                id={inputId}
                type="range"
                min={MIN_CONTENT_FONT_SIZE}
                max={MAX_CONTENT_FONT_SIZE}
                value={value}
                onChange={(event) => onChange(Number(event.target.value))}
                className="h-1.5 w-full cursor-pointer appearance-none rounded-full bg-(--bg-surface) accent-(--accent-ai)"
            />
        </div>
    );
};

export const ConfigurationSettings: React.FC<ConfigurationSettingsProps> = ({
    settings,
    autoApproveRunCommands,
    workspacePath,
    onChange,
    onAutoApproveRunCommandsChange,
}) => {
    const { t } = useTranslation();
    const languageSelectId = useId();
    const yoloLabelId = useId();
    const selectedTheme = normalizeThemeId(settings.theme);
    const hasWorkspace = Boolean(workspacePath);
    const isDefaultFontSizes =
        settings.editorFontSize === DEFAULT_EDITOR_FONT_SIZE &&
        settings.chatFontSize === DEFAULT_CHAT_FONT_SIZE;

    const handleFontSizeChange = (key: 'editorFontSize' | 'chatFontSize', value: number) => {
        const fallback = key === 'editorFontSize' ? DEFAULT_EDITOR_FONT_SIZE : DEFAULT_CHAT_FONT_SIZE;
        onChange({ [key]: clampContentFontSize(value, fallback) });
    };

    return (
        <div className="space-y-6">
            <SettingsSectionHeader
                title={t('settings.configurationSection.title')}
                description={t('settings.configurationSection.description')}
            />

            {/* Theme */}
            <SettingsGroup title={t('settings.configurationSection.themeTitle')}>
                <div className="p-4 space-y-3">
                    <div className="grid grid-cols-2 gap-2.5 sm:grid-cols-3">
                        {availableThemes.map((theme) => (
                            <ThemePreviewTile
                                key={theme.id}
                                theme={theme}
                                label={getThemeI18nLabel(t, theme)}
                                isSelected={theme.id === selectedTheme}
                                onSelect={() => onChange({ theme: normalizeThemeId(theme.id) })}
                            />
                        ))}
                    </div>
                    <p className="text-xs text-(--fg-tertiary)">
                        {t('settings.configurationSection.themeScopeHelp')}
                    </p>
                </div>
            </SettingsGroup>

            {/* Typography & Language */}
            <SettingsGroup
                title={t('settings.configurationSection.displayGroup')}
                action={
                    !isDefaultFontSizes ? (
                        <button
                            type="button"
                            onClick={() =>
                                onChange({
                                    editorFontSize: DEFAULT_EDITOR_FONT_SIZE,
                                    chatFontSize: DEFAULT_CHAT_FONT_SIZE,
                                })
                            }
                            className="inline-flex items-center gap-1 text-[11px] font-medium text-(--fg-tertiary) transition-colors hover:text-(--fg-primary) cursor-pointer"
                        >
                            <RotateCcw className="h-3 w-3" aria-hidden="true" />
                            {t('settings.configurationSection.resetFontSizes')}
                        </button>
                    ) : null
                }
            >
                <div className="p-4 space-y-3.5">
                    <div className="grid gap-5 sm:grid-cols-2">
                        <FontSizeRow
                            label={t('settings.configurationSection.editorFontSize')}
                            value={settings.editorFontSize}
                            onChange={(v) => handleFontSizeChange('editorFontSize', v)}
                            decreaseLabel={`${t('settings.configurationSection.editorFontSize')} -`}
                            increaseLabel={`${t('settings.configurationSection.editorFontSize')} +`}
                        />
                        <FontSizeRow
                            label={t('settings.configurationSection.chatFontSize')}
                            value={settings.chatFontSize}
                            onChange={(v) => handleFontSizeChange('chatFontSize', v)}
                            decreaseLabel={`${t('settings.configurationSection.chatFontSize')} -`}
                            increaseLabel={`${t('settings.configurationSection.chatFontSize')} +`}
                        />
                    </div>
                    <p className="text-xs text-(--fg-tertiary)">
                        {t('settings.configurationSection.textSizeScopeHelp')}
                    </p>
                </div>

                <SettingsRow
                    label={
                        <label htmlFor={languageSelectId} className="cursor-pointer">
                            {t('settings.configurationSection.interfaceLanguage')}
                        </label>
                    }
                    description={t('settings.configurationSection.languageSaveHint')}
                    control={
                        <div className="relative">
                            <select
                                id={languageSelectId}
                                value={settings.language}
                                onChange={(e) => onChange({ language: e.target.value as AppLanguage })}
                                className={`${settingsSelectClass} min-w-[160px]`}
                            >
                                {supportedAppLanguages.map((lang) => (
                                    <option key={lang} value={lang}>
                                        {t(languageI18nKey[lang])}
                                    </option>
                                ))}
                            </select>
                            <ChevronDown
                                className="pointer-events-none absolute right-2.5 top-1/2 h-3.5 w-3.5 -translate-y-1/2 text-(--fg-tertiary)"
                                aria-hidden="true"
                            />
                        </div>
                    }
                />
            </SettingsGroup>

            {/* Automation / YOLO Mode */}
            <SettingsGroup title={t('settings.configurationSection.automationGroup')}>
                <SettingsRow
                    align="start"
                    labelId={yoloLabelId}
                    label={t('settings.configurationSection.yoloModeTitle')}
                    badge={
                        autoApproveRunCommands && hasWorkspace ? (
                            <SettingsBadge tone="warning">
                                <ShieldAlert className="h-3 w-3" aria-hidden="true" />
                                {t('settings.configurationSection.yoloActiveBadge')}
                            </SettingsBadge>
                        ) : (
                            <SettingsBadge tone="neutral">
                                {t('settings.navigationGroups.workspace')}
                            </SettingsBadge>
                        )
                    }
                    description={
                        <>
                            <span>{t('settings.configurationSection.yoloModeDescription')}</span>
                            <span className="mt-1 block text-(--fg-tertiary)/90">
                                {hasWorkspace
                                    ? t('settings.configurationSection.yoloModeScopeHelp')
                                    : t('settings.configurationSection.yoloModeWorkspaceRequired')}
                            </span>
                        </>
                    }
                    control={
                        <SettingsToggle
                            checked={hasWorkspace && autoApproveRunCommands}
                            disabled={!hasWorkspace}
                            ariaLabelledBy={yoloLabelId}
                            onChange={onAutoApproveRunCommandsChange}
                        />
                    }
                />
            </SettingsGroup>
        </div>
    );
};
