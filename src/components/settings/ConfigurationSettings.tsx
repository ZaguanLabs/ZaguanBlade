import React, { useId } from 'react';
import { useTranslation } from 'react-i18next';
import { Check, ChevronDown } from 'lucide-react';
import { supportedAppLanguages, languageI18nKey, type AppLanguage } from '../../i18n';
import { availableThemes, normalizeThemeId } from '../../themes';
import {
    DEFAULT_CHAT_FONT_SIZE,
    DEFAULT_EDITOR_FONT_SIZE,
    MAX_CONTENT_FONT_SIZE,
    MIN_CONTENT_FONT_SIZE,
} from '../../contexts/DisplaySettingsContext';
import { SettingsToggle } from './SettingsToggle';
import type { SettingsState } from './types';

interface ConfigurationSettingsProps {
    settings: SettingsState['configuration'];
    autoApproveRunCommands: boolean;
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

const ThemeGrid: React.FC<{
    value: string;
    onChange: (themeId: string) => void;
}> = ({ value, onChange }) => {
    const { t } = useTranslation();
    const selected = normalizeThemeId(value);

    return (
        <div className="grid grid-cols-2 gap-2">
            {availableThemes.map((theme) => {
                const isSelected = theme.id === selected;
                return (
                    <button
                        key={theme.id}
                        type="button"
                        onClick={() => onChange(theme.id)}
                        aria-pressed={isSelected}
                        className={`rounded-[calc(var(--panel-radius)+2px)] border p-3 text-left transition-[border-color,background-color,box-shadow] duration-200 focus:outline-none ${
                            isSelected
                                ? 'border-(--accent-ai) bg-[color-mix(in_srgb,var(--accent-ai)_10%,var(--bg-surface))] shadow-(--shadow-sm)'
                                : 'border-(--border-default) bg-(--bg-surface) hover:border-(--border-focus) hover:bg-(--bg-surface-hover)'
                        }`}
                    >
                        <div className="flex items-center justify-between gap-2 mb-2">
                            <span className="text-[12px] font-semibold text-(--fg-primary) truncate">{getThemeI18nLabel(t, theme)}</span>
                            {isSelected && <Check className="h-3.5 w-3.5 shrink-0 text-(--accent-ai)" aria-hidden="true" />}
                        </div>
                        <div className="flex gap-1">
                            <div className="h-3 flex-1 rounded-[calc(var(--panel-radius)*0.25)] border border-(--border-subtle)" style={{ backgroundColor: theme.tokens['--bg-app'] }} />
                            <div className="h-3 flex-1 rounded-[calc(var(--panel-radius)*0.25)] border border-(--border-subtle)" style={{ backgroundColor: theme.tokens['--bg-panel'] }} />
                            <div className="h-3 flex-1 rounded-[calc(var(--panel-radius)*0.25)] border border-(--border-subtle)" style={{ backgroundColor: theme.tokens['--bg-surface'] }} />
                            <div className="h-3 w-6 shrink-0 rounded-[calc(var(--panel-radius)*0.25)] border border-(--border-subtle)" style={{ backgroundColor: theme.tokens['--accent-ai'] }} />
                        </div>
                    </button>
                );
            })}
        </div>
    );
};

export const ConfigurationSettings: React.FC<ConfigurationSettingsProps> = ({
    settings,
    autoApproveRunCommands,
    onChange,
    onAutoApproveRunCommandsChange,
}) => {
    const { t } = useTranslation();
    const languageSelectId = useId();
    const editorFontSizeInputId = useId();
    const chatFontSizeInputId = useId();
    const handleFontSizeChange = (key: 'editorFontSize' | 'chatFontSize', value: number) => {
        const fallback = key === 'editorFontSize' ? DEFAULT_EDITOR_FONT_SIZE : DEFAULT_CHAT_FONT_SIZE;
        onChange({ [key]: clampContentFontSize(value, fallback) });
    };

    return (
        <div className="space-y-6">
            <div>
                <h3 className="text-base font-semibold text-(--fg-primary) mb-1">{t('settings.configurationSection.title')}</h3>
                <p className="text-sm text-(--fg-tertiary) mb-4">
                    {t('settings.configurationSection.description')}
                </p>
            </div>

            <div className="border border-(--border-default) rounded-[calc(var(--panel-radius)+4px)] p-5 space-y-5 bg-[color-mix(in_srgb,var(--bg-panel)_88%,var(--bg-editor))] shadow-(--panel-shadow)">
                <div>
                    <div className="text-sm font-medium text-(--fg-primary)">{t('settings.configurationSection.themeTitle')}</div>
                    <div className="text-xs text-(--fg-tertiary) mt-1">
                        {t('settings.configurationSection.themeDescription')}
                    </div>
                </div>

                <ThemeGrid
                    value={normalizeThemeId(settings.theme)}
                    onChange={(theme) => onChange({ theme: normalizeThemeId(theme) })}
                />

                <div className="flex items-center gap-2 text-[11px] text-(--fg-tertiary)">
                    <span className="h-2 w-2 rounded-full bg-(--accent-ai)" aria-hidden="true" />
                    <span>{t('settings.configurationSection.themeScopeHelp')}</span>
                </div>
            </div>

            <div className="border border-(--border-default) rounded-[calc(var(--panel-radius)+4px)] p-5 space-y-5 bg-[color-mix(in_srgb,var(--bg-panel)_88%,var(--bg-editor))] shadow-(--panel-shadow)">
                <div>
                    <div className="text-sm font-medium text-(--fg-primary)">{t('settings.configurationSection.textSizeTitle')}</div>
                    <div className="text-xs text-(--fg-tertiary) mt-1">
                        {t('settings.configurationSection.textSizeDescription')}
                    </div>
                </div>

                <div className="grid gap-4 md:grid-cols-2">
                    <div className="space-y-2.5">
                        <div className="flex items-center justify-between gap-3">
                            <label htmlFor={editorFontSizeInputId} className="text-xs font-medium uppercase tracking-[0.16em] text-(--fg-secondary)">
                                {t('settings.configurationSection.editorFontSize')}
                            </label>
                            <input
                                type="number"
                                min={MIN_CONTENT_FONT_SIZE}
                                max={MAX_CONTENT_FONT_SIZE}
                                value={settings.editorFontSize}
                                onChange={(event) => handleFontSizeChange('editorFontSize', Number(event.target.value))}
                                className="w-16 rounded-[calc(var(--panel-radius)*0.45)] border border-(--border-default) bg-(--bg-surface) px-2 py-1 text-right text-xs font-mono text-(--fg-primary) outline-none focus:border-(--accent-ai)"
                            />
                        </div>
                        <input
                            id={editorFontSizeInputId}
                            type="range"
                            min={MIN_CONTENT_FONT_SIZE}
                            max={MAX_CONTENT_FONT_SIZE}
                            value={settings.editorFontSize}
                            onChange={(event) => handleFontSizeChange('editorFontSize', Number(event.target.value))}
                            className="w-full accent-[var(--accent-ai)]"
                        />
                    </div>

                    <div className="space-y-2.5">
                        <div className="flex items-center justify-between gap-3">
                            <label htmlFor={chatFontSizeInputId} className="text-xs font-medium uppercase tracking-[0.16em] text-(--fg-secondary)">
                                {t('settings.configurationSection.chatFontSize')}
                            </label>
                            <input
                                type="number"
                                min={MIN_CONTENT_FONT_SIZE}
                                max={MAX_CONTENT_FONT_SIZE}
                                value={settings.chatFontSize}
                                onChange={(event) => handleFontSizeChange('chatFontSize', Number(event.target.value))}
                                className="w-16 rounded-[calc(var(--panel-radius)*0.45)] border border-(--border-default) bg-(--bg-surface) px-2 py-1 text-right text-xs font-mono text-(--fg-primary) outline-none focus:border-(--accent-ai)"
                            />
                        </div>
                        <input
                            id={chatFontSizeInputId}
                            type="range"
                            min={MIN_CONTENT_FONT_SIZE}
                            max={MAX_CONTENT_FONT_SIZE}
                            value={settings.chatFontSize}
                            onChange={(event) => handleFontSizeChange('chatFontSize', Number(event.target.value))}
                            className="w-full accent-[var(--accent-ai)]"
                        />
                    </div>
                </div>

                <div className="flex items-center gap-2 text-[11px] text-(--fg-tertiary)">
                    <span className="h-2 w-2 rounded-full bg-(--accent-ai)" aria-hidden="true" />
                    <span>{t('settings.configurationSection.textSizeScopeHelp')}</span>
                </div>
            </div>

            <div className="border border-(--border-default) rounded-[calc(var(--panel-radius)+4px)] p-5 space-y-5 bg-[color-mix(in_srgb,var(--bg-panel)_88%,var(--bg-editor))] shadow-(--panel-shadow)">
                <div>
                    <div className="text-sm font-medium text-(--fg-primary)">{t('settings.configurationSection.languageTitle')}</div>
                    <div className="text-xs text-(--fg-tertiary) mt-1">
                        {t('settings.configurationSection.languageDescription')}
                    </div>
                </div>

                <div className="space-y-2.5">
                    <label htmlFor={languageSelectId} className="text-xs font-medium uppercase tracking-[0.16em] text-(--fg-secondary) block">
                        {t('settings.configurationSection.interfaceLanguage')}
                    </label>

                    <div className="relative">
                        <select
                            id={languageSelectId}
                            value={settings.language}
                            onChange={(e) => onChange({ language: e.target.value as AppLanguage })}
                            className="w-full appearance-none rounded-[calc(var(--panel-radius)+2px)] border border-(--border-default) bg-(--bg-surface) px-3 py-2 pr-9 text-sm text-(--fg-primary) transition-[border-color,background-color] duration-200 focus:border-(--accent-ai) focus:outline-none hover:bg-(--bg-surface-hover) cursor-pointer"
                        >
                            {supportedAppLanguages.map((lang) => (
                                <option key={lang} value={lang}>{t(languageI18nKey[lang])}</option>
                            ))}
                        </select>
                        <div className="pointer-events-none absolute inset-y-0 right-0 flex items-center pr-3 text-(--fg-secondary)">
                            <ChevronDown className="h-4 w-4" aria-hidden="true" />
                        </div>
                    </div>
                </div>

                <div className="flex items-center gap-2 text-[11px] text-(--fg-tertiary)">
                    <span className="h-2 w-2 rounded-full bg-(--accent-ai)" aria-hidden="true" />
                    <span>{t('settings.configurationSection.languageSaveHint')}</span>
                </div>
            </div>

            <div className="border border-[color-mix(in_srgb,var(--accent-warning)_28%,var(--border-default))] rounded-[calc(var(--panel-radius)+4px)] p-5 space-y-4 bg-[color-mix(in_srgb,var(--accent-warning)_7%,var(--bg-panel))] shadow-(--panel-shadow)">
                <div className="flex items-start justify-between gap-4">
                    <div>
                        <div className="text-sm font-medium text-(--fg-primary)">{t('settings.configurationSection.yoloModeTitle')}</div>
                        <div className="text-xs text-(--fg-tertiary) mt-1">
                            {t('settings.configurationSection.yoloModeDescription')}
                        </div>
                    </div>
                    <SettingsToggle
                        checked={autoApproveRunCommands}
                        onChange={onAutoApproveRunCommandsChange}
                    />
                </div>

                <div className="flex items-center gap-2 text-[11px] text-(--accent-warning)">
                    <span className="h-2 w-2 rounded-full bg-(--accent-warning)" aria-hidden="true" />
                    <span>{t('settings.configurationSection.yoloModeScopeHelp')}</span>
                </div>
            </div>
        </div>
    );
};
