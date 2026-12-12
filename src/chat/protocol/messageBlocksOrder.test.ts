import assert from 'node:assert/strict';
import test from 'node:test';
import type { MessageBlock } from '../../types/chat';
import {
    type PendingDeltaItem,
    queueMessageDelta,
    appendReasoningDeltaToBlocks,
    appendTextDeltaToBlocks,
    insertCommandExecutionChronologically,
    insertToolCallChronologically,
} from './messageBlocksOrder';

function makeIdGenerator() {
    let seq = 0;
    return () => {
        seq += 1;
        return `blk-${seq}`;
    };
}

test('preserves multi-phase interleaved reasoning, text, and tools without duplication or reordering', () => {
    const nextId = makeIdGenerator();
    let blocks: MessageBlock[] = [];
    let pendingWs = '';

    ({ blocks } = appendReasoningDeltaToBlocks(blocks, 'Step 1 think', nextId));
    ({ blocks, pendingWhitespace: pendingWs } = appendTextDeltaToBlocks(blocks, 'Let me check ', pendingWs, nextId));
    ({ blocks, pendingWhitespace: pendingWs } = appendTextDeltaToBlocks(blocks, 'file A.', pendingWs, nextId));

    // Pre-tool text MUST stay before tool-1
    blocks = insertToolCallChronologically(blocks, 'tool-1', 'read_file');

    // Post-tool text starts a brand new text block after tool-1
    ({ blocks, pendingWhitespace: pendingWs } = appendTextDeltaToBlocks(blocks, 'Now running tests.', pendingWs, nextId));
    blocks = insertToolCallChronologically(blocks, 'tool-2', 'run_command');
    blocks = insertCommandExecutionChronologically(blocks, 'tool-2');

    // Second reasoning phase stays chronologically after tool-2 instead of jumping back
    ({ blocks } = appendReasoningDeltaToBlocks(blocks, 'Tests passed, summarizing.', nextId));
    ({ blocks, pendingWhitespace: pendingWs } = appendTextDeltaToBlocks(blocks, 'All green!', pendingWs, nextId));

    assert.deepEqual(
        blocks.map((block) => (block.type === 'text' || block.type === 'reasoning'
            ? `${block.type}:${block.content}`
            : `${block.type}:${block.id}`)),
        [
            'reasoning:Step 1 think',
            'text:Let me check file A.',
            'tool_call:tool-1',
            'text:Now running tests.',
            'tool_call:tool-2',
            'command_execution:tool-2',
            'reasoning:Tests passed, summarizing.',
            'text:All green!',
        ],
    );
});

test('buffers leading whitespace before creating a text block and drops it if a tool arrives first', () => {
    const nextId = makeIdGenerator();
    let blocks: MessageBlock[] = [];
    let pendingWs = '';

    ({ blocks } = appendReasoningDeltaToBlocks(blocks, 'Thinking...', nextId));
    // Whitespace-only text chunk does not split reasoning or emit an empty text block
    ({ blocks, pendingWhitespace: pendingWs } = appendTextDeltaToBlocks(blocks, '\n\n', pendingWs, nextId));
    assert.equal(blocks.length, 1);
    assert.equal(pendingWs, '\n\n');

    // Continued reasoning still merges into the active reasoning block
    ({ blocks } = appendReasoningDeltaToBlocks(blocks, ' more thought.', nextId));
    assert.equal(blocks.length, 1);
    assert.equal(blocks[0].type, 'reasoning');
    assert.equal(blocks[0].content, 'Thinking... more thought.');

    // Tool call arrives before real text; caller clears pending whitespace on non-text transition
    pendingWs = '';
    blocks = insertToolCallChronologically(blocks, 'tool-1', 'read_file');

    // Subsequent leading space + real word preserves the word
    ({ blocks, pendingWhitespace: pendingWs } = appendTextDeltaToBlocks(blocks, '  ', pendingWs, nextId));
    assert.equal(blocks.length, 2);
    ({ blocks, pendingWhitespace: pendingWs } = appendTextDeltaToBlocks(blocks, 'Done', pendingWs, nextId));
    assert.equal(pendingWs, '');
    assert.equal(blocks.length, 3);
    assert.equal(blocks[2].type, 'text');
    assert.equal(blocks[2].content, '  Done');
});

test('skips todo_write tool calls and places late tool_call before its command_execution', () => {
    let blocks: MessageBlock[] = [];
    blocks = insertToolCallChronologically(blocks, 'todo-1', 'todo_write');
    assert.equal(blocks.length, 0);

    blocks = insertCommandExecutionChronologically(blocks, 'cmd-1');
    blocks = insertToolCallChronologically(blocks, 'cmd-1', 'run_command');
    assert.deepEqual(
        blocks.map((block) => `${block.type}:${block.id}`),
        ['tool_call:cmd-1', 'command_execution:cmd-1'],
    );
});

test('queues one update per consecutive run, preserving whitespace, timing and order', () => {
    const queue: PendingDeltaItem[] = [];
    queueMessageDelta(queue, 'content', '  ', 1, 100);
    queueMessageDelta(queue, 'content', 'before', 2, 102);
    queueMessageDelta(queue, 'reasoning', 'think', 3, 104);
    queueMessageDelta(queue, 'reasoning', ' more', 4, 106);
    queueMessageDelta(queue, 'content', 'after', 5, 108);
    assert.deepEqual(queue, [
        { kind: 'content', chunk: '  before', seq: 2, startedAt: 100, receivedAt: 102 },
        { kind: 'reasoning', chunk: 'think more', seq: 4, startedAt: 104, receivedAt: 106 },
        { kind: 'content', chunk: 'after', seq: 5, startedAt: 108, receivedAt: 108 },
    ]);
});
