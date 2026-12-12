import React, { createContext, startTransition, useCallback, useContext, useEffect, useMemo, useState } from 'react';
import { invoke } from '@tauri-apps/api/core';
import { listenSafe } from '../services/tauriEvents';
import type { BootstrapState } from '../types/bootstrap';
import type { RemoteAiConfig } from '../types/settings';

interface StartupBootstrapContextValue {
    bootstrap: BootstrapState | null;
    isLoading: boolean;
    error: string | null;
    refresh: () => Promise<BootstrapState | null>;
}

interface StartupBootstrapProviderProps extends React.PropsWithChildren {
    initialBootstrap?: BootstrapState | null;
    initialError?: string | null;
}

const StartupBootstrapContext = createContext<StartupBootstrapContextValue | null>(null);

export const StartupBootstrapProvider: React.FC<StartupBootstrapProviderProps> = ({
    children,
    initialBootstrap,
    initialError = null,
}) => {
    const hasInitial = initialBootstrap !== undefined;
    const [bootstrap, setBootstrap] = useState<BootstrapState | null>(initialBootstrap ?? null);
    const [isLoading, setIsLoading] = useState(!hasInitial);
    const [error, setError] = useState<string | null>(initialError);

    const refresh = useCallback(async () => {
        setIsLoading(true);
        setError(null);

        try {
            const nextBootstrap = await invoke<BootstrapState>('bootstrap_state');
            startTransition(() => {
                setBootstrap(nextBootstrap);
            });
            return nextBootstrap;
        } catch (err) {
            const message = err instanceof Error ? err.message : String(err);
            setError(message);
            return null;
        } finally {
            setIsLoading(false);
        }
    }, []);

    useEffect(() => {
        if (hasInitial) {
            return;
        }
        void refresh();
    }, [hasInitial, refresh]);

    useEffect(() => {
        let mounted = true;
        const unlisten = listenSafe('remote-settings-changed', () => {
            void invoke<RemoteAiConfig>('get_remote_ai_settings')
                .then((remoteSettings) => {
                    if (!mounted) return;
                    setBootstrap((prev) => (prev ? { ...prev, remote_settings: remoteSettings } : prev));
                })
                .catch(() => {
                    // Best-effort refresh; individual providers also handle reloads.
                });
        });
        return () => {
            mounted = false;
            unlisten();
        };
    }, []);

    const value = useMemo<StartupBootstrapContextValue>(() => ({
        bootstrap,
        isLoading,
        error,
        refresh,
    }), [bootstrap, error, isLoading, refresh]);

    return (
        <StartupBootstrapContext.Provider value={value}>
            {children}
        </StartupBootstrapContext.Provider>
    );
};

export function useStartupBootstrap() {
    const context = useContext(StartupBootstrapContext);
    if (!context) {
        throw new Error('useStartupBootstrap must be used within a StartupBootstrapProvider');
    }
    return context;
}

export function useOptionalStartupBootstrap() {
    return useContext(StartupBootstrapContext);
}
