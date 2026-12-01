import type { Feed, Message, Page } from './connection'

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
    for (const message of page.messages) rows.set(message.id, message)
    return {
        rows: boundRows(rows),
        page: keepLoaded && !prepend ? previous.page : page.page,
        loadedHistory,
    }
}

export function applyFeed(conversation: Conversation, event: Feed): Conversation {
    const rows = new Map(conversation.rows)
    switch (event.type) {
        case 'message': {
            const prior = rows.get(event.message.id)
            const invokedAt = prior?.invokedAt ?? event.message.invokedAt
            rows.set(event.message.id, { ...event.message, invokedAt })
            break
        }
        case 'consumed': {
            const consumed = new Set(event.localIds)
            let changed = false
            for (const [id, message] of rows) {
                if (message.invokedAt === null && message.localId && consumed.has(message.localId)) {
                    rows.set(id, { ...message, invokedAt: event.invokedAt })
                    changed = true
                }
            }
            if (!changed) return conversation
            break
        }
        case 'cancelled':
            if (!rows.delete(event.messageId)) return conversation
            break
        default:
            return conversation
    }
    return { ...conversation, rows: boundRows(rows) }
}

function boundRows(rows: Map<string, Message>) {
    if (rows.size <= MAX_MESSAGES) return rows
    const sorted = [...rows.values()].sort(compareMessages)
    const kept = sorted.slice(-MAX_MESSAGES)
    return new Map(kept.map(message => [message.id, message]))
}

export function compareMessages(a: Message, b: Message) {
    return (a.invokedAt ?? a.createdAt) - (b.invokedAt ?? b.createdAt) || (a.seq ?? 0) - (b.seq ?? 0)
}
