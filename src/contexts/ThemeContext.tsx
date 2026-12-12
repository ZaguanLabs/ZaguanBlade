import React, { createContext, useCallback, useContext, useEffect, useLayoutEffect, useMemo, useState } from 'react';
import { invoke } from '@tauri-apps/api/core';
import { useOptionalStartupBootstrap } from './StartupBootstrapContext';
import { listenSafe } from '../services/tauriEvents';
import type { RemoteAiConfig } from '../types/settings';
import { applyThemeToDocument, availableThemes, defaultThemeId, getThemeById, normalizeThemeId, readCachedThemeId } from '../themes';

interface ThemeContextValue {
    availableThemes: typeof availableThemes;
    currentTheme: ReturnType<typeof getThemeById>;
    themeId: string;
    setThemeId: (themeId: string) => void;
}

const ThemeContext = createContext<ThemeContextValue | null>(null);

export const ThemeProvider: React.FC<React.PropsWithChildren> = ({ children }) => {
    const bootstrapContext = useOptionalStartupBootstrap();
    const bootstrap = bootstrapContext?.bootstrap ?? null;
    const isBootstrapLoading = bootstrapContext?.isLoading ?? false;
    const [themeId, setThemeIdState] = useState(() =>
        bootstrap ? normalizeThemeId(bootstrap.remote_settings.theme) : readCachedThemeId()
    );

    useEffect(() => {
        if (bootstrap) {
            setThemeIdState(normalizeThemeId(bootstrap.remote_settings.theme));
            return;
        }
        if (isBootstrapLoading) {
            return;
        }

        let mounted = true;
        void invoke<RemoteAiConfig>('get_remote_ai_settings')
            .then((settings) => {
                if (mounted) {
                    setThemeIdState(normalizeThemeId(settings.theme));
                }
            })
            .catch((error) => {
                console.error('[Theme] Failed to load theme settings:', error);
                if (mounted) {
                    setThemeIdState(defaultThemeId);
                }
            });

        return () => {
            mounted = false;
        };
    }, [bootstrap, isBootstrapLoading]);

    useEffect(() => {
        let mounted = true;
        const unlisten = listenSafe('theme-changed', () => {
            void invoke<RemoteAiConfig>('get_remote_ai_settings')
                .then((settings) => {
                    if (mounted) {
                        setThemeIdState(normalizeThemeId(settings.theme));
                    }
                })
                .catch((error) => {
                    console.error('[Theme] Failed to load theme settings:', error);
                });
        });
        return () => {
            mounted = false;
            unlisten();
        };
    }, []);

    // Use useLayoutEffect so the document CSS variables are updated synchronously
    // before the browser paints and before any child passive effects (e.g. the
    // Terminal component reading getComputedStyle) run. With useEffect, child
    // effects fire before parent effects, so the Terminal would read stale theme
    // tokens on theme change.
    useLayoutEffect(() => {
        applyThemeToDocument(themeId);
    }, [themeId]);

    const setThemeId = useCallback((nextThemeId: string) => {
        setThemeIdState(normalizeThemeId(nextThemeId));
    }, []);

    const value = useMemo<ThemeContextValue>(() => ({
        availableThemes,
        currentTheme: getThemeById(themeId),
        themeId,
        setThemeId,
    }), [setThemeId, themeId]);

    return <ThemeContext.Provider value={value}>{children}</ThemeContext.Provider>;
};

export function useTheme() {
    const context = useContext(ThemeContext);
    if (!context) {
        throw new Error('useTheme must be used within a ThemeProvider');
    }
    return context;
}

export function useOptionalTheme() {
    return useContext(ThemeContext);
}
