import assert from 'node:assert/strict';
import { readdirSync, readFileSync } from 'node:fs';
import { join } from 'node:path';
import { test } from 'node:test';
import en from '../../public/locales/en/translation.json';
import es from '../../public/locales/es/translation.json';

type Tree = { [key: string]: string | Tree };

function leaves(tree: Tree, prefix = ''): Map<string, string> {
    const out = new Map<string, string>();
    for (const [key, value] of Object.entries(tree)) {
        const path = prefix ? `${prefix}.${key}` : key;
        if (typeof value === 'string') out.set(path, value);
        else for (const [child, text] of leaves(value, path)) out.set(child, text);
    }
    return out;
}

const placeholders = (text: string) => [...text.matchAll(/\{\{\s*(\w+)\s*\}\}/g)].map(match => match[1]).sort();

const english = leaves(en as Tree);
const spanish = leaves(es as Tree);

test('English and Spanish have the same keys', () => {
    assert.deepEqual([...english.keys()].filter(key => !spanish.has(key)), [], 'missing in es');
    assert.deepEqual([...spanish.keys()].filter(key => !english.has(key)), [], 'missing in en');
});

test('every translation is filled in and keeps its placeholders', () => {
    for (const [key, text] of english) {
        const other = spanish.get(key) ?? '';
        assert.ok(text.trim() && other.trim(), `${key} is empty`);
        // A singular may spell its count out ("one block") in either language.
        const compared = (value: string) => placeholders(value).filter(name => !(key.endsWith('_one') && name === 'count'));
        assert.deepEqual(compared(other), compared(text), key);
        for (const [language, value] of [['en', text], ['es', other]] as const) {
            // i18next interpolates only {{name}}; a single-brace name is shown as typed.
            assert.ok(!/(^|[^{])\{\w+\}(?!\})/.test(value), `${language} ${key} uses {name} instead of {{name}}`);
        }
    }
});

function walkSourceFiles(dir: string): string[] {
    const files: string[] = [];
    for (const entry of readdirSync(dir, { withFileTypes: true })) {
        const full = join(dir, entry.name);
        if (entry.isDirectory()) {
            files.push(...walkSourceFiles(full));
        } else if ((entry.name.endsWith('.ts') || entry.name.endsWith('.tsx')) && !entry.name.endsWith('.test.ts')) {
            files.push(full);
        }
    }
    return files;
}

test('every static t(...) key in src exists in both English and Spanish locales', () => {
    const srcDir = join(process.cwd(), 'src');
    const missingEn: string[] = [];
    const missingEs: string[] = [];
    const keyPattern = /\bt\(\s*['"]([A-Za-z0-9_.-]+)['"]/g;
    const seen = new Set<string>();

    for (const file of walkSourceFiles(srcDir)) {
        const content = readFileSync(file, 'utf8');
        for (const match of content.matchAll(keyPattern)) {
            const key = match[1];
            if (seen.has(key)) continue;
            seen.add(key);
            const hasEn = english.has(key) || english.has(`${key}_one`) || english.has(`${key}_other`);
            const hasEs = spanish.has(key) || spanish.has(`${key}_one`) || spanish.has(`${key}_other`);
            if (!hasEn) missingEn.push(key);
            if (!hasEs) missingEs.push(key);
        }
    }

    assert.deepEqual(missingEn.sort(), [], 'static t() keys missing from en/translation.json');
    assert.deepEqual(missingEs.sort(), [], 'static t() keys missing from es/translation.json');
});
