import React, { useEffect, useState } from 'react';
import { useTranslation } from 'react-i18next';
import { getVersion } from '@tauri-apps/api/app';
import zbladeLogoUrl from '../../assets/zblade-in-app-logo.png';

export const AboutSettings: React.FC = () => {
    const { t } = useTranslation();
    const [version, setVersion] = useState('dev');

    useEffect(() => {
        let mounted = true;

        void (async () => {
            try {
                const appVersion = await getVersion();
                if (mounted) {
                    setVersion(appVersion);
                }
            } catch {
                // Keep fallback for non-Tauri/test environments.
            }
        })();

        return () => {
            mounted = false;
        };
    }, []);

    return (
        <div className="space-y-6">
            <div className="border border-(--border-default) rounded-[calc(var(--panel-radius)+2px)] p-5 bg-[color-mix(in_srgb,var(--bg-panel)_88%,var(--bg-editor))] shadow-(--shadow-sm)">
                <div className="flex items-center gap-4">
                    <img
                        src={zbladeLogoUrl}
                        alt={t('settings.aboutSection.appName')}
                        className="w-16 h-16 object-contain"
                        draggable={false}
                    />
                    <div>
                        <div className="text-lg font-semibold text-(--fg-primary)">{t('settings.aboutSection.appName')}</div>
                        <div className="text-sm text-(--fg-secondary)">{t('settings.aboutSection.appTagline')}</div>
                        <div className="text-xs text-(--fg-tertiary) mt-1">{t('settings.aboutSection.version', { version })}</div>
                    </div>
                </div>
            </div>

            <div className="grid grid-cols-1 sm:grid-cols-3 gap-3">
                <div className="border border-(--border-default) rounded-[calc(var(--panel-radius)*0.75)] p-3 bg-(--bg-surface)">
                    <div className="text-[10px] uppercase tracking-wider text-(--fg-tertiary) mb-1">{t('settings.aboutSection.runtime')}</div>
                    <div className="text-sm text-(--fg-primary)">{t('settings.aboutSection.runtimeValue')}</div>
                </div>
                <div className="border border-(--border-default) rounded-[calc(var(--panel-radius)*0.75)] p-3 bg-(--bg-surface)">
                    <div className="text-[10px] uppercase tracking-wider text-(--fg-tertiary) mb-1">{t('settings.aboutSection.engine')}</div>
                    <div className="text-sm text-(--fg-primary)">{t('settings.aboutSection.engineValue')}</div>
                </div>
                <div className="border border-(--border-default) rounded-[calc(var(--panel-radius)*0.75)] p-3 bg-(--bg-surface)">
                    <div className="text-[10px] uppercase tracking-wider text-(--fg-tertiary) mb-1">{t('settings.aboutSection.mode')}</div>
                    <div className="text-sm text-(--fg-primary)">{t('settings.aboutSection.modeValue')}</div>
                </div>
            </div>

            <div className="border border-(--border-default) rounded-[calc(var(--panel-radius)+2px)] p-4 bg-(--bg-surface) space-y-3">
                <div className="text-sm font-medium text-(--fg-primary)">{t('settings.aboutSection.tidbits')}</div>
                <ul className="space-y-2 text-sm text-(--fg-secondary)">
                    <li className="flex items-start gap-2">
                        <span className="w-1.5 h-1.5 mt-2 rounded-full bg-(--accent-ai)" />
                        <span>
                            {t('settings.aboutSection.website')}:{' '}
                            <a href="https://zblade.dev/" target="_blank" rel="noreferrer" className="text-(--accent-ai) hover:brightness-110">
                                zblade.dev
                            </a>
                        </span>
                    </li>
                    <li className="flex items-start gap-2">
                        <span className="w-1.5 h-1.5 mt-2 rounded-full bg-(--accent-ai)" />
                        <span>
                            {t('settings.aboutSection.github')}:{' '}
                            <a href="https://github.com/ZaguanLabs/ZaguanBlade" target="_blank" rel="noreferrer" className="text-(--accent-ai) hover:brightness-110">
                                ZaguanLabs/ZaguanBlade
                            </a>
                        </span>
                    </li>
                    <li className="flex items-start gap-2">
                        <span className="w-1.5 h-1.5 mt-2 rounded-full bg-(--accent-ai)" />
                        <span>
                            {t('settings.aboutSection.support')}:{' '}
                            <a href="https://github.com/ZaguanLabs/ZaguanBlade/issues" target="_blank" rel="noreferrer" className="text-(--accent-ai) hover:brightness-110">
                                {t('settings.aboutSection.githubIssues')}
                            </a>
                        </span>
                    </li>
                </ul>
                <p className="text-xs text-(--fg-tertiary) pt-1 border-t border-(--border-subtle)">
                    {t('settings.aboutSection.prsWelcome')}
                </p>
            </div>
        </div>
    );
};
