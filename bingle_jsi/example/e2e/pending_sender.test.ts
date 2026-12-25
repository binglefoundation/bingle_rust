/// <reference types="detox" />
/**
 * Shared pending-message sender e2e for the bingle_jsi Detox harness (issue #283).
 *
 * Always inits with `send_pending_messages: true`, so queued messages go through the bingle_local
 * `PendingSender` rather than the legacy JSI processing loop, over the real TypeScript → native →
 * Rust path. Covers delivery (with the echo), a message to an offline recipient staying pending
 * with a retryable cause, and the local store staying responsive while such a send is in flight
 * (the sender records outcomes without holding the local store's lock).
 *
 * Backend + credentials come from the environment (staged by run_e2e_ios.sh / run_e2e_android.sh);
 * the suite skips cleanly without them:
 *   BINGLE_E2E_BACKEND, BINGLE_E2E_NODE_FILE, BINGLE_E2E_STUN_FILE, BINGLE_E2E_PASSPHRASE,
 *   BINGLE_E2E_HANDLE, BINGLE_E2E_ECHO_TO   as for messaging.test.ts
 *   BINGLE_E2E_OFFLINE_HANDLE               (optional) a handle registered but offline; the
 *                                           offline cases skip when unset
 *   BINGLE_E2E_STORE_FORWARD=1              (optional) also turn on store-and-forward, so a
 *                                           failed send is posted to the recipient's Mailbox (the
 *                                           case where holding the store's lock would block the
 *                                           app), and run the offline-window case (#278). The
 *                                           node is discovered on-chain from the node file's app
 *                                           id. On localnet the provisioner sets this when it
 *                                           starts its Sidewinder node (#284); see
 *                                           harness.storeForwardConfig.
 */
import {describe, it, beforeAll, afterAll} from '@jest/globals';
import assert from 'assert';
import {
  call,
  textOf,
  sleep,
  resolveNetworkInputs,
  localStatePath,
  storeForwardConfig,
} from './harness';

const backend = process.env.BINGLE_E2E_BACKEND || 'testnet';
const passphrase = process.env.BINGLE_E2E_PASSPHRASE || '';
const handle = process.env.BINGLE_E2E_HANDLE || '';
const echoTo = process.env.BINGLE_E2E_ECHO_TO || '';
const nodeFile = process.env.BINGLE_E2E_NODE_FILE || '';
const stunFile = process.env.BINGLE_E2E_STUN_FILE || '';
const offlineHandle = process.env.BINGLE_E2E_OFFLINE_HANDLE || '';
const storeForwardInit = storeForwardConfig();
const storeForward = storeForwardInit != null;

const haveCreds = passphrase && handle && echoTo && nodeFile;
const describeOrSkip = haveCreds ? describe : describe.skip;
const itWithOffline = offlineHandle ? it : it.skip;
const itWithStoreForward = offlineHandle && storeForward ? it : it.skip;

const LISTEN_TIMEOUT = 90000;
const DELIVER_TIMEOUT = 120000;
const ECHO_TIMEOUT = 120000;
const FAIL_TIMEOUT = 90000;
// How much slower than an idle call a local-store call may be while a send is in flight. The
// harness round trip itself takes around a second, so this allows for its jitter only.
const RESPONSIVE_MARGIN_MS = 2000;
// Inside the recipient-offline window (issue #278) a send skips the direct attempt and its connect
// and relay timeouts, so the hand-off to the Mailbox is quick. The Mailbox post itself is a
// network round trip, hence a few seconds rather than instant.
const WINDOW_HANDOFF_MS = 15000;

async function waitForFeed(substring: string, timeoutMs: number): Promise<void> {
  const start = Date.now();
  while (Date.now() - start < timeoutMs) {
    if ((await textOf('event-feed')).includes(substring)) {
      return;
    }
    await sleep(1000);
  }
  throw new Error(`event feed never contained "${substring}" within ${timeoutMs}ms`);
}

/** Poll getMessages until our outbound message with `text` satisfies `done`. */
async function waitForMessage(
  text: string,
  timeoutMs: number,
  done: (m: any) => boolean,
  what: string,
): Promise<any> {
  const start = Date.now();
  while (Date.now() - start < timeoutMs) {
    const messages = await call({method: 'getMessages', args: []});
    const m = messages.find((x: any) => x.text === text && x.sender_handle === handle);
    if (m && done(m)) {
      return m;
    }
    await sleep(1500);
  }
  throw new Error(`message "${text}" did not ${what} within ${timeoutMs}ms`);
}

/** Wall-clock time of one harness call, in milliseconds. */
async function timeCall(method: string): Promise<number> {
  const start = Date.now();
  await call({method, args: []});
  return Date.now() - start;
}

describeOrSkip(`bingle_jsi shared pending-message sender (${backend})`, () => {
  beforeAll(async () => {
    await device.launchApp({newInstance: true});
    await device.disableSynchronization();
    await waitFor(element(by.id('app-ready')))
      .toHaveText('ready')
      .withTimeout(30000);

    const net = await resolveNetworkInputs(nodeFile, stunFile);
    await call({
      method: 'init',
      args: [
        {
          handle,
          passphrase,
          node_file: net.node_file,
          stun_servers: net.stun_servers,
          local: localStatePath(`bingle_e2e_pending_sender_${Date.now()}.json`),
          send_pending_messages: true,
          ...(storeForwardInit ?? {}),
        },
      ],
    });
    await call({method: 'importKeypair', args: [passphrase]});
    await call({method: 'setMessageCallback', args: []});
    await call({method: 'setListeningCallback', args: []});
    await call({method: 'start', args: []});
    try {
      await waitForFeed('onListening true', LISTEN_TIMEOUT);
    } catch (e) {
      // eslint-disable-next-line no-console
      console.log('DIAG event-feed at listening timeout:\n' + (await textOf('event-feed')));
      throw e;
    }
  });

  afterAll(async () => {
    try {
      await call({method: 'stop', args: []});
    } catch (_e) {
      // ignore
    }
  });

  it('delivers a queued message to the echo peer and receives the echo', async () => {
    const text = `e2e-pending-sender ${Date.now()}`;
    await call({method: 'queueMessage', args: [[echoTo], text]});

    const sent = await waitForMessage(
      text,
      DELIVER_TIMEOUT,
      m => (m.progress ?? 0) >= 1.0,
      'deliver',
    );
    assert.ok(sent.failure_kind == null, `delivered message has failure_kind ${sent.failure_kind}`);
    assert.strictEqual(sent.delivery_route, 'Direct', `delivered message route ${sent.delivery_route}`);
    await waitForFeed(`Echo: ${text}`, ECHO_TIMEOUT);
  });

  itWithOffline('keeps a message to an offline recipient pending with a retryable cause', async () => {
    const text = `e2e-pending-offline ${Date.now()}`;
    await call({method: 'queueMessage', args: [[offlineHandle], text]});

    const failed = await waitForMessage(
      text,
      FAIL_TIMEOUT,
      m => m.failure_kind != null || (storeForward && (m.progress ?? 0) >= 1.0),
      'gain a failure_kind or be handed off',
    );
    if (storeForward && failed.failure_kind == null) {
      // Handed off to the recipient's Mailbox: complete with no failure.
      assert.strictEqual(failed.progress, 1.0);
      assert.strictEqual(failed.delivery_route, 'StoreAndForward');
      // The envelope's suite protected it, not a DTLS session (issue #295).
      assert.strictEqual(
        failed.cipher_suite,
        'HPKE[DHKEM(X25519, HKDF-SHA256), HKDF-SHA256, ChaCha20-Poly1305]',
      );
      assert.ok(failed.protocol_version == null && failed.key_exchange_group == null);
      return;
    }
    const retryable = await call({
      method: 'failureKindIsRetryable',
      args: [failed.failure_kind],
    });
    assert.strictEqual(retryable, true, `expected a retryable cause, got ${failed.failure_kind}`);
    assert.ok((failed.progress ?? 1) < 1.0, 'a retryable failure stays pending');
    assert.ok(failed.delivery_route == null, 'a pending send has no delivery route');
    // A pending send reports no protection yet (issue #295).
    assert.ok(
      failed.cipher_suite == null && failed.protocol_version == null && failed.key_exchange_group == null,
      'a pending send reports no session',
    );
  });

  itWithOffline('keeps the local store responsive while a send is in flight', async () => {
    // Baseline: local-store calls with nothing in flight.
    const idleMessages = await timeCall('getMessages');
    const idleContacts = await timeCall('getContacts');

    // Queue to the offline recipient: the send waits out connect/relay timeouts (and, with the
    // store-and-forward gate on, posts to the Mailbox) while we call into the local store.
    const text = `e2e-pending-busy ${Date.now()}`;
    await call({method: 'queueMessage', args: [[offlineHandle], text]});
    await sleep(500);
    const busyMessages = await timeCall('getMessages');
    const busyContacts = await timeCall('getContacts');

    assert.ok(
      busyMessages <= idleMessages + RESPONSIVE_MARGIN_MS,
      `getMessages took ${busyMessages}ms during a send (idle ${idleMessages}ms)`,
    );
    assert.ok(
      busyContacts <= idleContacts + RESPONSIVE_MARGIN_MS,
      `getContacts took ${busyContacts}ms during a send (idle ${idleContacts}ms)`,
    );
  });

  itWithStoreForward(
    'hands messages to an offline recipient to their Mailbox, skipping direct sends in the offline window',
    async () => {
      const handedOff = (m: any) => (m.progress ?? 0) >= 1.0 && m.failure_reason == null;

      // The first message tries direct, fails (recipient offline), and is handed to the Mailbox.
      const first = `e2e-window-first ${Date.now()}`;
      await call({method: 'queueMessage', args: [[offlineHandle], first]});
      await waitForMessage(first, FAIL_TIMEOUT, handedOff, 'be handed off to the Mailbox');

      // The recipient is now inside its offline window, so the next message skips the direct
      // attempt and goes straight to the Mailbox.
      const second = `e2e-window-second ${Date.now()}`;
      const queuedAt = Date.now();
      await call({method: 'queueMessage', args: [[offlineHandle], second]});
      await waitForMessage(second, WINDOW_HANDOFF_MS, handedOff, 'be handed off promptly');
      // eslint-disable-next-line no-console
      console.log(`second message handed off after ${Date.now() - queuedAt}ms`);
    },
  );
});
