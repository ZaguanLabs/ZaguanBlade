import { listen, type EventCallback, type UnlistenFn } from '@tauri-apps/api/event';

/**
 * Subscribe to a Tauri event safely across React effect mount/unmount cycles.
 *
 * Returns a synchronous cleanup function. If cleanup runs before `listen()`
 * resolves, the resolved unlisten handle is invoked immediately so no listener
 * is ever leaked.
 */
export function listenSafe<T = unknown>(
    event: string,
    handler: EventCallback<T>,
    onError?: (error: unknown) => void,
): () => void {
    let disposed = false;
    let unlisten: UnlistenFn | null = null;

    void listen<T>(event, (payload) => {
        if (!disposed) {
            handler(payload);
        }
    })
        .then((fn) => {
            if (disposed) {
                fn();
            } else {
                unlisten = fn;
            }
        })
        .catch((error) => {
            if (onError) {
                onError(error);
            } else {
                console.error(`[tauriEvents] Failed to listen to "${event}":`, error);
            }
        });

    return () => {
        disposed = true;
        if (unlisten) {
            const fn = unlisten;
            unlisten = null;
            fn();
        }
    };
}
