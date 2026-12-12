
import React, { useState, useEffect, forwardRef, useImperativeHandle, useCallback, Suspense } from "react";
import { useTranslation } from 'react-i18next';
import { Plus, X, Terminal as TerminalIcon } from "lucide-react";
import { listen } from "@tauri-apps/api/event";
import { BladeDispatcher } from "../services/blade";

const Terminal = React.lazy(() => import("./Terminal").then((module) => ({ default: module.Terminal })));

interface TerminalTab {
    id: string;
    title: string;
    cwd?: string;
    command?: string;
    displayCommand?: string;
    interactive?: boolean;
    externalProcess?: boolean;
    transient?: boolean;
}

interface PersistedTerminalTab {
    id: string;
    title: string;
    cwd?: string;
}

export interface TerminalPaneState {
    terminals: PersistedTerminalTab[];
    activeId: string;
}

export interface TerminalPaneHandle {
    restoreTerminals: (terminals: PersistedTerminalTab[], activeId?: string) => void;
}

interface TerminalPaneProps {
    workspaceRoot?: string | null;
    onStateChange?: (state: TerminalPaneState) => void;
}

export const TerminalPane = forwardRef<TerminalPaneHandle, TerminalPaneProps>(({ workspaceRoot = null, onStateChange }, ref) => {
    const { t } = useTranslation();
    const [terminals, setTerminals] = useState<TerminalTab[]>([]);
    const [activeId, setActiveId] = useState<string>("");

    const getTitleFromCwd = useCallback((path?: string, fallback = t('terminal.title')) => {
        if (!path) return fallback;
        const normalized = path.replace(/[\\/]+$/, "");
        if (!normalized) return fallback;
        const parts = normalized.split(/[\\/]/);
        return parts[parts.length - 1] || fallback;
    }, [t]);

    // Changes inside the pane (including cwd events) do not render Layout.
    // Publish only the fields that can safely be restored next session.
    useEffect(() => {
        if (!onStateChange) return;
        const persisted = terminals
            .filter(term => !term.transient)
            .map(({ id, title, cwd }) => ({ id, title, cwd }));
        onStateChange({
            terminals: persisted,
            activeId: persisted.some(term => term.id === activeId) ? activeId : (persisted[0]?.id || ""),
        });
    }, [terminals, activeId, onStateChange]);

    useImperativeHandle(ref, () => ({
        restoreTerminals: (restoredTerminals: PersistedTerminalTab[], restoredActiveId?: string) => {
            if (restoredTerminals.length > 0) {
                const normalized = restoredTerminals.map((term) =>
                    term.cwd ? { ...term, title: getTitleFromCwd(term.cwd, term.title) } : term
                );
                const nextActive = restoredActiveId && normalized.some(term => term.id === restoredActiveId)
                    ? restoredActiveId
                    : normalized[0].id;
                setTerminals(normalized);
                setActiveId(nextActive);
            } else {
                setTerminals([]);
                setActiveId("");
            }
        },
    }), [getTitleFromCwd]);

    // Set initial terminal cwd/title to workspace root if available
    useEffect(() => {
        if (!workspaceRoot) return;

        setTerminals(prev =>
            prev.map(term =>
                term.cwd
                    ? { ...term, title: getTitleFromCwd(term.cwd, term.title) }
                    : { ...term, cwd: workspaceRoot, title: getTitleFromCwd(workspaceRoot, term.title) }
            )
        );
    }, [workspaceRoot, getTitleFromCwd]);

    // Listen for open-terminal events from other components (e.g., File Explorer)
    useEffect(() => {
        const unlisten = listen<{
            path?: string;
            cwd?: string;
            id?: string;
            title?: string;
            command?: string;
            displayCommand?: string;
            interactive?: boolean;
            externalProcess?: boolean;
            focus?: boolean;
            transient?: boolean;
        }>('open-terminal', (event) => {
            const cwd = event.payload.cwd ?? event.payload.path;
            const id = event.payload.id ?? `term-${Date.now()}`;
            const title = event.payload.title ?? getTitleFromCwd(cwd, t('terminal.title'));
            const focus = event.payload.focus ?? true;
            const interactive = event.payload.interactive ?? true;

            setTerminals(prev => {
                const existingIndex = prev.findIndex((term) => term.id === id);
                const nextTab: TerminalTab = {
                    id,
                    title,
                    cwd,
                    command: event.payload.command,
                    displayCommand: event.payload.displayCommand,
                    interactive,
                    externalProcess: event.payload.externalProcess,
                    transient: event.payload.transient,
                };

                if (existingIndex >= 0) {
                    const next = [...prev];
                    next[existingIndex] = {
                        ...next[existingIndex],
                        ...nextTab,
                        title: nextTab.title || next[existingIndex].title,
                    };
                    return next;
                }

                return [...prev, nextTab];
            });

            if (focus) {
                setActiveId(id);
            }

            console.debug('[TerminalPane] Opening terminal:', { id, cwd, title, hasCommand: !!event.payload.command });
        });

        return () => {
            unlisten.then(fn => fn());
        };
    }, [getTitleFromCwd, t]);

    // Update terminal titles when backend reports cwd changes
    useEffect(() => {
        const unlisten = listen<{ id: string; cwd: string }>('terminal-cwd-changed', (event) => {
            const { id, cwd } = event.payload;
            setTerminals(prev =>
                prev.map(term => {
                    if (term.id !== id) return term;
                    return { ...term, cwd, title: getTitleFromCwd(cwd, term.title) };
                })
            );
        });

        return () => {
            unlisten.then(fn => fn());
        };
    }, [getTitleFromCwd]);

    const addTerminal = async () => {
        const newId = `term-${Date.now()}`;
        const terminalCwd = workspaceRoot || undefined;
        const newTab = {
            id: newId,
            title: getTitleFromCwd(terminalCwd, t('terminal.title')),
            cwd: terminalCwd,
        };
        setTerminals(prev => [...prev, newTab]);
        setActiveId(newId);
    };

    const closeTerminal = (e: React.MouseEvent, id: string) => {
        e.stopPropagation();
        const newTerminals = terminals.filter((t) => t.id !== id);
        setTerminals(newTerminals);

        if (activeId === id) {
            setActiveId(newTerminals[newTerminals.length - 1]?.id || "");
        }

        BladeDispatcher.terminal({
            type: "Kill",
            payload: { id }
        }).catch(console.error);
    };

    const suppressContextMenu = useCallback((e: React.MouseEvent) => {
        e.preventDefault();
        e.stopPropagation();
    }, []);

    return (
        <div className="h-full min-w-0 overflow-hidden flex flex-row bg-(--term-bg)">
            {/* Terminal Area */}
            <div className="flex-1 min-w-0 relative overflow-hidden">
                {terminals.map((term) => (
                    <div
                        key={term.id}
                        className="absolute inset-0 w-full h-full"
                        style={{
                            display: term.id === activeId ? "block" : "none",
                            zIndex: term.id === activeId ? 10 : 0
                        }}
                    >
                        <Suspense fallback={<div className="h-full w-full bg-(--term-bg)" />}>
                            <Terminal id={term.id} cwd={term.cwd} command={term.command} displayCommand={term.displayCommand} interactive={term.interactive} externalProcess={term.externalProcess} />
                        </Suspense>
                    </div>
                ))}
            </div>

            {/* Tabs Sidebar (Right side like VSCode default or requested image) */}
            <div
                className="w-48 bg-(--bg-app) border-l border-(--border-default) shadow-(--shadow-md) flex flex-col"
                onContextMenu={suppressContextMenu}
            >
                <div className="p-2 text-xs font-semibold text-(--fg-tertiary) uppercase tracking-wider flex items-center justify-between">
                    <span>{t('terminal.terminals')}</span>
                    <button type="button" onClick={addTerminal} aria-label={t('terminal.newTerminal')} className="hover:text-(--fg-primary) transition-colors">
                        <Plus className="w-4 h-4" aria-hidden="true" />
                    </button>
                </div>

                <div className="flex-1 overflow-y-auto">
                    {terminals.map((term) => (
                        <div
                            key={term.id}
                            className="group flex items-center justify-between px-3 py-2 text-sm border-l-2 transition-colors"
                            style={{
                                borderLeftColor: activeId === term.id ? 'var(--accent-ai)' : 'transparent',
                                backgroundColor: activeId === term.id
                                    ? 'color-mix(in srgb, var(--accent-ai) 16%, var(--bg-surface))'
                                    : 'transparent',
                                color: activeId === term.id ? 'var(--fg-primary)' : 'var(--fg-secondary)',
                            }}
                        >
                            <button
                                type="button"
                                onClick={() => setActiveId(term.id)}
                                className="flex min-w-0 flex-1 items-center gap-2 truncate text-left"
                            >
                                <TerminalIcon className="w-3.5 h-3.5 opacity-70" aria-hidden="true" />
                                <span className="truncate">{term.title}</span>
                            </button>
                            {terminals.length > 1 && (
                                <button
                                    type="button"
                                    onClick={(e) => closeTerminal(e, term.id)}
                                    aria-label={t('terminal.closeTerminal', { title: term.title })}
                                    className="opacity-0 group-hover:opacity-100 rounded-[calc(var(--panel-radius)*0.35)] p-0.5 transition-colors hover:bg-(--bg-surface-hover)"
                                >
                                    <X className="w-3 h-3" aria-hidden="true" />
                                </button>
                            )}
                        </div>
                    ))}
                </div>
            </div>
        </div>
    );
});
