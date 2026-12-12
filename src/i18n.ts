import i18n from 'i18next';
import { initReactI18next } from 'react-i18next';
import LanguageDetector from 'i18next-browser-languagedetector';
import HttpBackend from 'i18next-http-backend';

export const supportedAppLanguages = ['en', 'es'] as const;
export type AppLanguage = (typeof supportedAppLanguages)[number];

export const languageI18nKey: Record<AppLanguage, string> = {
    en: 'language.english',
    es: 'language.spanish',
};

declare global {
    interface Window {
        __ZBLADE_INITIAL_LOCALE__?: {
            lang: AppLanguage;
            promise: Promise<Record<string, unknown> | null>;
        };
    }
}

export function normalizeAppLanguage(language?: string | null): AppLanguage {
    const normalized = language?.trim().toLowerCase();
    if (!normalized) {
        return 'en';
    }

    const baseLanguage = normalized.split('-')[0];
    return baseLanguage === 'es' ? 'es' : 'en';
}

function syncDocumentLanguage(language?: string | null) {
    if (typeof document === 'undefined') {
        return;
    }

    document.documentElement.lang = normalizeAppLanguage(language);
}

const initPromise = i18n
    .use(HttpBackend)
    .use(LanguageDetector)
    .use(initReactI18next)
    .init({
        fallbackLng: 'en',
        supportedLngs: supportedAppLanguages,
        load: 'languageOnly', // Load 'en' instead of 'en-US'
        debug: import.meta.env.DEV,
        partialBundledLanguages: true,
        detection: {
            order: ['localStorage', 'navigator', 'htmlTag'],
            caches: ['localStorage'],
        },
        react: {
            useSuspense: false,
        },
        interpolation: {
            escapeValue: false, // React already escapes output — double-escaping breaks content
        },
        backend: {
            loadPath: '/locales/{{lng}}/{{ns}}.json',
        },
    });

/**
 * Resolves once the initial translation bundle is loaded into i18next,
 * preferring the pre-fetched locale kicked off in index.html <head>.
 */
export const i18nReady: Promise<void> = (async () => {
    const preloaded = typeof window !== 'undefined' ? window.__ZBLADE_INITIAL_LOCALE__ : undefined;
    if (preloaded) {
        try {
            const bundle = await preloaded.promise;
            if (bundle) {
                i18n.addResourceBundle(preloaded.lang, 'translation', bundle, true, true);
            }
        } catch {
            // Fall back to HttpBackend init below.
        }
    }
    try {
        await initPromise;
    } catch {
        // Non-browser test environments may not have a fetchable /locales path.
    }
})();

i18n.on('languageChanged', (language) => {
    syncDocumentLanguage(language);
});

syncDocumentLanguage(i18n.resolvedLanguage || i18n.language);

export default i18n;
