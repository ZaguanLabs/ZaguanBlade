import assert from 'node:assert/strict';
import { describe, test } from 'node:test';
import { EventBuffer, MessageBuffer, TerminalBuffer } from './eventBuffer';

describe('EventBuffer', () => {
    test('buffers out-of-order chunks until the expected sequence arrives', () => {
        const applied: Array<{ seq: number; value: string }> = [];
        const buffer = new EventBuffer<string>((value, _isFinal, seq) => {
            applied.push({ seq: seq ?? -1, value });
        });

        buffer.add(1, 'second');
        assert.deepEqual(applied, []);

        buffer.add(0, 'first');
        assert.deepEqual(applied, [
            { seq: 0, value: 'first' },
            { seq: 1, value: 'second' },
        ]);
    });
});

describe('MessageBuffer', () => {
    test('adopts the first observed sequence for a new chat stream', () => {
        const chunks: Array<{ id: string; seq: number; chunk: string }> = [];
        const buffer = new MessageBuffer((id, seq, chunk) => {
            chunks.push({ id, seq, chunk });
        });

        buffer.addMessageDelta('assistant-1', 1, 'hello', false);
        buffer.addMessageDelta('assistant-1', 2, ' world', false);

        assert.deepEqual(chunks, [
            { id: 'assistant-1', seq: 1, chunk: 'hello' },
            { id: 'assistant-1', seq: 2, chunk: ' world' },
        ]);
    });
});

test('terminal output ignores other sessions before buffering and preserves its own sequence', () => {
    const written: string[] = [];
    const buffer = new TerminalBuffer('current', (chunk) => written.push(chunk));
    assert.equal(buffer.addOutput('other', 324, 'unrelated'), false);
    assert.equal(buffer.getPendingCount(), 0);
    assert.equal(buffer.addOutput('current', 1, 'second'), true);
    assert.equal(buffer.getPendingCount(), 1);
    buffer.addOutput('other', 0, 'unrelated');
    assert.deepEqual(written, []);
    buffer.addOutput('current', 0, 'first');
    buffer.addOutput('current', 0, 'duplicate');
    assert.deepEqual(written, ['first', 'second']);
    assert.equal(buffer.getPendingCount(), 0);
});
