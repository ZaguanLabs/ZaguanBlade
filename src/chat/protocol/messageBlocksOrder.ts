import type { MessageBlock } from '../../types/chat';

export interface PendingDeltaItem {
    kind: 'content' | 'reasoning';
    chunk: string;
    seq: number;
    startedAt: number;
    receivedAt: number;
}

/** Combine adjacent deltas after sequencing, before copying display blocks.
 * Each queue belongs to one message and is flushed at tool boundaries. */
export function queueMessageDelta(
    queue: PendingDeltaItem[],
    kind: PendingDeltaItem['kind'],
    chunk: string,
    seq: number,
    receivedAt: number,
): void {
    const tail = queue[queue.length - 1];
    if (tail?.kind === kind) {
        tail.chunk += chunk;
        tail.seq = Math.max(tail.seq, seq);
        tail.receivedAt = receivedAt;
    } else {
        queue.push({ kind, chunk, seq, startedAt: receivedAt, receivedAt });
    }
}

export interface AppendTextResult {
    blocks: MessageBlock[];
    pendingWhitespace: string;
    activeBlockId?: string;
    changed: boolean;
}

export interface AppendReasoningResult {
    blocks: MessageBlock[];
    activeBlockId?: string;
    changed: boolean;
}

function isWhitespaceOnly(value: string): boolean {
    return value.trim().length === 0;
}

/**
 * Append a streamed text delta in strict chronological order.
 *
 * - If the trailing block is already a text block, append directly to it
 *   preserving its stable block ID.
 * - Otherwise, hold leading whitespace in `pendingWhitespace` until
 *   non-whitespace text arrives, then append a new text block at the tail.
 *
 * This never rewrites earlier text blocks and never relocates pre-tool text
 * below tool calls, supporting arbitrarily many interleaved phases
 * (text -> tool -> text -> tool -> text) without duplication or reordering.
 */
export function appendTextDeltaToBlocks(
    blocks: MessageBlock[],
    chunk: string,
    pendingWhitespace = '',
    createId: () => string = () => crypto.randomUUID(),
): AppendTextResult {
    if (chunk.length === 0) {
        return {
            blocks,
            pendingWhitespace,
            activeBlockId: findLastBlockIdOfType(blocks, 'text'),
            changed: false,
        };
    }

    const lastBlock = blocks[blocks.length - 1];
    if (lastBlock?.type === 'text') {
        const nextBlocks = blocks.slice();
        const updated = {
            ...lastBlock,
            content: lastBlock.content + pendingWhitespace + chunk,
        };
        nextBlocks[nextBlocks.length - 1] = updated;
        return {
            blocks: nextBlocks,
            pendingWhitespace: '',
            activeBlockId: updated.id,
            changed: true,
        };
    }

    const combined = pendingWhitespace + chunk;
    if (isWhitespaceOnly(combined)) {
        return {
            blocks,
            pendingWhitespace: combined,
            activeBlockId: findLastBlockIdOfType(blocks, 'text'),
            changed: false,
        };
    }

    const newBlock: MessageBlock = {
        type: 'text',
        content: combined,
        id: createId(),
    };
    return {
        blocks: [...blocks, newBlock],
        pendingWhitespace: '',
        activeBlockId: newBlock.id,
        changed: true,
    };
}

/**
 * Append a streamed reasoning delta in strict chronological order.
 *
 * - If the trailing block is already a reasoning block, append to it.
 * - Otherwise, append a new reasoning block at the tail so post-tool reasoning
 *   appears chronologically instead of jumping backward into an earlier
 *   collapsed reasoning card.
 */
export function appendReasoningDeltaToBlocks(
    blocks: MessageBlock[],
    chunk: string,
    createId: () => string = () => crypto.randomUUID(),
): AppendReasoningResult {
    if (chunk.length === 0) {
        return {
            blocks,
            activeBlockId: findLastBlockIdOfType(blocks, 'reasoning'),
            changed: false,
        };
    }

    const lastBlock = blocks[blocks.length - 1];
    if (lastBlock?.type === 'reasoning') {
        const nextBlocks = blocks.slice();
        const updated = {
            ...lastBlock,
            content: lastBlock.content + chunk,
        };
        nextBlocks[nextBlocks.length - 1] = updated;
        return {
            blocks: nextBlocks,
            activeBlockId: updated.id,
            changed: true,
        };
    }

    const newBlock: MessageBlock = {
        type: 'reasoning',
        content: chunk,
        id: createId(),
    };
    return {
        blocks: [...blocks, newBlock],
        activeBlockId: newBlock.id,
        changed: true,
    };
}

/**
 * Insert a tool_call block in strict chronological order.
 *
 * - Skips `todo_write` (displayed in TaskStrip, never inline).
 * - Deduplicates by `toolCallId`.
 * - If a matching `command_execution` block arrived first, inserts immediately
 *   before it; otherwise appends at the tail without relocating any text.
 */
export function insertToolCallChronologically(
    blocks: MessageBlock[],
    toolCallId: string,
    toolName?: string,
): MessageBlock[] {
    if (toolName === 'todo_write') {
        return blocks;
    }

    if (blocks.some((block) => block.type === 'tool_call' && block.id === toolCallId)) {
        return blocks;
    }

    const nextBlocks = blocks.slice();
    const matchingExecutionIndex = nextBlocks.findIndex(
        (block) => block.type === 'command_execution' && block.id === toolCallId,
    );
    if (matchingExecutionIndex >= 0) {
        nextBlocks.splice(matchingExecutionIndex, 0, { type: 'tool_call', id: toolCallId });
        return nextBlocks;
    }

    nextBlocks.push({ type: 'tool_call', id: toolCallId });
    return nextBlocks;
}

/**
 * Insert a command_execution block directly after its matching tool_call block
 * (or at the tail if the tool_call block is not present).
 */
export function insertCommandExecutionChronologically(
    blocks: MessageBlock[],
    callId: string,
): MessageBlock[] {
    if (blocks.some((block) => block.type === 'command_execution' && block.id === callId)) {
        return blocks;
    }

    const nextBlocks = blocks.slice();
    const toolBlockIndex = nextBlocks.findIndex(
        (block) => block.type === 'tool_call' && block.id === callId,
    );
    if (toolBlockIndex >= 0) {
        nextBlocks.splice(toolBlockIndex + 1, 0, { type: 'command_execution', id: callId });
        return nextBlocks;
    }

    nextBlocks.push({ type: 'command_execution', id: callId });
    return nextBlocks;
}

export function findLastBlockIdOfType(
    blocks: MessageBlock[],
    type: 'text' | 'reasoning',
): string | undefined {
    for (let index = blocks.length - 1; index >= 0; index -= 1) {
        const block = blocks[index];
        if (block.type === type && !isWhitespaceOnly(block.content)) {
            return block.id;
        }
    }

    return undefined;
}
