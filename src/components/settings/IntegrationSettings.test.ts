import assert from 'node:assert/strict';
import { test } from 'node:test';
import { createElement } from 'react';
import { renderToStaticMarkup } from 'react-dom/server';
import { createInstance } from 'i18next';
import { I18nextProvider } from 'react-i18next';
import en from '../../../public/locales/en/translation.json';
import es from '../../../public/locales/es/translation.json';
import { IntegrationSettings } from './IntegrationSettings';
import type { IntegrationConfig } from '../../types/integrations';
import { newIntegrationProcess } from '../../utils/integrationSettings';

for (const [language, translation] of Object.entries({ en, es })) {
    test(`integration forms render translated and accessible controls in ${language}`, async () => {
        const i18n = createInstance();
        await i18n.init({ lng: language, resources: { [language]: { translation } }, interpolation: { escapeValue: false } });
        const config: IntegrationConfig = { schema_version: 1, entries: [
            { id: 'server', name: 'Bit Lantern', enabled: false, connection: { protocol: 'mcp', transport: { type: 'stdio', process: newIntegrationProcess('bitlantern', ['mcp', 'path with spaces']) } } },
            { id: 'agent', name: 'Agent', enabled: false, connection: { protocol: 'acp', process: { ...newIntegrationProcess('agent'), env: { API_KEY: { kind: 'secret', name: 'provider-key' } } }, mcp_servers: ['server'] } },
        ] };
        const html = renderToStaticMarkup(createElement(I18nextProvider, { i18n }, createElement(IntegrationSettings, { config, onChange: () => {} })));
        assert.ok(html.includes(translation.settings.integrations.notConnected));
        assert.ok(html.includes(translation.settings.integrations.description));
        assert.ok(html.includes('value="bitlantern"'));
        assert.ok(html.includes('value="path with spaces"'));
        assert.ok(html.includes(`aria-label="${i18n.t('settings.integrations.argumentNumber', { number: 1 })}"`));
        assert.ok(html.includes('type="checkbox" checked=""'));
        assert.equal(html.split(`<input type="checkbox"/>${translation.settings.integrations.enabled}</label>`).length - 1, 2);
        assert.ok(html.includes('type="password"'));
        assert.ok(html.includes(translation.settings.integrations.test.button));
        assert.ok(html.includes(translation.settings.integrations.environment.credentials));
        assert.ok(html.includes(translation.settings.integrations.index.title));
        assert.ok(html.includes(translation.settings.integrations.index.globalDefault));
        assert.ok(!html.includes('settings.integrations.'));
        const off = renderToStaticMarkup(createElement(I18nextProvider, { i18n }, createElement(IntegrationSettings, {
            config: { ...config, mcp_enabled: false, acp_enabled: false }, onChange: () => {}, canTest: true, revision: 'r', workspacePath: '/w',
        })));
        assert.ok(off.includes(translation.settings.integrations.rollout.mcpDisabled));
        assert.ok(off.includes(translation.settings.integrations.rollout.acpDisabled));
        assert.ok(off.includes('value="bitlantern"'), 'switching off preserves editable definitions');
        assert.ok(/<button[^>]*disabled=""[^>]*>/.test(off));

    });
}
