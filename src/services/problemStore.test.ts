import assert from 'node:assert/strict';
import { beforeEach, describe, test } from 'node:test';
import {
    flushPendingTerminalDiagnostics,
    getActiveDiagnostics,
    getTrackedTerminalBufferCount,
    ingestTerminalOutput,
    recordZlpDiagnostics,
    releaseTerminalBuffer,
    resetProblemStore,
} from './problemStore';

describe('problemStore', () => {
    beforeEach(() => {
        resetProblemStore();
    });

    test('parses diagnostics split across terminal chunks and releases buffers on exit', () => {
        ingestTerminalOutput('term-1', 'src/app.ts(12,4): ');
        assert.equal(getTrackedTerminalBufferCount(), 1);
        assert.equal(getActiveDiagnostics(null, []).length, 0);

        ingestTerminalOutput('term-1', 'error TS2322: Type string is not assignable\n', true);
        const diagnostics = getActiveDiagnostics(null, []);
        assert.equal(diagnostics.length, 1);
        assert.equal(diagnostics[0].file, 'src/app.ts');
        assert.equal(diagnostics[0].line, 12);
        assert.equal(diagnostics[0].column, 4);
        assert.equal(diagnostics[0].source, 'typescript');

        ingestTerminalOutput('term-1', 'trailing partial line without newline');
        assert.ok(getTrackedTerminalBufferCount() > 0);

        releaseTerminalBuffer('term-1');
        assert.equal(getTrackedTerminalBufferCount(), 0);
    });

    test('filters zlp/* diagnostics for closed files while keeping terminal errors', () => {
        recordZlpDiagnostics('/repo/src/closed.ts', [
            {
                message: 'Unused variable',
                severity: 'error',
                source: 'tsc',
                code: 'TS6133',
                range: {
                    start: { line: 4, column: 2 },
                    end: { line: 4, column: 10 },
                },
            },
        ]);

        assert.equal(getActiveDiagnostics('/repo/src/other.ts', ['/repo/src/other.ts']).length, 0);
        assert.equal(getActiveDiagnostics('/repo/src/closed.ts', ['/repo/src/closed.ts']).length, 1);

        ingestTerminalOutput('term-2', 'src/build.ts(1,1): error TS1005: Expected ;\n');
        flushPendingTerminalDiagnostics();
        const active = getActiveDiagnostics('/repo/src/other.ts', ['/repo/src/other.ts']);
        assert.equal(active.length, 1);
        assert.equal(active[0].file, 'src/build.ts');
    });

    test('enforces MAX_DIAGNOSTICS cap in recordZlpDiagnostics', () => {
        const manyErrors = Array.from({ length: 120 }, (_, index) => ({
            message: `Error #${index}`,
            severity: 'error' as const,
            source: 'eslint',
            range: {
                start: { line: index, column: 0 },
                end: { line: index, column: 1 },
            },
        }));

        recordZlpDiagnostics('/repo/src/large.ts', manyErrors);
        const active = getActiveDiagnostics('/repo/src/large.ts', ['/repo/src/large.ts'], 200);
        assert.ok(active.length <= 80);
    });
});
