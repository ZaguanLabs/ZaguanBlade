import assert from 'node:assert/strict';
import test from 'node:test';
import type { ChatMessage } from '../../types/chat';
import { ChatStore } from './chatStore';

test('updateMessageById notifies only the target message subscriber and keeps messageOrder stable', () => {
    const store = new ChatStore();
    const initialMessages: ChatMessage[] = [
        { id: 'u1', role: 'User', content: 'Hello' },
        { id: 'a1', role: 'Assistant', content: 'Hi' },
    ];
    store.setMessages(initialMessages);

    const orderBefore = store.getState().messageOrder;
    let orderNotifications = 0;
    let u1Notifications = 0;
    let a1Notifications = 0;

    store.subscribeSlice('messageOrder', () => {
        orderNotifications += 1;
    });
    store.subscribeMessage('u1', () => {
        u1Notifications += 1;
    });
    store.subscribeMessage('a1', () => {
        a1Notifications += 1;
    });

    const updated = store.updateMessageById('a1', (msg) => ({
        ...msg,
        content: msg.content + ' there!',
    }));

    assert.equal(updated, true);
    assert.equal(orderNotifications, 0);
    assert.equal(u1Notifications, 0);
    assert.equal(a1Notifications, 1);
    assert.equal(store.getState().messageOrder, orderBefore);
    assert.equal(store.getMessageById('a1')?.content, 'Hi there!');
});

test('setMessages notifies messageOrder only when order changes and updates toolCallOwnerById', () => {
    const store = new ChatStore();
    let orderNotifications = 0;
    store.subscribeSlice('messageOrder', () => {
        orderNotifications += 1;
    });

    store.setMessages([
        {
            id: 'a1',
            role: 'Assistant',
            content: '',
            tool_calls: [{ id: 'tc-1', type: 'function', function: { name: 'read_file', arguments: '{}' } }],
        },
    ]);
    assert.equal(orderNotifications, 1);
    assert.equal(store.getToolCallOwnerMessageId('tc-1'), 'a1');

    // Updating the same message order does not fire messageOrder listeners
    store.setMessages([
        {
            id: 'a1',
            role: 'Assistant',
            content: 'Updated',
            tool_calls: [{ id: 'tc-1', type: 'function', function: { name: 'read_file', arguments: '{}' } }],
        },
    ]);
    assert.equal(orderNotifications, 1);
    assert.equal(store.getMessageById('a1')?.content, 'Updated');
});
