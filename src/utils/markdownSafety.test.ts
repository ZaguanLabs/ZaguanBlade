import assert from 'node:assert/strict';
import { test } from 'node:test';
import { classifyMarkdownHref, isSafeMarkdownImageSrc } from './markdownSafety';

test('isSafeMarkdownImageSrc blocks remote, protocol-relative, file, and SVG data URLs', () => {
    for (const blocked of [
        undefined,
        '',
        'https://evil.example/pixel.png?secret=123',
        'http://127.0.0.1:8080/internal',
        '//evil.example/tracker.png',
        'file:///etc/passwd',
        'javascript:alert(1)',
        'data:image/svg+xml;base64,PHN2Zz48L3N2Zz4=',
        'data:text/html;base64,PHNjcmlwdD4=',
    ]) {
        assert.equal(isSafeMarkdownImageSrc(blocked), false, `expected blocked: ${String(blocked)}`);
    }

    for (const allowed of [
        'data:image/png;base64,iVBORw0KGgo=',
        'data:image/jpeg;base64,/9j/4AAQ',
        'blob:tauri://localhost/abc-123',
        '/assets/diagram.png',
    ]) {
        assert.equal(isSafeMarkdownImageSrc(allowed), true, `expected allowed: ${allowed}`);
    }
});

test('classifyMarkdownHref allows only anchors and http/https/mailto external links', () => {
    assert.deepEqual(classifyMarkdownHref('#section-1'), { kind: 'anchor', url: '#section-1' });
    assert.deepEqual(classifyMarkdownHref('https://zaguanai.com/docs'), {
        kind: 'external',
        url: 'https://zaguanai.com/docs',
    });
    assert.deepEqual(classifyMarkdownHref('mailto:support@zaguanai.com'), {
        kind: 'external',
        url: 'mailto:support@zaguanai.com',
    });

    for (const blocked of [
        undefined,
        '',
        'javascript:alert(1)',
        'file:///etc/passwd',
        'data:text/html,<script>alert(1)</script>',
        'vbscript:msgbox(1)',
    ]) {
        assert.deepEqual(classifyMarkdownHref(blocked), { kind: 'blocked' }, `expected blocked: ${String(blocked)}`);
    }
});
