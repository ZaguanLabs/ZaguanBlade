import React, { useEffect, useState } from 'react';
import { useTranslation } from 'react-i18next';
import { getVersion } from '@tauri-apps/api/app';
import { Check, Copy, ExternalLink } from 'lucide-react';
import zbladeLogoUrl from '../../assets/zblade-in-app-logo.png';
import { SettingsGroup, settingsSubtleButtonClass } from './SettingsPrimitives';

export const AboutSettings: React.FC = () => {
    const { t } = useTranslation();
    const [version, setVersion] = useState('dev');
    const [copied, setCopied] = useState(false);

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

    const copyVersion = async () => {
        try {
            await navigator.clipboard.writeText(`${t('settings.aboutSection.appName')} v${version}`);
            setCopied(true);
            window.setTimeout(() => setCopied(false), 2000);
        } catch {
            // Clipboard unavailable
        }
    };

    const specs = [
        { label: t('settings.aboutSection.runtime'), value: t('settings.aboutSection.runtimeValue') },
        { label: t('settings.aboutSection.engine'), value: t('settings.aboutSection.engineValue') },
        { label: t('settings.aboutSection.mode'), value: t('settings.aboutSection.modeValue') },
    ];

    const links = [
        {
            label: t('settings.aboutSection.website'),
            value: 'zblade.dev',
            href: 'https://zblade.dev/',
        },
        {
            label: t('settings.aboutSection.github'),
            value: 'ZaguanLabs/ZaguanBlade',
            href: 'https://github.com/ZaguanLabs/ZaguanBlade',
        },
        {
            label: t('settings.aboutSection.support'),
            value: t('settings.aboutSection.githubIssues'),
            href: 'https://github.com/ZaguanLabs/ZaguanBlade/issues',
        },
    ];

    return (
        <div className="space-y-6">
            {/* App Identity Header */}
            <div className="flex items-center justify-between gap-4 border-b border-(--border-subtle) pb-5 pr-6">
                <div className="flex items-center gap-4">
                    <img
                        src={zbladeLogoUrl}
                        alt={t('settings.aboutSection.appName')}
                        className="h-14 w-14 shrink-0 object-contain"
                        draggable={false}
                    />
                    <div className="min-w-0">
                        <h3 className="text-base font-semibold tracking-[-0.01em] text-(--fg-primary)">
                            {t('settings.aboutSection.appName')}
                        </h3>
                        <p className="mt-0.5 text-[13px] text-(--fg-secondary)">
                            {t('settings.aboutSection.appTagline')}
                        </p>
                        <div className="mt-2 flex items-center gap-2">
                            <span className="rounded-(--radius-control) border border-(--border-default) bg-(--bg-surface) px-2 py-0.5 font-mono text-xs text-(--fg-primary)">
                                {t('settings.aboutSection.version', { version })}
                            </span>
                            <button
                                type="button"
                                onClick={() => void copyVersion()}
                                className={settingsSubtleButtonClass}
                            >
                                {copied ? (
                                    <Check className="h-3 w-3 text-(--accent-green)" aria-hidden="true" />
                                ) : (
                                    <Copy className="h-3 w-3" aria-hidden="true" />
                                )}
                                {copied ? t('settings.aboutSection.versionCopied') : t('common.copy')}
                            </button>
                        </div>
                    </div>
                </div>
            </div>

            {/* Architecture Specs */}
            <SettingsGroup title={t('settings.aboutSection.detailsGroup')}>
                {specs.map((spec) => (
                    <div key={spec.label} className="flex items-center justify-between gap-4 px-4 py-2.5 text-[13px]">
                        <span className="text-(--fg-secondary)">{spec.label}</span>
                        <span className="font-mono text-xs text-(--fg-primary)">{spec.value}</span>
                    </div>
                ))}
            </SettingsGroup>

            {/* Links */}
            <SettingsGroup title={t('settings.aboutSection.tidbits')}>
                {links.map((link) => (
                    <a
                        key={link.href}
                        href={link.href}
                        target="_blank"
                        rel="noreferrer"
                        className="group flex items-center justify-between gap-4 px-4 py-2.5 text-[13px] transition-colors hover:bg-(--bg-surface)/60"
                    >
                        <span className="text-(--fg-secondary) group-hover:text-(--fg-primary)">
                            {link.label}
                        </span>
                        <span className="inline-flex items-center gap-1.5 text-xs font-medium text-(--accent-ai)">
                            {link.value}
                            <ExternalLink className="h-3 w-3 opacity-70 transition-transform group-hover:translate-x-0.5" aria-hidden="true" />
                        </span>
                    </a>
                ))}
            </SettingsGroup>

            <p className="text-xs text-(--fg-tertiary)">
                {t('settings.aboutSection.prsWelcome')}
            </p>
        </div>
    );
};
