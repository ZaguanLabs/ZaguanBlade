import assert from 'node:assert/strict';
import { test } from 'node:test';
import { sanitizeTerminalOutput } from './terminalOutput';

test('sanitizeTerminalOutput preserves blank lines and chunk-leading newlines', () => {
    assert.equal(sanitizeTerminalOutput('a\n\nb\n'), 'a\n\nb\n');
    assert.equal(sanitizeTerminalOutput('\r\n'), '\r\n');
    assert.equal(sanitizeTerminalOutput('\r\nhello\r\n\r\nworld'), '\r\nhello\r\n\r\nworld');
});

test('sanitizeTerminalOutput strips only BLADE wrapper lines and their trailing newline', () => {
    assert.equal(
        sanitizeTerminalOutput('before\n##BLADE_CMD_START##\n\nafter\n'),
        'before\n\nafter\n',
    );
    assert.equal(
        sanitizeTerminalOutput('__blade_ec=0\r\nok\r\n'),
        'ok\r\n',
    );
});
