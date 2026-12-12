import assert from 'node:assert/strict';
import test from 'node:test';
import type { ProjectState } from '../hooks/useProjectState';
import { ProjectAutosave } from './projectAutosave';

function layout(width: number, project = '/a'): ProjectState {
    return {
        project_path: project,
        active_file: 'src/main.ts',
        open_tabs: [{ id: 'tab', type: 'file', title: 'main.ts', path: 'src/main.ts' }],
        selected_model_id: 'model',
        terminals: [{ id: 'term', title: 'src', cwd: '/a/src' }],
        active_terminal_id: 'term',
        terminal_height: 300,
        chat_panel_width: width,
        explorer_width: null,
    };
}

test('equivalent tab and terminal arrays preserve the original save deadline', async () => {
    const writes: ProjectState[] = [];
    const writer = new ProjectAutosave('/a', layout(450), async state => { writes.push(state); }, 0);
    writer.observe(layout(550));
    // A replacement timer would run after this checkpoint, or not at all.
    const checkpoint = new Promise<number>(resolve => setTimeout(() => resolve(writes.length), 0));
    writer.observe(layout(550));
    assert.equal(await checkpoint, 1);
    writer.observe(layout(550));
    await writer.flush();
    assert.deepEqual(writes, [layout(550)]);
});

test('a burst saves the latest layout and a revert cancels an unnecessary write', async () => {
    const writes: ProjectState[] = [];
    const writer = new ProjectAutosave('/a', layout(450), async state => { writes.push(state); });
    writer.observe(layout(500));
    writer.observe(layout(450));
    await writer.flush();
    assert.equal(writes.length, 0);
    writer.observe(layout(500));
    writer.observe(layout(600));
    await writer.flush();
    assert.deepEqual(writes, [layout(600)]);
});

test('a slow save cannot clear a newer change, even a return to the original layout', async () => {
    const writes: ProjectState[] = [];
    let release!: () => void;
    const slow = new Promise<void>(resolve => { release = resolve; });
    const writer = new ProjectAutosave('/a', layout(450), async state => {
        writes.push(state);
        await slow;
    });
    writer.observe(layout(500));
    const first = writer.flush();
    writer.observe(layout(450));
    const second = writer.flush();
    assert.deepEqual(writes, [layout(500)]);
    release();
    await Promise.all([first, second]);
    assert.deepEqual(writes, [layout(500), layout(450)]);
});

test('a cancelled workspace cannot write a queued snapshot or accept another project', async () => {
    const writes: ProjectState[] = [];
    const writer = new ProjectAutosave('/a', layout(450), async state => { writes.push(state); });
    writer.observe(layout(520));
    writer.cancelPending();
    writer.observe(layout(560, '/b'));
    await writer.flush();
    assert.deepEqual(writes, []);
    writer.observe(layout(520));
    await writer.flush();
    assert.deepEqual(writes, [layout(520)]);
});

test('a pending shutdown supersedes the queued save and waits for the active write', async () => {
    const writes: number[] = [];
    let release!: () => void;
    const slow = new Promise<void>(resolve => { release = resolve; });
    const writer = new ProjectAutosave('/a', layout(450), async state => {
        await slow;
        writes.push(state.chat_panel_width!);
    });
    writer.observe(layout(500));
    const first = writer.flush();
    writer.observe(layout(520));
    writer.cancelPending();
    const closing = writer.flush().then(() => writes.push(540));
    await Promise.resolve();
    assert.deepEqual(writes, []);
    release();
    await Promise.all([first, closing]);
    assert.deepEqual(writes, [500, 540]);
});

test('switching projects flushes changes that arrive during the previous write', async () => {
    const writes: ProjectState[] = [];
    let release!: () => void;
    const slow = new Promise<void>(resolve => { release = resolve; });
    const writer = new ProjectAutosave('/a', layout(450), async state => {
        writes.push(state);
        await slow;
    });
    writer.observe(layout(500));
    const switching = writer.flush();
    writer.observe(layout(550));
    release();
    await switching;
    assert.deepEqual(writes, [layout(500), layout(550)]);
});
