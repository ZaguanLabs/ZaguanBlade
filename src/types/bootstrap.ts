import type { CoreStateSnapshot, FeatureFlagsSnapshot } from './coreState';
import type { RemoteAiConfig } from './settings';
import type { ProjectState } from '../hooks/useProjectState';

export interface BootstrapState {
    core_state: CoreStateSnapshot;
    feature_flags: FeatureFlagsSnapshot;
    remote_settings: RemoteAiConfig;
    user_id: string | null;
    has_zblade_directory: boolean | null;
    runtime_debug_flags: Record<string, string>;
    project_state: ProjectState | null;
    auto_approve_run_commands: boolean;
}
