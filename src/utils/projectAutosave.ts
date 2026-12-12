import type { ProjectState } from '../hooks/useProjectState';

interface Snapshot {
    state: ProjectState;
    signature: string;
}

// Project files also contain backend-owned fields, including pending AI edits.
// Compare only the layout fields the frontend sends back.
function signature(state: ProjectState): string {
    return JSON.stringify({
        project_path: state.project_path,
        active_file: state.active_file,
        open_tabs: state.open_tabs,
        selected_model_id: state.selected_model_id,
        terminals: state.terminals,
        active_terminal_id: state.active_terminal_id,
        terminal_height: state.terminal_height,
        chat_panel_width: state.chat_panel_width,
        explorer_width: state.explorer_width,
    });
}

/** One writer per loaded workspace. Only a different snapshot resets the debounce. */
export class ProjectAutosave {
    private saved: string | null;
    private pending: Snapshot | null = null;
    private timer?: ReturnType<typeof setTimeout>;
    private writing?: Promise<void>;

    constructor(
        readonly projectPath: string,
        initial: ProjectState | null,
        private readonly persist: (state: ProjectState) => Promise<void>,
        private readonly delayMs = 1000,
    ) {
        this.saved = initial ? signature(initial) : null;
    }

    observe(state: ProjectState) {
        if (state.project_path !== this.projectPath) return;
        const next = signature(state);
        if (this.pending?.signature === next && (this.timer !== undefined || this.writing)) return;

        this.cancelPending();
        // Reverting to the saved value while a write is in flight still needs
        // a follow-up write if that older snapshot succeeds.
        if (!this.writing && next === this.saved) return;
        this.pending = { state, signature: next };
        this.timer = setTimeout(() => {
            this.timer = undefined;
            void this.writePending();
        }, this.delayMs);
    }

    cancelPending() {
        clearTimeout(this.timer);
        this.timer = undefined;
        this.pending = null;
    }

    async flush(): Promise<void> {
        // A project switch must include edits made while waiting for disk I/O.
        do {
            clearTimeout(this.timer);
            this.timer = undefined;
            await this.writePending();
        } while (this.timer !== undefined || this.writing);
    }

    private async writePending(): Promise<void> {
        while (this.writing) await this.writing;
        // A newer change may have started its own debounce during the wait.
        if (this.timer !== undefined || !this.pending) return;
        const snapshot = this.pending;
        if (snapshot.signature === this.saved) {
            this.pending = null;
            return;
        }
        this.writing = this.persist(snapshot.state)
            .then(() => {
                this.saved = snapshot.signature;
                if (this.pending === snapshot) this.pending = null;
            })
            .catch(error => {
                console.error('[ProjectState] Failed to save state:', error);
            })
            .finally(() => {
                this.writing = undefined;
            });
        await this.writing;
    }
}
