import assert from 'node:assert/strict';
import test from 'node:test';
import {
    dispatchBladeEnvelope,
    subscribeBladeEventType,
    subscribeBladeEvents,
} from './bladeEvents';
import type { BladeEventEnvelope } from '../types/blade';

function makeEnvelope(event: BladeEventEnvelope['event']): BladeEventEnvelope {
    return {
        id: 'env-1',
        timestamp: 0,
        causality_id: null,
        event,
    };
}

test('bladeEvents routes events only to matching typed subscribers and global subscribers', () => {
    const seenGlobal: string[] = [];
    const seenChat: string[] = [];
    const seenTerminal: string[] = [];

    const unsubGlobal = subscribeBladeEvents((env) => {
        seenGlobal.push(env.event.type);
    });
    const unsubChat = subscribeBladeEventType('Chat', (env) => {
        seenChat.push(env.event.payload.type);
    });
    const unsubTerminal = subscribeBladeEventType('Terminal', (env) => {
        seenTerminal.push(env.event.payload.type);
    });

    try {
        dispatchBladeEnvelope(
            makeEnvelope({
                type: 'Chat',
                payload: {
                    type: 'MessageDelta',
                    payload: { id: 'm1', chunk: 'hello', seq: 0, is_final: false },
                },
            }),
        );
        dispatchBladeEnvelope(
            makeEnvelope({
                type: 'Terminal',
                payload: {
                    type: 'Output',
                    payload: { id: 't1', seq: 1, data: 'ok' },
                },
            }),
        );

        assert.deepEqual(seenGlobal, ['Chat', 'Terminal']);
        assert.deepEqual(seenChat, ['MessageDelta']);
        assert.deepEqual(seenTerminal, ['Output']);

        unsubChat();
        dispatchBladeEnvelope(
            makeEnvelope({
                type: 'Chat',
                payload: {
                    type: 'MessageDelta',
                    payload: { id: 'm1', chunk: 'world', seq: 1, is_final: false },
                },
            }),
        );
        assert.deepEqual(seenChat, ['MessageDelta']);
        assert.deepEqual(seenGlobal, ['Chat', 'Terminal', 'Chat']);
    } finally {
        unsubGlobal();
        unsubChat();
        unsubTerminal();
    }
});
