import { invoke } from '@tauri-apps/api/core'
import { useEffect, useLayoutEffect, useMemo, useRef, useState } from 'react'
import { createRoot } from 'react-dom/client'
import {
    type MessageEvent, type LocalSession, type MemoryReading, type Session, errorText, messagesPage, useHub, useLog, useRunner, watchHub,
} from './connection'
import { type Conversation, applyFeedBatch, compareMessages, syncPage } from './conversation'
import './styles.css'

const time = new Intl.DateTimeFormat('zh-CN', { hour: '2-digit', minute: '2-digit', second: '2-digit', hour12: false })
const runnerLabel = { running: '运行中', stopped: '已停止', unavailable: '本机接口无响应' } as const
const stopLabel = {
    stopped: '会话已停止',
    already_gone: '会话已经停止',
    still_alive: 'Runner 尚未确认会话已停止',
    unknown: 'Runner 找不到可停止的会话',
} as const

function useVisible() {
    const [visible, setVisible] = useState(!document.hidden)
    useEffect(() => {
        const update = () => setVisible(!document.hidden)
        document.addEventListener('visibilitychange', update)
        return () => document.removeEventListener('visibilitychange', update)
    }, [])
    return visible
}

function titleFor(session: Session | undefined, id: string) {
    const metadata = session?.metadata
    return metadata?.name?.trim() || metadata?.promptTitle?.trim() || metadata?.summary?.text?.trim()
        || metadata?.path?.split('/').filter(Boolean).at(-1) || `会话 ${id.slice(0, 8)}`
}

function activity(session: Session | undefined, stale: boolean) {
    if (stale || !session) return { label: '状态待同步', color: 'neutral' }
    if (!session.active) return { label: 'Hub 已离线', color: 'neutral' }
    if (session.pendingRequestKinds.includes('permission')) return { label: '等待审批', color: 'amber' }
    if (session.pendingRequestKinds.includes('input')) return { label: '等待输入', color: 'amber' }
    if (session.thinking || session.derivedToolWork || session.backgroundTaskCount > 0) {
        return { label: '进行中', color: 'mint' }
    }
    return { label: '空闲', color: 'neutral' }
}

function memorySize(reading: MemoryReading | null | undefined) {
    if (!reading) return '—'
    const mib = reading.bytes / (1024 * 1024)
    const size = mib >= 1024 ? `${(mib / 1024).toFixed(2)} GiB` : `${Math.round(mib)} MiB`
    return reading.incomplete ? `≈${size}` : size
}

function memoryDetails(reading: MemoryReading | null | undefined, label: string) {
    if (!reading) return `${label}，暂无内存数据`
    const missing = reading.incomplete ? '，部分进程暂不可读' : ''
    return `${label}，已采样 ${reading.processCount} 个进程${missing}`
}

function Dot({ color }: { color: string }) {
    return <span className={`dot dot--${color}`} aria-hidden="true" />
}

type Action = { kind: 'start' | 'stop' } | { kind: 'session'; id: string; title: string }

function Confirm({ action, cancel, confirm }: { action: Action; cancel: () => void; confirm: () => void }) {
    const dialog = useRef<HTMLDialogElement>(null)
    useEffect(() => { dialog.current?.showModal() }, [])
    const actionText = action.kind === 'session' ? '停止会话' : action.kind === 'stop' ? '停止 Runner' : '启动 Runner'
    return (
        <dialog ref={dialog} onCancel={cancel} aria-labelledby="confirm-title">
            <h2 id="confirm-title">{actionText}</h2>
            <p>{action.kind === 'session'
                ? `停止「${action.title}」的本机会话，正在执行的工作会中断。`
                : action.kind === 'stop'
                    ? '停止本机 Runner，现有对话进程会继续运行。'
                    : '使用本机 HAPI 配置启动后台 Runner。'}</p>
            <div className="actions">
                <button autoFocus onClick={cancel}>取消</button>
                <button className={action.kind === 'start' ? 'primary' : 'danger'} onClick={confirm}>{actionText}</button>
            </div>
        </dialog>
    )
}

function App() {
    const visible = useVisible()
    const [revision, setRevision] = useState(0)
    const runner = useRunner(visible, revision)
    const [mode, setMode] = useState<'conversation' | 'logs'>('conversation')
    const [selection, setSelection] = useState<string | null>(null)
    const [confirmation, setConfirmation] = useState<Action | null>(null)
    const [busy, setBusy] = useState(false)
    const [notice, setNotice] = useState<{ text: string; error?: boolean } | null>(null)

    const rows = runner.data?.sessions ?? []
    const hub = useHub(visible && runner.data !== null, revision, rows)
    const summaries = useMemo(() => new Map(hub.data?.map(item => [item.id, item])), [hub.data])
    const selected = rows.find(row => row.happySessionId === selection) ?? rows[0]
    const selectedSummary = selected ? summaries.get(selected.happySessionId) : undefined
    const runnerStatus = runner.error ? 'unavailable' : runner.data?.status
    const hubOk = !!hub.data && !hub.error
    const refresh = () => setRevision(value => value + 1)

    async function perform(action: Action) {
        setConfirmation(null)
        setBusy(true)
        setNotice(null)
        try {
            if (action.kind === 'session') {
                const status = await invoke<keyof typeof stopLabel>('runner_stop_session', { sessionId: action.id })
                setNotice({ text: stopLabel[status], error: status === 'unknown' || status === 'still_alive' })
            } else {
                const start = action.kind === 'start'
                await invoke('runner_service', { start })
                setNotice({ text: start ? 'Runner 已启动' : 'Runner 已停止' })
            }
        } catch (error) {
            setNotice({ text: errorText(error), error: true })
        } finally {
            setBusy(false)
            refresh()
        }
    }

    async function openSession(id: string) {
        try {
            await invoke('open_hub_session', { sessionId: id })
        } catch (error) {
            setNotice({ text: errorText(error), error: true })
        }
    }

    return (
        <main className="shell">
            <header className="topbar">
                <div className="brand"><span className="mark" aria-hidden="true">⌁</span><h1>HAPI Runner</h1></div>
                <div className="view-switch" aria-label="面板视图">
                    <button aria-pressed={mode === 'conversation'} onClick={() => setMode('conversation')}>会话</button>
                    <button aria-pressed={mode === 'logs'} onClick={() => setMode('logs')}>日志</button>
                </div>
                <button className="refresh" onClick={refresh} disabled={busy}>刷新</button>
            </header>

            <section className="health" aria-label="连接状态">
                <div className="health-cell">
                    <div className="health-title"><Dot color={runnerStatus === 'running' ? 'mint' : runnerStatus === 'unavailable' ? 'amber' : 'neutral'} /><strong>本机 Runner</strong><span>{runnerStatus ? runnerLabel[runnerStatus] : '正在检查'}</span></div>
                    <div className="health-detail">{runner.error ?? runner.data?.detail
                        ?? (runner.data?.pid ? `PID ${runner.data.pid} · ${runner.data.version ?? ''}` : '等待本机状态')}</div>
                    {runnerStatus === 'running' && <div className="runner-memory" aria-label="Runner 内存占用">
                        <span title={memoryDetails(runner.data?.memory.process, 'Runner 后台进程')}>
                            本体 <strong>{memorySize(runner.data?.memory.process)}</strong>
                        </span>
                        <span title={memoryDetails(runner.data?.memory.total, 'Runner 与受管会话的进程合计，已按 PID 去重')}>
                            含会话合计 <strong>{memorySize(runner.data?.memory.total)}</strong>
                        </span>
                    </div>}
                </div>
                <div className="health-cell">
                    <div className="health-title"><Dot color={hubOk ? 'mint' : hub.error ? 'amber' : 'neutral'} /><strong>Hub</strong><span>{hubOk ? '已连接' : hub.error ? '同步失败' : '正在连接'}</span></div>
                    <div className="health-detail">{hub.error ?? (hub.updatedAt ? `同步于 ${time.format(hub.updatedAt)}` : '等待 Hub 数据')}</div>
                </div>
                <div className="health-action">
                    {runnerStatus === 'stopped' && <button className="primary" disabled={busy} onClick={() => setConfirmation({ kind: 'start' })}>启动 Runner</button>}
                    {runnerStatus === 'running' && <button disabled={busy} onClick={() => setConfirmation({ kind: 'stop' })}>停止 Runner</button>}
                </div>
            </section>

            {notice && <div className={notice.error ? 'notice notice--error' : 'notice'} role="status">
                <span>{notice.text}</span><button aria-label="关闭提示" onClick={() => setNotice(null)}>×</button>
            </div>}

            {mode === 'conversation' ? (
                <div className="workspace">
                    <aside className="sidebar">
                        <div className="section-heading"><h2>本机会话</h2><span className="counter">{rows.length}</span></div>
                        <div aria-label="Runner 管理的会话" className="session-list">
                            {rows.map(row => {
                                const id = row.happySessionId
                                const summary = summaries.get(id)
                                const state = activity(summary, !hubOk)
                                const selectedRow = selected?.happySessionId === id
                                return <button key={id} aria-current={selectedRow ? 'true' : undefined}
                                    className="session-row" onClick={() => setSelection(id)}>
                                    <span className="row-title" title={titleFor(summary, id)}>{titleFor(summary, id)}</span>
                                    <span className="row-detail">
                                        <span className="row-state"><Dot color={state.color} />{state.label}</span>
                                        <span className="row-metrics">
                                            <span className="row-pid">PID {row.pid}</span>
                                            <span className="row-footprint"
                                                title={memoryDetails(row.memory?.reading, row.memory?.shared ? '与其他会话共享进程' : '会话进程及其子进程')}>
                                                {row.memory?.shared && <span className="shared-memory">共享 </span>}
                                                <strong>{memorySize(row.memory?.reading)}</strong>
                                            </span>
                                        </span>
                                    </span>
                                </button>
                            })}
                            {rows.length === 0 && <p className="list-empty">{runnerStatus === 'running' ? '当前没有 Runner 管理的会话。' : 'Runner 连接后会显示会话。'}</p>}
                        </div>
                        {runner.data?.heartbeat && <div className="sidebar-footer" title={runner.data.heartbeat}>最近心跳 <span>{runner.data.heartbeat}</span></div>}
                    </aside>
                    {selected ? (
                        <ConversationPane key={selected.happySessionId} row={selected} session={selectedSummary}
                            visible={visible} revision={revision} busy={busy} hubError={hub.error}
                            canStop={runnerStatus === 'running'}
                            stop={() => setConfirmation({ kind: 'session', id: selected.happySessionId, title: titleFor(selectedSummary, selected.happySessionId) })}
                            open={() => void openSession(selected.happySessionId)} />
                    ) : <section className="empty-detail"><h2>选择一个本机会话</h2><p>这里会显示它的最近消息。</p></section>}
                </div>
            ) : <LogPane visible={visible} revision={revision} />}
            {confirmation && <Confirm action={confirmation} cancel={() => setConfirmation(null)} confirm={() => void perform(confirmation)} />}
        </main>
    )
}

type ChatState = {
    data: Conversation | null
    updatedAt: number | null
    error: string | null
    connection: 'connecting' | 'live' | 'offline'
    loading: boolean
}

function ConversationPane({
    row, session, visible, revision, busy, hubError, canStop, stop, open,
}: {
    row: LocalSession; session?: Session; visible: boolean; revision: number; busy: boolean;
    hubError: string | null; canStop: boolean; stop: () => void; open: () => void
}) {
    const [state, setState] = useState<ChatState>({
        data: null, updatedAt: null, error: null, connection: 'connecting', loading: false,
    })
    const scroller = useRef<HTMLDivElement>(null)
    const follow = useRef(true)
    const preserveScroll = useRef<number | null>(null)
    const pending = useRef(false)
    const pendingMore = useRef(false)
    const trigger = useRef<((before?: [number, number, number]) => void) | null>(null)
    const lastRevision = useRef(revision)

    useEffect(() => {
        if (!visible) return
        let disposed = false
        let requestInFlight = false
        let resync = false
        let generation = 0
        let ready = false
        let refreshTimer: number | undefined
        let fallback: number | undefined
        let retryDelay = 1000
        let frame: number | undefined
        let buffered: MessageEvent[] = []
        pending.current = false

        async function load(before?: [number, number, number]) {
            if (requestInFlight) {
                if (!before) resync = true
                return
            }
            window.clearTimeout(fallback)
            window.clearTimeout(refreshTimer)
            refreshTimer = undefined
            const requestGeneration = generation
            requestInFlight = true
            pending.current = true
            const keep = scroller.current?.scrollHeight
            setState(previous => ({ ...previous, loading: true }))
            try {
                const page = await messagesPage(row.happySessionId, before)
                if (disposed || requestGeneration !== generation) return
                if (before && !page.page.reset && keep && scroller.current) {
                    preserveScroll.current = keep
                    follow.current = false
                }
                const events = buffered
                buffered = []
                ready = true
                retryDelay = 1000
                setState(previous => ({
                    ...previous,
                    data: applyFeedBatch(syncPage(previous.data, page, !!before), events),
                    updatedAt: Date.now(),
                    error: null,
                    loading: false,
                }))
            } catch (error) {
                if (!disposed && requestGeneration === generation) {
                    flushEvents()
                    setState(previous => ({ ...previous, error: errorText(error), loading: false }))
                    if (!ready && !resync) {
                        scheduleSync(retryDelay)
                        retryDelay = Math.min(retryDelay * 2, 25000)
                    }
                }
            } finally {
                if (!disposed) {
                    requestInFlight = false
                    pending.current = false
                    pendingMore.current = false
                    if (resync) {
                        resync = false
                        scheduleSync()
                    }
                }
            }
        }

        function scheduleSync(delay = 400) {
            if (refreshTimer !== undefined) return
            refreshTimer = window.setTimeout(() => {
                refreshTimer = undefined
                void load()
            }, delay)
        }

        function flushEvents() {
            frame = undefined
            if (!ready || buffered.length === 0) return
            const events = buffered
            buffered = []
            setState(previous => {
                if (!previous.data) return previous
                const data = applyFeedBatch(previous.data, events)
                return data === previous.data ? previous : { ...previous, data, updatedAt: Date.now() }
            })
        }

        function invalidate() {
            ready = false
            generation += 1
            buffered = []
            // A response started before the invalidation could resurrect retired rows.
            if (requestInFlight) resync = true
            else scheduleSync()
        }

        // If the stream is unavailable, REST can still show the current page.
        fallback = window.setTimeout(() => void load(), 1200)
        trigger.current = before => void load(before)
        const unwatch = watchHub(row.happySessionId, event => {
            if (disposed) return
            if (event.type === 'connected') {
                window.clearTimeout(fallback)
                setState(previous => ({ ...previous, connection: 'live' }))
                if (!event.resumed || !ready) void load()
            } else if (event.type === 'disconnected') {
                setState(previous => ({ ...previous, connection: 'offline', error: event.detail }))
            } else if (event.type === 'reset') {
                invalidate()
                setState({ data: null, updatedAt: null, error: null, connection: 'connecting', loading: false })
            } else if (event.type === 'invalidate' || buffered.length >= 500) {
                invalidate()
            } else {
                buffered.push(event)
                if (ready && !requestInFlight && frame === undefined) {
                    frame = window.requestAnimationFrame(() => {
                        frame = undefined
                        if (!requestInFlight) flushEvents()
                    })
                }
            }
        })
        return () => {
            disposed = true
            trigger.current = null
            pendingMore.current = false
            window.clearTimeout(fallback)
            window.clearTimeout(refreshTimer)
            if (frame !== undefined) window.cancelAnimationFrame(frame)
            unwatch()
        }
    }, [row.happySessionId, visible])

    useEffect(() => {
        if (lastRevision.current !== revision) {
            lastRevision.current = revision
            trigger.current?.()
        }
    }, [revision])

    useLayoutEffect(() => {
        const view = scroller.current
        if (!view) return
        if (preserveScroll.current !== null) {
            view.scrollTop += view.scrollHeight - preserveScroll.current
            preserveScroll.current = null
        } else if (follow.current) {
            view.scrollTop = view.scrollHeight
        }
    }, [state.data])

    const rows = useMemo(() => [...(state.data?.rows.values() ?? [])].sort(compareMessages).flatMap(message => {
        const view = message.preview
        return view && (view.tone !== 'user' || message.invokedAt !== null) ? [{ message, view }] : []
    }), [state.data])
    const cursor = state.data?.page
    const older = !!cursor?.hasMore && cursor.nextBeforeAt !== null && cursor.nextBeforeSeq !== null
        && (state.data?.rows.size ?? 0) < 400

    function loadOlder() {
        if (pending.current || pendingMore.current || !trigger.current || !cursor || !older) return
        pendingMore.current = true
        trigger.current([cursor.nextBeforeAt!, cursor.nextBeforeSeq!, cursor.epoch])
    }

    return (
        <section className="detail">
            <header className="detail-heading">
                <div className="title-field">
                    <h2 title={titleFor(session, row.happySessionId)}>{titleFor(session, row.happySessionId)}</h2>
                    <div className="detail-path" title={session?.metadata?.path ?? undefined}>
                        {[session?.metadata?.flavor, session?.metadata?.path || `PID ${row.pid} · ${row.happySessionId.slice(0, 8)}`].filter(Boolean).join(' · ')}
                    </div>
                </div>
                <div className="actions">
                    <button onClick={open}>在 HAPI 中打开 ↗</button>
                    <button className="danger-quiet" disabled={busy || !canStop} onClick={stop}>停止会话</button>
                </div>
            </header>
            <div className="transcript-meta">
                <span><Dot color={state.connection === 'live' ? 'mint' : state.connection === 'offline' ? 'amber' : 'neutral'} />
                    {state.connection === 'live' ? '实时消息' : state.connection === 'offline' ? '实时连接已断开' : '正在连接实时消息'}</span>
                {state.updatedAt !== null && <span>更新于 {time.format(state.updatedAt)}</span>}
            </div>
            {state.error && <p className="transcript-error" role="status">{state.error}</p>}
            <div className="transcript" ref={scroller} onScroll={event => {
                const target = event.currentTarget
                follow.current = target.scrollHeight - target.scrollTop - target.clientHeight < 48
            }}>
                {older && <button className="older" onClick={loadOlder} disabled={state.loading}>查看更早消息</button>}
                {rows.map(({ message, view }) => <article className={`message message--${view.tone}`} key={message.id}>
                    <header><strong>{view.author}</strong><time>{time.format(message.createdAt)}</time></header>
                    <div>{view.text}</div>
                </article>)}
                {rows.length === 0 && <p className="empty-messages">{state.loading
                    ? '正在读取最近消息…'
                    : state.error || hubError ? '聊天暂不可用。' : '近期没有可预览的文本消息。'}</p>}
            </div>
        </section>
    )
}

function LogPane({ visible, revision }: { visible: boolean; revision: number }) {
    const log = useLog(visible, revision)
    const view = useRef<HTMLPreElement>(null)
    const follow = useRef(true)
    useLayoutEffect(() => {
        if (view.current && follow.current) view.current.scrollTop = view.current.scrollHeight
    }, [log.data])
    return <section className="log-pane">
        <div className="section-heading"><h2>Runner 日志</h2>{log.updatedAt && <span>更新于 {time.format(log.updatedAt)}</span>}</div>
        {log.error && <p className="transcript-error" role="status">{log.error}</p>}
        <pre ref={view} onScroll={event => {
            const box = event.currentTarget
            follow.current = box.scrollHeight - box.scrollTop - box.clientHeight < 48
        }}>{log.data || (log.error ? '' : '正在读取日志…')}</pre>
    </section>
}

const root = document.getElementById('root')
if (root) createRoot(root).render(<App />)
