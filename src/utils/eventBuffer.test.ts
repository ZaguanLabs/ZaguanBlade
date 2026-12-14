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
    test('buffers out-of-order seq=1 until seq=0 arrives so initial chunks are never dropped', () => {
        const chunks: Array<{ id: string; seq: number; chunk: string }> = [];
        const buffer = new MessageBuffer((id, seq, chunk) => {
            chunks.push({ id, seq, chunk });
        });

        buffer.addMessageDelta('assistant-1', 1, ' world', false);
        assert.deepEqual(chunks, []);

        buffer.addMessageDelta('assistant-1', 0, 'hello', false);
        buffer.addMessageDelta('assistant-1', 2, '!', false);

        assert.deepEqual(chunks, [
            { id: 'assistant-1', seq: 0, chunk: 'hello' },
            { id: 'assistant-1', seq: 1, chunk: ' world' },
            { id: 'assistant-1', seq: 2, chunk: '!' },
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

test('terminal buffer recovers automatically when attached mid-sequence (seq > 0)', async () => {
    const written: string[] = [];
    const buffer = new TerminalBuffer('reused', (chunk) => written.push(chunk), 15);
    buffer.addOutput('reused', 42, 'prompt$ ');
    buffer.addOutput('reused', 43, 'ls\r\n');
    assert.deepEqual(written, []);
    await new Promise((resolve) => setTimeout(resolve, 40));
    assert.deepEqual(written, ['prompt$ ', 'ls\r\n']);
    assert.equal(buffer.getPendingCount(), 0);
    buffer.clear();
});

test('EventBuffer bounds pending out-of-order chunks to prevent unbounded memory growth', () => {
    const applied: number[] = [];
    const buffer = new EventBuffer<string>((_value, _isFinal, seq) => {
        applied.push(seq ?? -1);
    });
    // Skip seq 0 and push 260 consecutive chunks starting at seq 1.
    for (let i = 1; i <= 260; i++) {
        buffer.add(i, `chunk-${i}`);
    }
    assert.equal(applied.length, 260);
    assert.equal(applied[0], 1);
    assert.equal(applied[applied.length - 1], 260);
    assert.equal(buffer.getPendingCount(), 0);
});
