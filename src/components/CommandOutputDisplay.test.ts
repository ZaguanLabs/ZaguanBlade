import assert from 'node:assert/strict';
import { describe, it } from 'node:test';
import { stripAllAnsi } from './CommandOutputDisplay';

describe('stripAllAnsi', () => {
    it('preserves bracketed dynamic route segments in command output', () => {
        const input = [
            'Import trace:',
            '  Server Component:',
            '    ./src/components/dashboard-shell.tsx',
            '    ./src/app/(app)/dashboard/[businessSlug]/page.tsx',
            '    at ignore-listed frames',
            ' ELIFECYCLE  Command failed with exit code 1.',
        ].join('\n');

        assert.equal(stripAllAnsi(input), input);
    });

    it('strips orphaned ANSI fragments while keeping plain text intact', () => {
        assert.equal(stripAllAnsi('Error: [38;5;196mboom[0m'), 'Error: boom');
        assert.equal(stripAllAnsi('route [slug] is valid'), 'route [slug] is valid');
        assert.equal(stripAllAnsi('[[32mPASS[0m] test suite'), '[PASS] test suite');
    });

    it('preserves bracketed durations and numeric tokens like [12ms] and [5s]', () => {
        assert.equal(stripAllAnsi('(pass) suite [12ms]'), '(pass) suite [12ms]');
        assert.equal(stripAllAnsi('finished in [5s] and [3m] and [2h]'), 'finished in [5s] and [3m] and [2h]');
        assert.equal(stripAllAnsi('\x1b[32m(pass)\x1b[0m suite [120ms]'), '(pass) suite [120ms]');
    });
});
