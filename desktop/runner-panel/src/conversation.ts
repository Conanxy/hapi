import type { Message, MessageEvent, Page } from './connection'

const MAX_MESSAGES = 400

export type Conversation = { rows: Map<string, Message>; page: Page['page']; loadedHistory: boolean }

export function syncPage(previous: Conversation | null, page: Page, prepend = false): Conversation {
    const compatible = previous && previous.page.epoch === page.page.epoch && !page.page.reset
    const keepLoaded = compatible && previous.loadedHistory
        && page.messages.some(message => previous.rows.has(message.id))
    const loadedHistory = !!(compatible && (prepend || keepLoaded))
    const rows = new Map<string, Message>()
    if (compatible && loadedHistory) {
        const first = page.messages[0]
        for (const [id, message] of previous.rows) {
            if (prepend || (first && compareMessages(message, first) < 0)) rows.set(id, message)
        }
    }
    for (const message of page.messages) {
        const prior = compatible ? previous.rows.get(message.id) : undefined
        mergeMessage(rows, prioritizeMessage(prior, message))
    }
    return {
        rows: boundRows(rows),
        page: keepLoaded && !prepend ? previous.page : page.page,
        loadedHistory,
    }
}

function prioritizeMessage(previous: Message | undefined, incoming: Message) {
    if (!previous) return incoming
    const row = (previous.contentRevision ?? 0) > (incoming.contentRevision ?? 0) ? previous : incoming
    const invokedAt = previous.invokedAt ?? incoming.invokedAt
    return row.invokedAt === invokedAt ? row : { ...row, invokedAt }
}

function mergeMessage(rows: Map<string, Message>, incoming: Message): boolean {
    const previous = rows.get(incoming.id)
    const message = prioritizeMessage(previous, incoming)
    const streamId = message.preview?.streamId
    if (streamId) {
        const retired: string[] = []
        for (const [id, row] of rows) {
            if (id === message.id || row.preview?.streamId !== streamId) continue
            const order = (row.seq ?? row.createdAt) - (message.seq ?? message.createdAt)
            // A settled message survives delayed snapshots. A delayed snapshot
            // also cannot roll a still-streaming segment back to an earlier prefix.
            if (message.preview?.live && (!row.preview.live || order > 0)) return false
            if (row.preview.live && (!message.preview?.live || order <= 0)) retired.push(id)
        }
        for (const id of retired) rows.delete(id)
        if (retired.length === 0 && previous === message) return false
    } else if (previous === message) {
        return false
    }
    rows.set(message.id, message)
    return true
}

export function applyFeedBatch(conversation: Conversation, events: MessageEvent[]): Conversation {
    if (events.length === 0) return conversation
    const rows = new Map(conversation.rows)
    let changed = false
    for (const event of events) {
        switch (event.type) {
            case 'message':
                changed = mergeMessage(rows, event.message) || changed
                break
            case 'consumed': {
                const consumed = new Set(event.localIds)
                for (const [id, message] of rows) {
                    if (message.invokedAt === null && message.localId && consumed.has(message.localId)) {
                        rows.set(id, { ...message, invokedAt: event.invokedAt })
                        changed = true
                    }
                }
                break
            }
            case 'cancelled':
                changed = rows.delete(event.messageId) || changed
                break
        }
    }
    return changed ? { ...conversation, rows: boundRows(rows) } : conversation
}

function boundRows(rows: Map<string, Message>) {
    if (rows.size <= MAX_MESSAGES) return rows
    const sorted = [...rows.values()].sort(compareMessages)
    return new Map(sorted.slice(-MAX_MESSAGES).map(message => [message.id, message]))
}

export function compareMessages(a: Message, b: Message) {
    return (a.invokedAt ?? a.createdAt) - (b.invokedAt ?? b.createdAt) || (a.seq ?? 0) - (b.seq ?? 0)
}
