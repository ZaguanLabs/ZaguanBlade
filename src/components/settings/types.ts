import i18n, { normalizeAppLanguage, type AppLanguage } from '../../i18n';
import { availableThemes, normalizeThemeId } from '../../themes';
import {
    DEFAULT_CHAT_FONT_SIZE,
    DEFAULT_EDITOR_FONT_SIZE,
    MAX_CONTENT_FONT_SIZE,
    MIN_CONTENT_FONT_SIZE,
} from '../../contexts/DisplaySettingsContext';
import type { IntegrationConfig } from '../../types/integrations';
import type { LocalAiConfig, RemoteAiConfig } from '../../types/settings';
import { emptyIntegrationConfig } from '../../utils/integrationSettings';
import type { ProjectPreferences } from '../../utils/projectSettings';

export type SettingsSection =
    | 'integrations'
    | 'configuration'
    | 'account'
    | 'localai'
    | 'storage'
    | 'context'
    | 'privacy'
    | 'editor'
    | 'remote'
    | 'about';

export interface SettingsState extends ProjectPreferences {
    integrationConfig: IntegrationConfig;
    configuration: {
        theme: string;
        markdownView: string;
        language: AppLanguage;
        editorFontSize: number;
        chatFontSize: number;
    };
    account: {
        apiKey: string;
        userId: string;
        email: string;
        tier: string;
    };
    localAi: {
        ollamaEnabled: boolean;
        ollamaUrl: string;
        ollamaCloudEnabled: boolean;
        ollamaCloudApiKey: string;
        openaiCompatEnabled: boolean;
        openaiCompatUrl: string;
        hiddenModels: string[];
    };
    telegramBotToken?: string;
}

export function normalizeOpenAiCompatUrl(url: string): string {
    const trimmed = url.trim().replace(/\/+$/, '');
    return trimmed.replace(/\/v1$/i, '').replace(/\/+$/, '');
}

export const defaultSettings: SettingsState = {
    integrationConfig: emptyIntegrationConfig,
    workspaceIntegrations: { disabled_ids: [] },
    storage: {
        mode: 'local',
        syncMetadata: true,
        cache: {
            enabled: true,
            maxSizeMb: 100,
        },
    },
    context: {
        maxTokens: 8000,
        compression: {
            enabled: true,
            model: 'remote',
        },
    },
    privacy: {
        telemetry: false,
    },
    editor: {},
    skills: {
        config: [],
    },
    configuration: {
        theme: availableThemes[0]?.id ?? 'zaguan-dark',
        markdownView: 'split',
        language: normalizeAppLanguage(i18n.resolvedLanguage || i18n.language),
        editorFontSize: DEFAULT_EDITOR_FONT_SIZE,
        chatFontSize: DEFAULT_CHAT_FONT_SIZE,
    },
    account: {
        apiKey: '',
        userId: '',
        email: '',
        tier: '',
    },
    localAi: {
        ollamaEnabled: false,
        ollamaUrl: 'http://localhost:11434',
        ollamaCloudEnabled: false,
        ollamaCloudApiKey: '',
        openaiCompatEnabled: false,
        openaiCompatUrl: 'http://localhost:8080',
        hiddenModels: [],
    },
    allowGitIgnoredFiles: false, // Default: respect .gitignore
    autoApproveRunCommands: false,
    warmupContextPrefetch: true, // Default: enabled (opt-out)
};

export function backendRemoteToFrontend(backend: RemoteAiConfig): Pick<SettingsState, 'account' | 'configuration' | 'telegramBotToken'> {
    return {
        configuration: {
            theme: normalizeThemeId(backend.theme),
            markdownView: backend.markdown_view || 'split',
            language: normalizeAppLanguage(backend.language || i18n.resolvedLanguage || i18n.language),
            editorFontSize: Math.max(MIN_CONTENT_FONT_SIZE, Math.min(MAX_CONTENT_FONT_SIZE, Math.round(backend.editor_font_size || DEFAULT_EDITOR_FONT_SIZE))),
            chatFontSize: Math.max(MIN_CONTENT_FONT_SIZE, Math.min(MAX_CONTENT_FONT_SIZE, Math.round(backend.chat_font_size || DEFAULT_CHAT_FONT_SIZE))),
        },
        account: {
            apiKey: backend.api_key,
            userId: backend.user_id,
            email: backend.user_email,
            tier: backend.tier,
        },
        ...(backend.telegram_bot_token !== undefined ? { telegramBotToken: backend.telegram_bot_token } : {}),
    };
}

export function backendLocalToFrontend(backend: LocalAiConfig): Pick<SettingsState, 'localAi'> {
    return {
        localAi: {
            ollamaEnabled: backend.ollama_enabled,
            ollamaUrl: backend.ollama_url,
            ollamaCloudEnabled: backend.ollama_cloud_enabled,
            ollamaCloudApiKey: backend.ollama_cloud_api_key,
            openaiCompatEnabled: backend.openai_compat_enabled,
            openaiCompatUrl: normalizeOpenAiCompatUrl(backend.openai_compat_url),
            hiddenModels: backend.hidden_local_models ?? [],
        },
    };
}

export function frontendRemoteToBackend(frontend: SettingsState): RemoteAiConfig {
    return {
        api_key: frontend.account.apiKey,
        user_id: frontend.account.userId,
        user_email: frontend.account.email,
        tier: frontend.account.tier,
        theme: normalizeThemeId(frontend.configuration.theme),
        markdown_view: frontend.configuration.markdownView,
        language: normalizeAppLanguage(frontend.configuration.language),
        editor_font_size: frontend.configuration.editorFontSize,
        chat_font_size: frontend.configuration.chatFontSize,
        ...(frontend.telegramBotToken !== undefined ? { telegram_bot_token: frontend.telegramBotToken } : {}),
    };
}

export function frontendLocalToBackend(frontend: SettingsState): LocalAiConfig {
    return {
        ollama_enabled: frontend.localAi.ollamaEnabled,
        ollama_url: frontend.localAi.ollamaUrl,
        ollama_cloud_enabled: frontend.localAi.ollamaCloudEnabled,
        ollama_cloud_api_key: frontend.localAi.ollamaCloudApiKey,
        openai_compat_enabled: frontend.localAi.openaiCompatEnabled,
        openai_compat_url: normalizeOpenAiCompatUrl(frontend.localAi.openaiCompatUrl),
        hidden_local_models: frontend.localAi.hiddenModels,
    };
}
