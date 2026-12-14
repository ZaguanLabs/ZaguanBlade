import assert from 'node:assert/strict';
import { describe, test } from 'node:test';
import {
    getAncestorPaths,
    getBaseName,
    getParentPath,
    getRelativePathSegments,
    isSameOrDescendantPath,
    joinPath,
    pathsMatch,
} from './pathUtils';

describe('pathUtils cross-platform helpers', () => {
    test('handles POSIX and Windows base names and parent paths', () => {
        assert.equal(getBaseName('/repo/src/app.ts'), 'app.ts');
        assert.equal(getParentPath('/repo/src/app.ts'), '/repo/src');
        assert.equal(getParentPath('/app.ts'), '/');

        assert.equal(getBaseName('C:\\repo\\src\\app.ts'), 'app.ts');
        assert.equal(getParentPath('C:\\repo\\src\\app.ts'), 'C:\\repo\\src');
        assert.equal(getParentPath('C:\\app.ts'), 'C:\\');
        assert.equal(getParentPath('C:\\'), 'C:\\');
    });

    test('joins paths using parent separator without double slashes', () => {
        assert.equal(joinPath('/repo/src', 'new.ts'), '/repo/src/new.ts');
        assert.equal(joinPath('/', 'new.ts'), '/new.ts');
        assert.equal(joinPath('C:\\repo\\src', 'new.ts'), 'C:\\repo\\src\\new.ts');
        assert.equal(joinPath('C:\\', 'new.ts'), 'C:\\new.ts');
    });

    test('computes ancestor paths for both POSIX and Windows paths', () => {
        assert.deepEqual(getAncestorPaths('/repo/src/components/App.tsx'), [
            '/',
            '/repo',
            '/repo/src',
            '/repo/src/components',
        ]);
        assert.deepEqual(getAncestorPaths('C:\\repo\\src\\App.tsx'), [
            'C:\\',
            'C:\\repo',
            'C:\\repo\\src',
        ]);
    });

    test('checks descendant paths across separators without false prefix matches', () => {
        assert.equal(isSameOrDescendantPath('/repo/src/a.ts', '/repo/src'), true);
        assert.equal(isSameOrDescendantPath('/repo/src2/a.ts', '/repo/src'), false);
        assert.equal(isSameOrDescendantPath('C:\\repo\\src\\a.ts', 'C:\\repo\\src'), true);
        assert.equal(isSameOrDescendantPath('C:\\repo\\src2\\a.ts', 'C:\\repo\\src'), false);
    });

    test('pathsMatch enforces segment boundaries', () => {
        assert.equal(pathsMatch('/repo/src/myapp.ts', 'myapp.ts'), true);
        assert.equal(pathsMatch('/repo/src/myapp.ts', 'src/myapp.ts'), true);
        assert.equal(pathsMatch('/repo/src/myapp.ts', 'app.ts'), false);
        assert.equal(pathsMatch('C:\\repo\\src\\myapp.ts', 'src/myapp.ts'), true);
        assert.equal(pathsMatch('C:\\repo\\src\\myapp.ts', 'app.ts'), false);
    });

    test('computes relative breadcrumb segments for POSIX and Windows paths', () => {
        assert.deepEqual(getRelativePathSegments('/repo/src/App.tsx', '/repo'), ['src', 'App.tsx']);
        assert.deepEqual(getRelativePathSegments('C:\\repo\\src\\App.tsx', 'C:\\repo'), ['src', 'App.tsx']);
        assert.deepEqual(getRelativePathSegments('/repo2/src/App.tsx', '/repo'), ['repo2', 'src', 'App.tsx']);
    });
});
