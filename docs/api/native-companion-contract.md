---
description: "Contract for native companion apps (Android phone, Wear OS and iOS) that pair with a HAPI hub and receive push notifications."
---

# Native companion API contract (phone + Wear + iOS)

**Audience:** Implementers of native companion apps (Android phone via FCM or vivo test push, Wear OS via FCM, iOS via APNs) that pair with a hapi hub.

**Auth:** Exchange the pairing `code` / CLI access token with `POST /api/auth`:
`{ "accessToken": "<code>" }`. Use the returned JWT as `Authorization: Bearer <token>`
for device registration and session actions. `POST /api/bind` is only for Telegram Mini App
binding (requires Telegram `initData`).

## Scope

A companion implementing this contract is a **native client to the same hub the PWA talks to**, surfacing notifications and reply / approve actions on a phone or wearable. The hub may run on the operator's development machine or a separate host; agents execute on their CLI/Runner machines.

This page specifies background push. The repository's iOS and Android phone
apps also provide interactive sessions and chat; see the [native app guide](../guide/native-apps.md)
and [client contract](./client-contract/index.md). The hub retains direct-FCM
support for `wear` registrations; the repository does not include a Wear OS app.

---

## Native device registration

### Register

`POST /api/devices/register`

```json
{
  "token": "<fcm-registration-token>",
  "platform": "phone",
  "deviceId": "<stable-install-id>",
  "pushKey": "<base64 of 32 device-generated random bytes>",
  "preferences": {
    "ready": true,
    "permissionRequest": true,
    "inputRequest": true,
    "modelError": true
  }
}
```

`platform`: `"phone"` | `"wear"` | `"ios"` | `"vivo"`. Tokens are opaque
provider tokens; `vivo` supplies the SDK's `regId`, not an FCM token.

`pushKey`: required for iOS, vivo and Android relay delivery. New Android phone
clients always provide it. Phone registrations without it remain valid for
direct FCM; supplied phone keys must decode to exactly 32 bytes. Wear ignores
this field. The hub canonicalizes and stores phone/iOS keys in the existing
registry (including vivo).

`preferences`: optional per-device event filter (`ready`, `permissionRequest`,
`inputRequest`, `modelError`). Omitted keys within `preferences` default to
`true`; omitting `preferences` altogether preserves any previously stored
filter on re-registration (defaulting to all enabled on first insert). Unknown
future event types remain enabled.

`deviceId`: any string of 1-128 characters chosen by the client (does not have to be a UUID). Must be stable across re-registrations of the same install.

**Response:** `{ "ok": true, "hubId": "<stable-hub-uuid>" }` (`hubId` is omitted on older hubs)

Upsert on `(namespace, deviceId, platform)` - same device re-registering replaces its push token.
Android phone providers (`phone`, `vivo`) are mutually exclusive for the same
`(namespace, deviceId)`: registering one removes the other provider's binding.
Other installs, namespaces, Wear and iOS registrations remain unchanged.

### Unregister

`DELETE /api/devices/register`

```json
{
  "token": "<fcm-registration-token>"
}
```

---

## Outbound push (hub → device)

The hub dispatches native notifications independently of PWA visibility.
Android uses direct FCM, an encrypted relay or opt-in vivo test push depending on hub/app configuration;
iOS uses APNs or the encrypted relay. A successful FCM, APNs or native relay
send to at least one device suppresses the default Web Push for that event
and namespace. Web subscriptions with **Always send a system notification
when a turn finishes** enabled still receive Web Push for ready events.
Successful vivo sends allow Web Push to continue. Missing registrations,
missing relay encryption keys and failed sends leave the Web Push fallback
available. Provider acceptance can precede handset delivery.

### Common notification data

| Key | Example | Purpose |
|-----|---------|---------|
| `type` | `ready` | `ready`, `permission-request`, `input-request`, `model-error` |
| `sessionId` | uuid | Target session |
| `sessionName` | string | Display name (`agent - project`) |
| `url` | `/sessions/{id}` | Deep link path |
| `requestId` | request-id | Pending request map key: approve/deny for permission, correlation only for input |
| `title` | string | Notification title |
| `body` | string | Notification body |
| `severity` | `info` | `info` (ready/input), `warning` (permission), `error` (`model-error`) |
| `contractVersion` | `1` | Present on every message; see [Versioning](#versioning) |
| `notifySummary` | JSON string | Only on `ready`: parsed `AGENT_NOTIFY_SUMMARY` line from agent text, when present |
| `tag` | `model-error-<sessionId>-<eventId>` | Coalescing identity. Required for `model-error` so distinct errors do not overwrite. Clients must prefer `tag` over reconstructing `type-<sessionId>`. |
| `hubId` | uuid | Stable UUID identifying the originating hub (also advertised by `GET /health` and `POST /api/devices/register`). Enables O(1) multi-hub routing; absent on older hubs. |

Direct FCM is data-only. Android relay messages contain the encrypted wrapper
below; after decryption the same data contract drives rendering and actions.
vivo uses only the encrypted minimal tap subset described below, with generic
system-rendered text rather than this full presentation/action payload.

### Questions (`input-request`)

User questions are not tool approvals. The hub emits `input-request` for
`request_user_input`, `AskUserQuestion`, `ask_user_question`, and
`CursorAskQuestion` (including the known `functions.` wrapper). Plan approval
(`ExitPlanMode`), async tools and arbitrary MCP name suffixes are not classified
as questions.

The title is `<agent> needs your input`. The body starts with the first readable
question (falling back to its `header`), then `+N more question(s)` for remaining
readable questions, then the session name. Whitespace is flattened within each
line. The body is capped at 280 Unicode code points, with at most 80 for the
session name, truncating only at grapheme boundaries. No options, prefilled
answers, protocol IDs or raw tool arguments appear in the preview. Malformed
input falls back to `Open the session to view and answer the question.`

Clients render this type with **tap-to-open only**: no Allow/Deny and no ordinary
message Reply, even when `requestId` is present. Users answer using the existing
session question form. Android routes it to the separate `input_requests`
HIGH-importance channel; iOS assigns no action category. Apple Watch currently
mirrors the preview, with answering left to the phone (no watchOS app or inline
answer flow). The `input-request-<sessionId>` identity keeps questions separate
from permission notifications.

This is an additive type in contract version 1. Existing unknown-type handling
already renders title/body without type-specific actions. The hub retains the
current first-pending selection and debounce behavior; this does not change
request scheduling, answer APIs or notification withdrawal.

### Client actions (native - not hub)

| User action | Hub API |
|-------------|---------|
| Send text | `POST /api/sessions/:id/messages` `{ "text": "...", "localId": "..." }` |
| Allow | `POST /api/sessions/:id/permissions/:requestId/approve` |
| Deny | `POST /api/sessions/:id/permissions/:requestId/deny` |

Permission replies return HTTP 409 when the runner reports the request is no longer pending. If the runner rejects the submitted decision or answer, the hub returns HTTP 502 with its error text. Clients can keep the pending card open for a corrected reply.

`localId` is optional in the send-message body - an opaque client-generated id for reconciling the locally shown message with the server-echoed one. When omitted, the hub mints one.

The REST send endpoint stamps `sentFrom: 'webapp'` server-side for native
and web sends alike; clients do not send a `sentFrom` field. See
[Messages](./client-contract/rest.md#messages).

---

## Android relay

The official Android app includes the maintainer's Firebase client
configuration. A current hub without private Firebase credentials sends to
`https://push.hapi.run`; users only pair and allow notifications. Google Play
services and FCM network access are still required. Runtime Firebase project
provisioning and Wear relay delivery are outside this version.

The app persists one `deviceId` and random `pushKey` in a dedicated
Keystore-encrypted preference file, excluded from backup and device transfer.
Registration happens only after persistence succeeds. The first upgrade from
the old DataStore ID registers a new identity; token deduplication removes
the old row. Token rotation preserves the key and ID. Registration fans out
to all paired hubs on start, pairing, token rotation and worker retries.

The hub uses the same [encrypted envelope](#encrypted-envelope) as iOS.
`POST {relayUrl}/v1/push` carries:

```json
{"platform":"android","token":"<opaque FCM token>","envelope":"<base64>","priority":10}
```

FCM sends only string-valued `data: {"hapi_v":"1","hapi_e":"<envelope>"}`,
with Android priority `HIGH` (`NORMAL` for relay priority `5`) and the
configured `restricted_package_name`. No `notification` or `collapse_key`
is sent. The existing FCM default TTL is retained. Android decrypts locally,
then passes the v1 fields to the existing renderer, action workers and
session-open/suppress-when-open logic. A present encrypted marker with an
unknown version, missing key, malformed JSON or failed authentication is
dropped, never interpreted as plaintext. Unwrapped direct-FCM data remains
supported.

The encrypted envelope is capped at 3200 Base64 bytes. If needed, the hub
removes `notifySummary`, then falls back to a minimal `HAPI / New activity`
notification retaining type, session ID, request ID and contract version.
It never truncates ciphertext or action IDs. If even the minimum exceeds the
cap, the send fails and the registration is retained.

Relay `410 unregistered` prunes the token. `413`, `429`, `501`, auth/network
errors and Firebase project mismatch retain it. The relay does not enqueue
or retry sends. The relay and Google see tokens and delivery metadata but
cannot read notification content; the private direct-FCM path retains its
existing plaintext payload.

---

## Android vivo test push

Manual tests are available in web **Settings → General → Companion → Push
devices** through the authenticated, namespace-scoped
[`GET /api/devices` and `POST /api/devices/test`](./client-contract/rest.md#devices-android--ios-push).
Tests reuse the configured sender, select one device, and send fixed generic
text with encrypted `type: "test"` and synthetic session ID
`__hapi_push_test__`. Android test taps only open the app. The test endpoint
reports provider acceptance, not delivery, and applies a 10-second cooldown
including failed sends. The same endpoint supports FCM/Android relay tests;
iOS tests are not yet supported.

Registration uses `platform: "vivo"`, the SDK `regId`, the same stable install
ID and a required Base64 32-byte `pushKey`. The Android provider registry
selects vivo only when configured on a supported brand and explicitly enabled
by the user; otherwise it selects available FCM. Switching unregisters the
old channel best-effort and registers the new one with every paired hub.

The hub adapter is disabled by default. Set `HAPI_VIVO_PUSH=test` and matching
`VIVO_APP_ID`, `VIVO_APP_KEY`, `VIVO_APP_SECRET`. It authenticates directly to
vivo and calls the single-device API with `pushMode: 1`, category `TODO`.
Unpublished/restricted applications are limited to 1000 test messages per app
per day, online devices only, with no offline caching. Provider acceptance
does not prove device receipt; no production entitlement or force-stop
delivery is guaranteed.

vivo's system renderer cannot decrypt custom text, so the visible title/body
are always generic HAPI activity text. `skipType: 4` opens the exported
`app.hapi.companion.MainActivity` in package `run.hapi.companion` through
`hapicompanion://push`. Its intent extras are string `hapi_v: "1"` and
`hapi_e: "<envelope>"`. The [encrypted envelope](#encrypted-envelope) contains
only `{sessionId, type, contractVersion}`. An intent longer than 2048 characters
fails the send; ciphertext is never truncated. Invalid envelopes are dropped.
Session names, chat content, paths, request IDs and summaries are not sent
in plaintext. There are no inline reply or approval actions. Taps retain the
existing Android active-hub-only session navigation behavior.

Only explicit matching-token unsubscribe evidence prunes a registration.
Authentication, quota, permission, project mismatch and network errors retain
it. The adapter does not queue offline messages or automatically resend
notifications. SDK registration retries are independent of delivery retries.

See [Android configuration](../../android/README.md#vivo-test-push) and vivo's
[test-message documentation](https://dev.vivo.com.cn/documentCenter/doc/735).

---

## iOS (APNs)

iOS is a first-class native companion with the **same notification contract**
as Android, delivered over APNs instead of FCM. Like Android relay delivery,
the payload is **end-to-end encrypted**: neither Apple nor the optional hapi push relay
can read notification content (PUSH SPEC v1).

### Registration

`POST /api/devices/register`

```json
{
  "token": "<hex-apns-device-token>",
  "platform": "ios",
  "deviceId": "<stable-install-id>",
  "pushKey": "<base64 of 32 device-generated random bytes>"
}
```

- `token`: the hex-encoded APNs device token from `didRegisterForRemoteNotificationsWithDeviceToken`.
- `pushKey`: **required for `ios`** - 32 random bytes generated on-device
  (e.g. `SecRandomCopyBytes`), base64-encoded. This is the per-device E2E
  encryption key; the hub validates it decodes to exactly 32 bytes and
  rejects the registration otherwise. Keep it in the Keychain (shared with
  the Notification Service Extension via a Keychain access group). Both
  iOS targets declare `$(AppIdentifierPrefix)run.hapi.companion.push` in
  `keychain-access-groups`; no App Group container is used for this key.
  Rotate it by re-registering.
- Upsert on `(namespace, deviceId, platform)`, same as Android. Unregister
  is the same `DELETE /api/devices/register` `{ "token": ... }`.

### Encrypted envelope

The plaintext is the exact [data payload](#data-payload-all-platforms) JSON
(`type`, `sessionId`, `sessionName?`, `url?`, `title`, `body`, `severity?`,
`contractVersion`, `requestId?`, `notifySummary?`), serialized as
**canonical JSON** - recursively sorted object keys, no whitespace, absent
optional fields omitted.

Encryption: **AES-256-GCM** with the device's `pushKey`:

```
envelope = base64( nonce(12 random bytes) || ciphertext || tag(16 bytes) )
AAD      = ASCII "hapi-push-v1"
```

Golden test vector (key `0x00..0x1f`, nonce `0x00..0x0b`):
[`shared/fixtures/push/envelope-v1.json`](https://github.com/tiann/hapi/blob/main/shared/fixtures/push/envelope-v1.json) -
the iOS implementation must reproduce it byte-for-byte.

### APNs request (what the device receives)

```json
{
  "aps": {
    "mutable-content": 1,
    "alert": { "title": "HAPI", "body": "New activity" },
    "sound": "default"
  },
  "hapi": { "v": 1, "e": "<envelope>" }
}
```

The generic `"HAPI / New activity"` alert is the no-decrypt fallback. The
app's **Notification Service Extension** (invoked via `mutable-content: 1`)
decrypts `hapi.e` with the Keychain `pushKey` and replaces title/body with
the real content; `hapi.v` is the envelope version (currently `1`).

Delivery headers: `apns-push-type: alert`, `apns-priority: 10`,
`apns-expiration: 0`, `apns-collapse-id: "<type>-<sessionId>"` (or the
payload `tag` when present, e.g. `model-error-<sessionId>-<eventId>`),
truncated to 64 bytes - so newer notifications for the same coalescing
identity replace older ones.

### Transports: self-host (direct APNs) vs official relay

The hub picks one of two transports via `HAPI_IOS_PUSH` (or the
`iosPushMode` field in `~/.hapi/settings.json` — every variable below has a
settings.json equivalent, see [Environment](#environment-hub-operator)):

| Mode | Who talks to Apple | Requirements |
|------|--------------------|--------------|
| `relay` (default) | The hapi push relay (`https://push.hapi.run`), which holds the APNs credentials for the official app | none |
| `apns` | The hub itself, over HTTP/2 with an ES256 provider JWT | Apple developer account: `.p8` auth key, key id, team id, bundle id |
| `off` | nobody | - |

```bash
# default: official relay (zero setup)
HAPI_IOS_PUSH=relay
HAPI_PUSH_RELAY_URL=https://push.hapi.run   # override for a self-hosted relay

# self-host: direct APNs, no relay involved
HAPI_IOS_PUSH=apns
APNS_KEY_P8_PATH=/path/to/AuthKey_XXXXXXXXXX.p8
APNS_KEY_ID=XXXXXXXXXX
APNS_TEAM_ID=YYYYYYYYYY
APNS_BUNDLE_ID=your.ios.bundle.id
APNS_ENV=production   # or sandbox (Xcode/dev builds)
```

Direct APNs credentials must match the app's signing developer account and
bundle ID, and `APNS_ENV` must match the environment of its device token.
Changing the developer account or bundle ID for a self-build requires matching
provider configuration; the official relay's credentials cannot deliver to
an arbitrary self-signed app. A self-hosted relay must use matching credentials
as well. See the [iOS build instructions](https://github.com/tiann/hapi/blob/main/ios/README.md#push-notifications).

Relay protocol (for self-hosted relays): `POST {relayUrl}/v1/push` with
`{"platform":"ios","token":"<hex>","envelope":"<base64>","collapseId":"...","priority":10}`;
responses `200 {ok:true}`, `410 {ok:false,"code":"unregistered"}` (hub prunes
the device row), `413` / `429` treated as transient.

Dead-token handling mirrors FCM: APNs `410 Unregistered` or
`400 BadDeviceToken` (and relay `410`) unregister the device row; transient
errors (auth, throttle, 5xx, network) never do.

### Privacy

The notification plaintext exists only on the hub and on the paired device.
Apple's push infrastructure and the relay (official or self-hosted) see
**ciphertext plus routing metadata only** (APNs token, collapse id, timing,
size). The `pushKey` never leaves the device except to the operator's own
hub over the authenticated registration call. Operators who prefer zero
third-party involvement beyond Apple run `HAPI_IOS_PUSH=apns`.

Like the FCM channel, iOS push fires unconditionally for registered devices
and suppresses the default Web Push fallback for the namespace when a send
succeeds. Web subscriptions that opt in to always receiving ready
notifications still receive those events.

---

## Environment (hub operator)

| `HAPI_ANDROID_PUSH` | Behavior |
|---|---|
| `auto` (default) | Configured `FCM_SERVICE_ACCOUNT_PATH`: direct FCM; otherwise official relay |
| `relay` | Force the relay, ignoring private Firebase credentials |
| `fcm` | Require private Firebase credentials, direct phone/Wear delivery |
| `off` | Disable FCM/relay Android and Wear push (vivo is configured independently) |

```bash
# Default: no Firebase configuration needed for official Android apps.
HAPI_ANDROID_PUSH=auto
HAPI_PUSH_RELAY_URL=https://push.hapi.run

# Private-project builds must match the service account's Firebase project.
HAPI_ANDROID_PUSH=fcm
FCM_SERVICE_ACCOUNT_PATH=/path/to/service-account.json
```

The Firebase project ID comes from the service-account JSON. Missing/broken
explicit credentials or an unknown Android mode disable the channel with a
diagnostic; they never silently switch private tokens to the official
project. One hub selects one Android transport/project; mixing builds from
different Firebase projects is unsupported. iOS transport selection
(`HAPI_IOS_PUSH`, `APNS_*`) and vivo (`HAPI_VIVO_PUSH`, `VIVO_APP_*`) are independent. The push relay does not depend on
whether the hub's network tunnel (`--relay`) is enabled.

Push configuration follows the hub-wide rule (env > `settings.json` >
default; an env value is persisted into `~/.hapi/settings.json` on first
sight, so the variable only has to be passed once). settings.json keys:
`androidPushMode`, `fcmServiceAccountPath`, `iosPushMode`, `iosPushRelayUrl`, `apnsKeyP8Path`,
`apnsKeyId`, `apnsTeamId`, `apnsBundleId`, `apnsEnv`,
`vivoPushMode`, `vivoAppId`, `vivoAppKey`, `vivoAppSecret`. Credentials are
persisted in the owner-only settings file; protect its backups as secrets. The historical
`iosPushRelayUrl` setting supplies the shared URL for both platforms. Path
values may use `~`.

The native push channel is **opt-in**: operators who don't run a companion
app keep their existing Web Push delivery. A successful FCM, APNs or native
relay send suppresses default Web Push delivery for the namespace. Web
subscriptions that opt in to always receiving ready notifications still
receive those events.

---

## Versioning

Contract version **1**. Breaking changes require `data.contractVersion` in FCM payload and doc update.
