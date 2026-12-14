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

    // Prepending an anonymous older row must not collide with existing fallback keys.
    const existing = store.getState().messages;
    store.setMessages([{ role: 'User', content: 'older' }, ...existing]);
    assert.deepEqual(store.getState().messageOrder, ['User-1', 'User-0', 'a1']);
    assert.equal(store.getMessageById('User-0')?.content, 'hello');
    assert.equal(store.getMessageById('User-1')?.content, 'older');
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

const model = (id: string, provider = 'zaguan') => ({ id, name: id, description: '', provider });

test('chat waits for discovery and uses the first visible model in catalog order', () => {
    const store = new ChatStore();
    assert.equal(store.getState().selectedModelId, '');
    store.setModels([model('hidden', 'ollama'), model('second', 'openai-compat'), model('third')], ['hidden']);
    assert.equal(store.getState().selectedModelId, 'second');
    assert.deepEqual(store.getState().models.map(m => m.id), ['second', 'third']);
    store.setModels([model('third'), model('second', 'openai-compat')]);
    assert.equal(store.getState().selectedModelId, 'second');
    store.setModels([model('second', 'openai-compat'), model('third')], ['second']);
    assert.equal(store.getState().selectedModelId, 'third');
    store.setModels([model('second', 'openai-compat')], ['second']);
    assert.equal(store.getState().selectedModelId, '');
    assert.deepEqual(store.getState().models, []);
});

test('a saved model is validated regardless of whether the project or catalog loads first', () => {
    const store = new ChatStore();
    store.setSelectedModelId('saved');
    assert.equal(store.getState().selectedModelId, '');
    assert.equal(store.getState().preferredModelId, 'saved');
    store.setModels([model('default'), model('saved')]);
    assert.equal(store.getState().selectedModelId, 'saved');
    store.setModels([]);
    assert.equal(store.getState().selectedModelId, '');
    store.setModels([model('new'), model('saved')]);
    assert.equal(store.getState().selectedModelId, 'saved');
    store.setModels([model('other'), model('new')]);
    assert.equal(store.getState().selectedModelId, 'other');
    store.setSelectedModelId('removed');
    assert.equal(store.getState().selectedModelId, 'other');
    assert.equal(store.getState().preferredModelId, '');
});

test('model IDs take precedence over API aliases and variants use canonical picker IDs', () => {
    const variant = { ...model('example-high'), api_id: 'example' };
    const store = new ChatStore({ models: [variant, model('example')], selectedModelId: 'example' });
    assert.equal(store.getState().selectedModelId, 'example');
    store.setModels([model('other'), variant]);
    assert.equal(store.getState().selectedModelId, 'example-high');
    store.setSelectedModelId('EXAMPLE');
    assert.equal(store.getState().selectedModelId, 'example-high');
});

test('restoring an explicitly selected hidden local model keeps it visible until switching', () => {
    const store = new ChatStore();
    store.setModels([model('private', 'ollama'), model('other')], ['private']);
    store.setSelectedModelId('private');
    assert.equal(store.getState().selectedModelId, 'private');
    assert.equal(store.getState().models.length, 2);
    store.setSelectedModelId('other');
    assert.deepEqual(store.getState().models.map(m => m.id), ['other']);
});
