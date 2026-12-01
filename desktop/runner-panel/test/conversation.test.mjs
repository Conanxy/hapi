import assert from 'node:assert/strict'
import { test } from 'node:test'
import { applyFeedBatch, compareMessages, syncPage } from '../src/conversation.ts'

function message(seq, invokedAt = seq) {
    const id = String(seq)
    return { id, localId: id, seq, createdAt: seq, invokedAt, scheduledAt: null, contentRevision: null, preview: null }
}

function page(messages, epoch = 0) {
    return { messages, page: { epoch, nextBeforeAt: null, nextBeforeSeq: null, reset: false, hasMore: false } }
}

test('a repeated delivery stays in the same row and keeps its first confirmed delivery time', () => {
    let view = syncPage(null, page([message(1, null), message(2)]))
    view = applyFeedBatch(view, [
        { type: 'consumed', localIds: ['1'], invokedAt: 5 },
        { type: 'message', message: message(1, null) },
        { type: 'consumed', localIds: ['1'], invokedAt: 8 },
    ])
    assert.equal(view.rows.get('1').invokedAt, 5)
    assert.deepEqual([...view.rows.values()].sort(compareMessages).map(row => row.id), ['2', '1'])
})

test('restores a contiguous recent page when the Hub was offline for more than one page', () => {
    let view = syncPage(null, page([message(4), message(5)]))
    view = syncPage(view, page([message(2), message(3)]), true)
    view = syncPage(view, page([message(5), message(6)]))
    assert.deepEqual([...view.rows.values()].sort(compareMessages).map(row => row.id), ['2', '3', '4', '5', '6'])
    view = syncPage(view, page([message(100), message(101)]))
    assert.deepEqual([...view.rows.keys()], ['100', '101'])
})

test('a new message-window epoch clears the previous transcript even if ids overlap', () => {
    let view = syncPage(null, page([message(4), message(5)]))
    view = syncPage(view, page([message(2), message(3)]), true)
    view = syncPage(view, page([message(3), message(4)], 1))
    assert.deepEqual([...view.rows.keys()], ['3', '4'])
    assert.equal(view.page.epoch, 1)
})


function streaming(seq, text, live) {
    return { ...message(seq, null), preview: { author: '助手', tone: 'agent', streamId: 'stream', live, text } }
}

test('a stream keeps only its latest text and a replay cannot replace the settled row', () => {
    const first = streaming(1, '甲', true)
    const next = streaming(2, '甲乙', true)
    const settled = streaming(3, '甲乙丙', false)
    let view = syncPage(null, page([first]))
    view = applyFeedBatch(view, [
        { type: 'message', message: next },
        { type: 'message', message: first },
        { type: 'message', message: settled },
        { type: 'message', message: next },
    ])
    assert.deepEqual([...view.rows.values()], [settled])
})

test('an older buffered event or REST page cannot overwrite a newer message revision', () => {
    const old = { ...message(1, null), preview: { text: 'earlier' }, contentRevision: 4 }
    const current = { ...old, preview: { text: 'latest' }, contentRevision: 5 }
    let view = syncPage(null, page([current]))
    view = applyFeedBatch(view, [{ type: 'message', message: old }])
    assert.equal(view.rows.get('1'), current)
    view = syncPage(view, page([old]))
    assert.equal(view.rows.get('1'), current)
})
