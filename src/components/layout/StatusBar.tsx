import React from 'react';
import { useTranslation } from 'react-i18next';
import { AlertTriangle, Clock, GitBranch, Loader2, Pause } from 'lucide-react';
import type { IndexHealthSnapshot } from '../../types/blade';
import {
    formatIndexStatusLabel,
    formatIndexStatusTitle,
    shouldShowIndexStatusCue,
} from '../../utils/indexHealthStatus';

const STATIC_LANGUAGE_MAP: Record<string, string> = {
    rs: 'Rust',
    ts: 'TypeScript',
    tsx: 'TypeScript React',
    js: 'JavaScript',
    jsx: 'JavaScript React',
    py: 'Python',
    rb: 'Ruby',
    go: 'Go',
    java: 'Java',
    kt: 'Kotlin',
    swift: 'Swift',
    c: 'C',
    cpp: 'C++',
    cs: 'C#',
    html: 'HTML',
    css: 'CSS',
    scss: 'SCSS',
    less: 'Less',
    json: 'JSON',
    yaml: 'YAML',
    yml: 'YAML',
    xml: 'XML',
    md: 'Markdown',
    toml: 'TOML',
    sql: 'SQL',
    bash: 'Bash',
    lua: 'Lua',
    zig: 'Zig',
    dart: 'Dart',
    php: 'PHP',
    r: 'R',
    svelte: 'Svelte',
    vue: 'Vue',
    astro: 'Astro',
    csv: 'CSV',
    svg: 'SVG',
};

const LOCALIZED_LANGUAGE_KEYS: Record<string, string> = {
    h: 'statusBar.languages.cHeader',
    hpp: 'statusBar.languages.cppHeader',
    sh: 'statusBar.languages.shell',
    txt: 'statusBar.languages.plainText',
};

export interface StatusBarProps {
    style: React.CSSProperties;
    gitBranch?: string | null;
    gitDirty?: boolean;
    indexHealth: IndexHealthSnapshot | null;
    autoApproveRunCommands: boolean;
    onOpenConfigurationSettings: () => void;
    disableEditorSurface: boolean;
    disableTerminalSurface: boolean;
    disableChatSurface: boolean;
    isClosing: boolean;
    activeFilePath?: string | null;
}

export const StatusBar: React.FC<StatusBarProps> = React.memo(({
    style,
    gitBranch,
    gitDirty,
    indexHealth,
    autoApproveRunCommands,
    onOpenConfigurationSettings,
    disableEditorSurface,
    disableTerminalSurface,
    disableChatSurface,
    isClosing,
    activeFilePath,
}) => {
    const { t } = useTranslation();

    const languageLabel = (() => {
        if (!activeFilePath) return null;
        const ext = activeFilePath.split('.').pop()?.toLowerCase();
        if (!ext) return null;
        if (STATIC_LANGUAGE_MAP[ext]) return STATIC_LANGUAGE_MAP[ext];
        if (LOCALIZED_LANGUAGE_KEYS[ext]) return t(LOCALIZED_LANGUAGE_KEYS[ext]);
        return ext.toUpperCase();
    })();

    return (
        <div
            className="text-(--fg-tertiary) flex items-center px-3 text-[10px] font-mono justify-between select-none z-40"
            style={style}
        >
            <div className="flex items-center gap-1.5">
                <span className="flex items-center gap-1.5 hover:text-(--fg-secondary) cursor-pointer transition-colors duration-(--transition-fast)">
                    <GitBranch className="w-3 h-3" aria-hidden="true" />
                    {gitBranch ?? t('statusBar.noBranch')}{gitDirty ? '*' : ''}
                </span>
                {shouldShowIndexStatusCue(indexHealth) && (
                    <span
                        className={`inline-flex max-w-[42vw] items-center gap-1 font-normal ${indexHealth.status === 'error' ? 'text-(--state-danger)' : ''}`}
                        title={formatIndexStatusTitle(indexHealth)}
                    >
                        {indexHealth.status === 'disabled' ? (
                            <Pause className="h-3 w-3 shrink-0" aria-hidden="true" />
                        ) : indexHealth.status === 'error' ? (
                            <AlertTriangle className="h-3 w-3 shrink-0" aria-hidden="true" />
                        ) : indexHealth.status === 'partial' || indexHealth.status === 'stale' ? (
                            <Clock className="h-3 w-3 shrink-0" aria-hidden="true" />
                        ) : (
                            <Loader2 className="h-3 w-3 shrink-0 animate-spin" aria-hidden="true" />
                        )}
                        <span className="truncate">
                            {formatIndexStatusLabel(indexHealth, t)}
                        </span>
                    </span>
                )}
            </div>
            <div className="flex items-center gap-4 opacity-70">
                {autoApproveRunCommands && (
                    <button
                        type="button"
                        onClick={onOpenConfigurationSettings}
                        className="yolo-pill inline-flex items-center gap-1 rounded-[calc(var(--panel-radius)*0.35)] border border-[color-mix(in_srgb,var(--accent-warning)_42%,transparent)] bg-[color-mix(in_srgb,var(--accent-warning)_12%,transparent)] px-1.5 py-0.5 font-semibold text-(--accent-warning) opacity-100 transition-colors hover:bg-[color-mix(in_srgb,var(--accent-warning)_18%,transparent)]"
                    >
                        <AlertTriangle className="h-3 w-3" aria-hidden="true" />
                        {t('statusBar.yoloMode')}
                    </button>
                )}
                {(disableEditorSurface || disableTerminalSurface || disableChatSurface) && (
                    <span className="text-(--accent-warning)">
                        debug:
                        {disableEditorSurface ? ' editor-off' : ''}
                        {disableTerminalSurface ? ' terminal-off' : ''}
                        {disableChatSurface ? ' chat-off' : ''}
                    </span>
                )}
                {isClosing && (
                    <span className="text-(--accent-secondary) animate-pulse font-semibold">{t('statusBar.saving')}</span>
                )}
                <span>{t('editor.encoding')}</span>
                <span>{languageLabel}</span>
                <span>{t('app.name')}</span>
            </div>
        </div>
    );
});
