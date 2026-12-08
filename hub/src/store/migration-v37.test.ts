import { expect, it, spyOn } from 'bun:test'
import { Database } from 'bun:sqlite'
import { mkdtempSync, rmSync } from 'node:fs'
import { tmpdir } from 'node:os'
import { join } from 'node:path'
import { SCHEMA_VERSION, Store } from '.'

it.each([36, 37])('backfills null session_job run_id when upgrading a v%i database', (version) => {
    const dir = mkdtempSync(join(tmpdir(), 'hapi-job-runid-v37-migration-'))
    const log = spyOn(console, 'log').mockImplementation(() => {})
    try {
        const path = join(dir, 'hub.db')
        const seed = new Store(path)
        const { id } = seed.sessions.getOrCreateSession('legacy', { path: '/tmp' }, null, 'default')
        seed.close()
        expect(log).not.toHaveBeenCalled()

        const legacy = new Database(path)
        const now = Date.now()
        legacy.exec(`
            ALTER TABLE fcm_devices DROP COLUMN preferences_json;
            DROP TABLE session_receipts;
            PRAGMA user_version = ${version};
        `)
        legacy.prepare(`
            INSERT INTO push_subscriptions (namespace, endpoint, p256dh, auth, created_at, always_notify_on_ready)
            VALUES ('default', 'https://push.example/completion', 'key', 'auth', 1, 1)
        `).run()
        legacy.prepare(
            `INSERT INTO session_jobs (
                session_id, job_key, label, status, done, total, remaining, unit, detail,
                run_id, wake_on_terminal, wake_prompt, wake_emitted_run_id,
                heartbeat_at, started_at, updated_at
             ) VALUES (?, 'stale', 'stale', 'running', NULL, NULL, NULL, NULL, NULL,
                       NULL, 0, NULL, NULL, ?, ?, ?)`
        ).run(id, now - (20 * 60 * 1000), now - (20 * 60 * 1000), now - (20 * 60 * 1000))
        legacy.close()

        const migrated = new Store(path)
        try {
            expect(log.mock.calls).toEqual([
                [`[Store] Migrating database schema from v${version} to v${SCHEMA_VERSION}...`],
                [`[Store] Database schema migration complete (v${version} to v${SCHEMA_VERSION}).`]
            ])
            const internalDb = (migrated as unknown as { db: Database }).db
            expect((internalDb.prepare('PRAGMA user_version').get() as { user_version: number }).user_version).toBe(SCHEMA_VERSION)
            expect(migrated.push.getPushSubscriptionsByNamespace('default')[0]?.alwaysNotifyOnReady).toBe(true)
            const job = migrated.sessionJobs.get(id, 'stale')
            expect(job?.runId).toMatch(
                /^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$/i
            )
            const primary = migrated.sessionJobs.getPrimaryRunning(id)
            expect(primary?.runId).toBe(job?.runId)
        } finally {
            migrated.close()
        }
    } finally {
        log.mockRestore()
        Bun.gc(true)
        rmSync(dir, { recursive: true, force: true, maxRetries: 10, retryDelay: 50 })
    }
})

it.each([36, 39])('preserves subscriptions from v%i and updates the completion preference per endpoint and namespace', (version) => {
    const dir = mkdtempSync(join(tmpdir(), 'hapi-push-v37-'))
    try {
        const path = join(dir, 'hub.db')
        new Store(path).close()
        const legacy = new Database(path)
        try {
            legacy.exec(`ALTER TABLE push_subscriptions DROP COLUMN always_notify_on_ready; PRAGMA user_version = ${version};`)
            legacy.prepare(`
                INSERT INTO push_subscriptions (namespace, endpoint, p256dh, auth, created_at)
                VALUES ('default', 'https://push.example/endpoint', 'key', 'auth', 1)
            `).run()
        } finally {
            legacy.close()
        }
        const store = new Store(path)
        try {
            const subscription = { endpoint: 'https://push.example/endpoint', p256dh: 'key', auth: 'auth' }
            expect(store.push.getPushSubscriptionsByNamespace('default')).toMatchObject([
                { ...subscription, alwaysNotifyOnReady: false }
            ])
            store.push.addPushSubscription('default', { ...subscription, alwaysNotifyOnReady: true })
            store.push.addPushSubscription('other', subscription)
            store.push.addPushSubscription('default', subscription)
            expect(store.push.getPushSubscriptionsByNamespace('default')[0]?.alwaysNotifyOnReady).toBe(true)
            expect(store.push.getPushSubscriptionsByNamespace('other')[0]?.alwaysNotifyOnReady).toBe(false)
            store.push.addPushSubscription('default', { ...subscription, alwaysNotifyOnReady: false })
            expect(store.push.getPushSubscriptionsByNamespace('default')[0]?.alwaysNotifyOnReady).toBe(false)
        } finally {
            store.close()
        }
    } finally {
        Bun.gc(true)
        rmSync(dir, { recursive: true, force: true, maxRetries: 10, retryDelay: 50 })
    }
})
