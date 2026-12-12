import { Suspense, useEffect } from 'react';
import ReactDOM from 'react-dom/client';
import { invoke } from '@tauri-apps/api/core';
import { getCurrentWindow } from '@tauri-apps/api/window';
import App from './App';
import { ErrorBoundary } from './components/ErrorBoundary';
import { ContextMenuProvider } from './components/ui/ContextMenu';
import { LanguageProvider } from './contexts/LanguageContext';
import { StartupBootstrapProvider } from './contexts/StartupBootstrapContext';
import { ThemeProvider } from './contexts/ThemeContext';
import { DisplaySettingsProvider } from './contexts/DisplaySettingsContext';
import './index.css';
import i18n, { i18nReady, normalizeAppLanguage } from './i18n';
import { applyThemeToDocument } from './themes';
import type { BootstrapState } from './types/bootstrap';
import { parseBooleanFlag, readDebugFlag } from './utils/debugFlags';
import { startDebugPerfReporter } from './utils/debugPerf';
import { markStartup } from './utils/startupMarks';

markStartup('first_html');

const FONT_WAIT_CAP_MS = 150;
const CHUNK_PRELOAD_CAP_MS = 200;
const REVEAL_SAFETY_TIMEOUT_MS = 650;

let hasHiddenLoadingScreen = false;
let hasShownWindow = false;
let hasTriggeredPostUiStartup = false;

window.__ZBLADE_DEBUG_FLAGS__ = {
    disableTERMINAL: parseBooleanFlag(import.meta.env.VITE_ZBLADE_DISABLE_TERMINAL),
    disableEDITOR: parseBooleanFlag(import.meta.env.VITE_ZBLADE_DISABLE_EDITOR),
    disableCHAT: parseBooleanFlag(import.meta.env.VITE_ZBLADE_DISABLE_CHAT),
    blankApp: parseBooleanFlag(import.meta.env.VITE_ZBLADE_BLANK_APP),
    disableCoreStateSync: parseBooleanFlag(import.meta.env.VITE_ZBLADE_DISABLE_CORE_STATE_SYNC),
    minimalLayout: parseBooleanFlag(import.meta.env.VITE_ZBLADE_MINIMAL_LAYOUT),
    disableChatHook: parseBooleanFlag(import.meta.env.VITE_ZBLADE_DISABLE_CHAT_HOOK),
    disableGitStatus: parseBooleanFlag(import.meta.env.VITE_ZBLADE_DISABLE_GIT_STATUS),
    disableUncommittedChanges: parseBooleanFlag(import.meta.env.VITE_ZBLADE_DISABLE_UNCOMMITTED_CHANGES),
    disableLayoutEvents: parseBooleanFlag(import.meta.env.VITE_ZBLADE_DISABLE_LAYOUT_EVENTS),
    disableProjectState: parseBooleanFlag(import.meta.env.VITE_ZBLADE_DISABLE_PROJECT_STATE),
    disableWarmup: parseBooleanFlag(import.meta.env.VITE_ZBLADE_DISABLE_WARMUP),
    disableTabManager: parseBooleanFlag(import.meta.env.VITE_ZBLADE_DISABLE_TAB_MANAGER),
    disableActivityBar: parseBooleanFlag(import.meta.env.VITE_ZBLADE_DISABLE_ACTIVITY_BAR),
    disableSidebarOverlay: parseBooleanFlag(import.meta.env.VITE_ZBLADE_DISABLE_SIDEBAR_OVERLAY),
    disableEditorChrome: parseBooleanFlag(import.meta.env.VITE_ZBLADE_DISABLE_EDITOR_CHROME),
    disableChatChrome: parseBooleanFlag(import.meta.env.VITE_ZBLADE_DISABLE_CHAT_CHROME),
    disableEditorWidthObserver: parseBooleanFlag(import.meta.env.VITE_ZBLADE_DISABLE_EDITOR_WIDTH_OBSERVER),
    debugPerf: undefined,
};

function sleep(ms: number): Promise<void> {
    return new Promise((resolve) => window.setTimeout(resolve, ms));
}

// NVIDIA/X11 WebKitGTK recovery (safety net). On NVIDIA/X11 the GPU context can be
// lost after the display sleeps for a long time, leaving a stale/black surface when
// the window is resumed. Forcing a full webview repaint when the window regains
// focus / becomes visible re-paints the layer and recovers the view. Most useful
// when GPU compositing is enabled (ZBLADE_WEBKIT_KEEP_COMPOSITING=1 — see
// src-tauri/src/linux_webkit_workaround.rs); harmless otherwise.
function forceWebviewRepaint() {
    try {
        const root = document.documentElement;
        root.style.opacity = '0.9999';
        requestAnimationFrame(() => {
            requestAnimationFrame(() => {
                root.style.opacity = '';
            });
        });
    } catch {
        // Document not ready / unavailable — nothing to recover.
    }
}

if (typeof window !== 'undefined') {
    window.addEventListener('focus', forceWebviewRepaint);
    window.addEventListener('pageshow', forceWebviewRepaint);
    document.addEventListener('visibilitychange', () => {
        if (document.visibilityState === 'visible') {
            forceWebviewRepaint();
        }
    });
}

function hideLoadingScreen(instant: boolean) {
    if (hasHiddenLoadingScreen) {
        return;
    }

    hasHiddenLoadingScreen = true;
    const loadingScreen = document.getElementById('loading-screen');
    if (!loadingScreen) return;

    if (instant) {
        loadingScreen.remove();
        return;
    }

    loadingScreen.classList.add('loaded');
    const remove = () => loadingScreen.remove();
    loadingScreen.addEventListener('transitionend', remove, { once: true });
    window.setTimeout(remove, 200);
}

async function showMainWindow(safetyTimerId?: number) {
    if (hasShownWindow) {
        if (safetyTimerId !== undefined) {
            window.clearTimeout(safetyTimerId);
        }
        return;
    }
    hasShownWindow = true;
    try {
        await getCurrentWindow().show();
        if (safetyTimerId !== undefined) {
            window.clearTimeout(safetyTimerId);
        }
        markStartup('window_show');
    } catch (err) {
        hasShownWindow = false;
        console.error('[WINDOW] Failed to show main window:', err);
    }
}

function triggerPostUiStartup() {
    if (hasTriggeredPostUiStartup) {
        return;
    }
    hasTriggeredPostUiStartup = true;
    window.setTimeout(() => {
        void invoke('frontend_shell_ready').catch((err) => {
            console.error('[WINDOW] Failed to trigger post-UI startup:', err);
        });
    }, 0);
}

const ShellRevealEffect = ({ safetyTimerId }: { safetyTimerId: number }) => {
    useEffect(() => {
        markStartup('first_react_commit');

        let revealed = false;
        const alreadyVisible = hasShownWindow;

        // NOTE: Do NOT gate reveal solely on requestAnimationFrame — on Linux
        // WebKitGTK an unmapped (`visible: false`) window has no vsync tick, so
        // rAF never fires until `window.show()` is called. Race a short timer
        // against rAF so the window always reveals cleanly on every platform.
        const reveal = () => {
            if (revealed) return;
            revealed = true;
            hideLoadingScreen(!alreadyVisible);
            void showMainWindow(safetyTimerId).then(() => {
                triggerPostUiStartup();
            });
        };

        const rafId = requestAnimationFrame(reveal);
        const timerId = window.setTimeout(reveal, 16);

        return () => {
            revealed = true;
            cancelAnimationFrame(rafId);
            window.clearTimeout(timerId);
        };
    }, [safetyTimerId]);

    return null;
};

const AppWrapper = () => {
    const blankApp = readDebugFlag('blankApp');

    if (blankApp) {
        return (
            <div className="h-screen w-screen bg-(--bg-app) text-(--fg-secondary) flex items-center justify-center">
                Blank app mode enabled
            </div>
        );
    }

    return (
        <Suspense fallback={<div className="h-screen w-screen bg-(--bg-app)" />}>
            <App />
        </Suspense>
    );
};

async function bootApplication() {
    // Safety net: never leave the window hidden if bootstrap or preload stalls.
    const safetyTimerId = window.setTimeout(() => {
        console.warn('[WINDOW] Startup reveal safety ceiling reached');
        void showMainWindow(safetyTimerId);
    }, REVEAL_SAFETY_TIMEOUT_MS);

    try {
        // Kick off atomic Rust bootstrap, ChatPanel chunk, translations, and fonts in parallel.
        const bootstrapPromise: Promise<{ data: BootstrapState | null; error: string | null }> =
            invoke<BootstrapState>('bootstrap_state')
                .then((data) => ({ data, error: null }))
                .catch((err) => ({
                    data: null,
                    error: err instanceof Error ? err.message : String(err),
                }));

        const chatPreloadPromise = import('./chat/rendering/ChatPanel').catch(() => undefined);
        const fontsReadyPromise = typeof document !== 'undefined' && 'fonts' in document
            ? Promise.race([document.fonts.ready, sleep(FONT_WAIT_CAP_MS)])
            : Promise.resolve();

        const { data: bootstrap, error: bootstrapError } = await bootstrapPromise;

        // Merge backend runtime debug flags synchronously before mounting <App />.
        if (bootstrap?.runtime_debug_flags) {
            window.__ZBLADE_DEBUG_FLAGS__ = {
                ...window.__ZBLADE_DEBUG_FLAGS__,
                ...bootstrap.runtime_debug_flags,
            };
            if (bootstrap.runtime_debug_flags.debugPerf === 'true') {
                startDebugPerfReporter();
            }
        }

        // Apply exact theme & language before React's first render so nothing flashes.
        if (bootstrap) {
            applyThemeToDocument(bootstrap.remote_settings.theme);
            markStartup('bootstrap_complete');
        } else if (bootstrapError) {
            console.error('[WINDOW] Bootstrap completed with error:', bootstrapError);
        }

        await i18nReady;
        const configuredLang = bootstrap?.remote_settings.language?.trim();
        if (configuredLang) {
            const nextLang = normalizeAppLanguage(configuredLang);
            if (i18n.resolvedLanguage !== nextLang) {
                await Promise.race([i18n.changeLanguage(nextLang), sleep(150)]).catch(() => undefined);
            }
        }

        // Preload visible core surfaces (ChatPanel + CodeEditor when a file tab is restored)
        // within a tight cap so the first visible frame has no blank Suspense panels.
        const preloadTasks: Promise<unknown>[] = [chatPreloadPromise, fontsReadyPromise];
        const hasRestoredFileTab = Boolean(
            bootstrap?.project_state?.open_tabs?.some((tab) => tab.type === 'file'),
        );
        if (hasRestoredFileTab) {
            preloadTasks.push(import('./components/CodeEditor').catch(() => undefined));
        }
        await Promise.race([Promise.all(preloadTasks), sleep(CHUNK_PRELOAD_CAP_MS)]);

        ReactDOM.createRoot(document.getElementById('root')!).render(
            <StartupBootstrapProvider initialBootstrap={bootstrap} initialError={bootstrapError}>
                <ShellRevealEffect safetyTimerId={safetyTimerId} />
                <ErrorBoundary>
                    <LanguageProvider>
                        <ThemeProvider>
                            <DisplaySettingsProvider>
                                <ContextMenuProvider>
                                    <AppWrapper />
                                </ContextMenuProvider>
                            </DisplaySettingsProvider>
                        </ThemeProvider>
                    </LanguageProvider>
                </ErrorBoundary>
            </StartupBootstrapProvider>
        );
    } catch (err) {
        console.error('[WINDOW] Unhandled startup boot error:', err);
        hideLoadingScreen(true);
        void showMainWindow(safetyTimerId);
    }
}

void bootApplication();
