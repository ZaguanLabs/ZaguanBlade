import React, { useEffect } from 'react';
import { invoke } from '@tauri-apps/api/core';
import i18n, { normalizeAppLanguage } from '../i18n';
import { useOptionalStartupBootstrap } from './StartupBootstrapContext';
import { listenSafe } from '../services/tauriEvents';
import type { RemoteAiConfig } from '../types/settings';

function applyConfiguredLanguage(settings: RemoteAiConfig) {
    const configuredLanguage = settings.language?.trim();
    if (!configuredLanguage) {
        return;
    }

    const nextLanguage = normalizeAppLanguage(configuredLanguage);
    if (i18n.resolvedLanguage !== nextLanguage) {
        void i18n.changeLanguage(nextLanguage);
    }
}

export const LanguageProvider: React.FC<React.PropsWithChildren> = ({ children }) => {
    const bootstrapContext = useOptionalStartupBootstrap();
    const bootstrap = bootstrapContext?.bootstrap ?? null;
    const isBootstrapLoading = bootstrapContext?.isLoading ?? false;

    useEffect(() => {
        if (bootstrap) {
            applyConfiguredLanguage(bootstrap.remote_settings);
            return;
        }
        if (isBootstrapLoading) {
            return;
        }

        let mounted = true;
        void invoke<RemoteAiConfig>('get_remote_ai_settings')
            .then((settings) => {
                if (mounted) {
                    applyConfiguredLanguage(settings);
                }
            })
            .catch((error) => {
                console.error('[Language] Failed to load language settings:', error);
            });

        return () => {
            mounted = false;
        };
    }, [bootstrap, isBootstrapLoading]);

    useEffect(() => {
        let mounted = true;
        const unlisten = listenSafe('remote-settings-changed', () => {
            void invoke<RemoteAiConfig>('get_remote_ai_settings')
                .then((settings) => {
                    if (mounted) {
                        applyConfiguredLanguage(settings);
                    }
                })
                .catch((error) => {
                    console.error('[Language] Failed to load language settings:', error);
                });
        });
        return () => {
            mounted = false;
            unlisten();
        };
    }, []);

    return <>{children}</>;
};
