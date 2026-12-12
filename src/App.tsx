import { useEffect } from 'react';
import { listen } from '@tauri-apps/api/event';
import { AppLayout } from './components/Layout';
import { initNotifications, notifyFileChanges } from './utils/notifications';
import { useCoreStateSync } from './hooks/useCoreStateSync';
import { scheduleDeferredInit } from './utils/deferredInit';
import { readDebugFlag } from './utils/debugFlags';

/**
 * Isolated observer component so coreState updates do not re-render `<AppLayout />`.
 */
function CoreStateSyncObserver() {
    const { coreState, error } = useCoreStateSync();

    useEffect(() => {
        if (coreState) {
            console.debug('[App] Core state recovered:', {
                workspace: coreState.workspace.path,
                activeFile: coreState.editor.active_file,
                openFiles: coreState.editor.open_files.length,
                capabilities: coreState.protocol.capabilities.length,
            });
        }
        if (error) {
            console.error('[App] Core state recovery failed:', error);
        }
    }, [coreState, error]);

    return null;
}

function useFileChangeNotifications() {
    useEffect(() => {
        initNotifications();

        let disposed = false;
        let unlistenFileChanges: (() => void) | undefined;
        const controller = new AbortController();

        const handle = scheduleDeferredInit(async () => {
            const unlisten = await listen<{ count: number; paths: string[] }>(
                'file-changes-detected',
                async (event) => {
                    const fileNames = event.payload.paths.map(
                        (p) => p.split('/').pop() || p
                    );
                    await notifyFileChanges(event.payload.count, fileNames);
                }
            );

            if (disposed || controller.signal.aborted) {
                unlisten();
                return;
            }
            unlistenFileChanges = unlisten;
        }, {
            label: 'file-change-notifications',
            priority: 'idle',
            signal: controller.signal,
        });

        return () => {
            disposed = true;
            controller.abort();
            handle.cancel();
            unlistenFileChanges?.();
        };
    }, []);
}

export default function App() {
    const disableCoreStateSync = readDebugFlag('disableCoreStateSync');
    useFileChangeNotifications();

    return (
        <>
            {!disableCoreStateSync && <CoreStateSyncObserver />}
            <AppLayout />
        </>
    );
}
