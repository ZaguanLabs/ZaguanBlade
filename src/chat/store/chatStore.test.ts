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

test('hydration initializes the display order and lookups together, including legacy rows', () => {
    const store = new ChatStore({ messages: [
        { role: 'User', content: 'hello' },
        { id: 'a1', role: 'Assistant', content: 'reply' },
    ] });
    assert.deepEqual(store.getState().messageOrder, ['User-0', 'a1']);
    assert.equal(store.getMessageById('User-0')?.content, 'hello');
    assert.equal(store.getMessageIndexById('a1'), 1);
});

test('targeted updates drop obsolete tool owners and notify both sides of an ID change', () => {
    const store = new ChatStore({ messages: [{
        id: 'temp', role: 'Assistant', content: '',
        tool_calls: [{ id: 'old', type: 'function', function: { name: 'read_file', arguments: '{}' } }],
    }] });
    const notifications: string[] = [];
    store.subscribeMessage('temp', () => notifications.push('temp'));
    store.subscribeMessage('saved', () => notifications.push('saved'));
    store.subscribeSlice('messageOrder', () => notifications.push('order'));
    store.updateMessageById('temp', (message) => ({
        ...message,
        tool_calls: [{ id: 'new', type: 'function', function: { name: 'read_file', arguments: '{}' } }],
    }));
    assert.equal(store.getToolCallOwnerMessageId('old'), undefined);
    assert.equal(store.getToolCallOwnerMessageId('new'), 'temp');
    assert.deepEqual(notifications, ['temp']);

    notifications.length = 0;
    store.updateMessageById('temp', (message) => ({ ...message, id: 'saved' }));
    assert.deepEqual(notifications.sort(), ['order', 'saved', 'temp']);
    assert.deepEqual(store.getState().messageOrder, ['saved']);
    assert.equal(store.getMessageById('temp'), undefined);
    assert.equal(store.getMessageIndexById('saved'), 0);
    assert.equal(store.getToolCallOwnerMessageId('new'), 'saved');
});
