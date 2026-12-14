import { useEffect, useState, useSyncExternalStore } from 'react';
import { invoke } from '@tauri-apps/api/core';
import type { IndexHealthSnapshot } from '../types/blade';

export interface SymbolsIndexStatus {
    workspace: { workspace_id: string; generation: string };
    enabled: boolean;
    health: IndexHealthSnapshot;
}
let available = false;
const listeners = new Set<() => void>();
function publish(value: boolean) {
    if (available === value) return;
    available = value;
    for (const listener of listeners) listener();
}
function subscribe(listener: () => void) {
    listeners.add(listener);
    return () => { listeners.delete(listener); };
}
export function useSymbolsIndexAvailable(): boolean {
    return useSyncExternalStore(subscribe, () => available, () => false);
}

const ACTIVE_POLL_INTERVAL_MS = 1000;
const IDLE_POLL_INTERVAL_MS = 5000;

function isIndexStatusActive(status: SymbolsIndexStatus | null): boolean {
    if (!status || !status.enabled) return false;
    const h = status.health;
    return h.status === 'checking'
        || h.status === 'indexing'
        || h.status === 'stopping'
        || Boolean(h.current_file)
        || h.queued_files > 0
        || h.active_workers > 0;
}

/** Polls sequentially. Workspace changes invalidate both late responses and the
 * inspector immediately. Reading status never initializes the symbol database. */
export function useSymbolsIndexStatus(workspacePath?: string | null, publishAvailability = false) {
    const [status, setStatus] = useState<SymbolsIndexStatus | null>(null);
    const [failed, setFailed] = useState(false);
    useEffect(() => {
        let disposed = false;
        let timer: ReturnType<typeof setTimeout> | undefined;
        let lastSerialized: string | null = null;
        let lastFailed = false;
        setStatus(null); setFailed(false);
        if (publishAvailability) publish(false);
        if (!workspacePath) return;

        const scheduleNext = (delayMs: number) => {
            if (disposed) return;
            clearTimeout(timer);
            timer = setTimeout(() => void poll(), delayMs);
        };

        const poll = async () => {
            if (disposed) return;
            if (typeof document !== 'undefined' && document.hidden) {
                scheduleNext(IDLE_POLL_INTERVAL_MS);
                return;
            }
            let nextDelay = IDLE_POLL_INTERVAL_MS;
            try {
                const next = await invoke<SymbolsIndexStatus>('get_symbols_index_status', { workspacePath });
                if (disposed) return;
                const serialized = JSON.stringify(next);
                if (serialized !== lastSerialized) {
                    lastSerialized = serialized;
                    setStatus(next);
                }
                if (lastFailed) {
                    lastFailed = false;
                    setFailed(false);
                }
                if (publishAvailability) publish(next.enabled && next.health.status !== 'stopping');
                nextDelay = isIndexStatusActive(next) ? ACTIVE_POLL_INTERVAL_MS : IDLE_POLL_INTERVAL_MS;
            } catch {
                if (disposed) return;
                if (lastSerialized !== null) {
                    lastSerialized = null;
                    setStatus(null);
                }
                if (!lastFailed) {
                    lastFailed = true;
                    setFailed(true);
                }
                if (publishAvailability) publish(false);
            }
            scheduleNext(nextDelay);
        };

        const handleVisibilityChange = () => {
            if (!disposed && !document.hidden) {
                scheduleNext(0);
            }
        };

        if (typeof document !== 'undefined') {
            document.addEventListener('visibilitychange', handleVisibilityChange);
        }
        void poll();
        return () => {
            disposed = true;
            clearTimeout(timer);
            if (typeof document !== 'undefined') {
                document.removeEventListener('visibilitychange', handleVisibilityChange);
            }
            if (publishAvailability) publish(false);
        };
    }, [workspacePath, publishAvailability]);
    return { status, failed };
}
