import { Channel, invoke } from '@tauri-apps/api/core'
import { useCallback, useEffect, useRef, useState } from 'react'

export type MemoryReading = { bytes: number; processCount: number; incomplete: boolean }
export type LocalSession = {
    happySessionId: string
    pid: number
    startedBy: string
    memory: { reading: MemoryReading | null; shared: boolean } | null
}
export type RunnerSnapshot = {
    status: 'running' | 'stopped' | 'unavailable'
    pid: number | null
    version: string | null
    heartbeat: string | null
    memory: { process: MemoryReading | null; total: MemoryReading | null }
    sessions: LocalSession[]
    detail: string | null
}
export type Session = {
    id: string
    active: boolean
    thinking: boolean
    updatedAt: number
    pendingRequestKinds: string[]
    backgroundTaskCount: number
    derivedToolWork: boolean
    metadata: {
        name: string | null
        path: string | null
        flavor: string | null
        promptTitle: string | null
        summary: { text: string } | null
    } | null
}
export type Message = {
    id: string
    localId: string | null
    createdAt: number
    invokedAt: number | null
    scheduledAt: number | null
    seq: number | null
    contentRevision: number | null
    preview: {
        author: string
        text: string
        tone: 'user' | 'agent' | 'tool'
        streamId: string | null
        live: boolean
    } | null
}
export type Page = {
    messages: Message[]
    page: { hasMore: boolean; nextBeforeAt: number | null; nextBeforeSeq: number | null; epoch: number; reset: boolean }
}
export type MessageEvent =
    | { type: 'message'; message: Message }
    | { type: 'consumed'; localIds: string[]; invokedAt: number }
    | { type: 'cancelled'; messageId: string }
export type Feed = MessageEvent
    | { type: 'connected'; resumed: boolean }
    | { type: 'disconnected'; detail: string }
    | { type: 'invalidate' }
    | { type: 'reset' }

export const listRunner = () => invoke<RunnerSnapshot>('runner_snapshot')
export const tailLog = () => invoke<string>('runner_log')
export const messagesPage = (sessionId: string, before?: [number, number, number]) =>
    invoke<Page>('hub_messages', { sessionId, before: before ?? null })

export function errorText(error: unknown) {
    return typeof error === 'string' ? error : error instanceof Error ? error.message : '请求失败'
}

export function watchHub(sessionId: string, onMessage: (event: Feed) => void) {
    const key = crypto.randomUUID()
    const channel = new Channel<Feed>()
    channel.onmessage = onMessage
    const watch = invoke('watch_hub', { key, sessionId, channel })
    void watch.catch(error => onMessage({ type: 'disconnected', detail: errorText(error) }))
    return () => {
        channel.onmessage = () => {}
        void watch.then(() => invoke('unwatch_hub', { key })).catch(() => {})
    }
}

export type Query<T> = { data: T | null; error: string | null; updatedAt: number | null }

function usePoll<T>(load: () => Promise<T>, interval: number, enabled: boolean, revision: number): Query<T> {
    const [state, setState] = useState<Query<T>>({ data: null, error: null, updatedAt: null })
    const pending = useRef<{ load: () => Promise<T>; task: Promise<T> } | null>(null)
    useEffect(() => {
        if (!enabled) return
        let stopped = false
        let timer: number
        async function refresh() {
            const request = pending.current?.load === load
                ? pending.current
                : (pending.current = { load, task: load() })
            try {
                const data = await request.task
                if (!stopped) setState({ data, error: null, updatedAt: Date.now() })
            } catch (error) {
                if (!stopped) setState(previous => ({ ...previous, error: errorText(error) }))
            } finally {
                if (pending.current === request) pending.current = null
                if (!stopped) timer = window.setTimeout(refresh, interval)
            }
        }
        void refresh()
        return () => { stopped = true; window.clearTimeout(timer) }
    }, [load, interval, enabled, revision])
    return state
}

export const useRunner = (visible: boolean, revision: number) => usePoll(listRunner, 5_000, visible, revision)
export function useHub(visible: boolean, revision: number, sessions: LocalSession[]) {
    const selection = [...new Set(sessions.map(row => row.happySessionId))].sort().join('\u001f')
    const load = useCallback(async () => {
        const sessionIds = selection ? selection.split('\u001f') : []
        return (await invoke<{ sessions: Session[] }>('hub_sessions', { sessionIds })).sessions
    }, [selection])
    return usePoll(load, 25_000, visible, revision)
}
export const useLog = (visible: boolean, revision: number) => usePoll(tailLog, 3_000, visible, revision)
