/// <reference types="detox" />
/**
 * `networkChange` through the native bridge into the engine (bingle_rust #526).
 *
 * The Rust tests cover the debounce against a fake API (`bingle_jsi/tests/api/network_change_tests.rs`)
 * and bingle_core covers what the rediscovery does. This suite covers the step between: a call from
 * JavaScript reaching the engine through the Kotlin module, on the running app.
 *
 * - With no engine running, `networkChange` resolves and does nothing. Always runs.
 * - With the engine listening on localnet, one call logs the bridge's and the engine's rediscovery
 *   lines, a burst of three calls gives one rediscovery at once and one at the end of the window,
 *   and a message to the echo peer still comes back afterwards.
 *
 * The engine's rediscovery lines are `info`, and the harness runs the engine at `warn`. The second
 * suite launches the app with `logLevel` and `logMatch` launch arguments, which MainActivity hands
 * to the root component on Android: the engine logs at `info`, and the feed keeps only the lines
 * containing `network_change`. Launch arguments don't reach the props on iOS, so the log checks run
 * on Android only; the other cases run on both.
 *
 * Note: Detox replaces the global `expect`, so value assertions use Node's `assert` (see harness.ts).
 */
import {describe, it, beforeAll, afterAll} from '@jest/globals';
import assert from 'assert';
import {
  call,
  textOf,
  sleep,
  resolveNetworkInputs,
  localStatePath,
  withSenderSelection,
} from './harness';

const backend = process.env.BINGLE_E2E_BACKEND || 'testnet';
const passphrase = process.env.BINGLE_E2E_PASSPHRASE || '';
const handle = process.env.BINGLE_E2E_HANDLE || '';
const echoTo = process.env.BINGLE_E2E_ECHO_TO || '';
const nodeFile = process.env.BINGLE_E2E_NODE_FILE || '';
const stunFile = process.env.BINGLE_E2E_STUN_FILE || '';

const haveCreds = passphrase && handle && echoTo && nodeFile;
const describeOrSkip = haveCreds ? describe : describe.skip;
const itOnAndroid = device.getPlatform() === 'android' ? it : it.skip;

const LISTEN_TIMEOUT = 90000;
const ECHO_TIMEOUT = 120000;
// The launch wait plus the listening wait can outlast Jest's default 120s.
const SETUP_TIMEOUT = 180000;
// The engine's debounce window is 2 s (NETWORK_CHANGE_DEBOUNCE); wait past it between cases.
const PAST_WINDOW_MS = 3000;
const LOG_TIMEOUT = 10000;

/** The bridge's line for a rediscovery; the end of a burst adds ` (end of burst)`. */
const BRIDGE_LINE = '[BingleJsiApiImpl] network_change(): rediscovering NAT64 and STUN';
const END_OF_BURST = '(end of burst)';
const ENGINE_LINE = '[Engine::network_change] rediscovering NAT64 and re-resolving STUN servers';

/** How many rediscoveries the feed shows so far, by kind. */
async function rediscoveries(): Promise<{now: number; endOfBurst: number; engine: number}> {
  const lines = (await textOf('event-feed')).split('\n');
  const bridge = lines.filter(l => l.includes(BRIDGE_LINE));
  return {
    now: bridge.filter(l => !l.includes(END_OF_BURST)).length,
    endOfBurst: bridge.filter(l => l.includes(END_OF_BURST)).length,
    engine: lines.filter(l => l.includes(ENGINE_LINE)).length,
  };
}

/** Poll until the counts reach `expected`, and return them. Throws with the last counts on timeout. */
async function waitForRediscoveries(
  expected: {now: number; endOfBurst: number; engine: number},
  timeoutMs: number,
): Promise<void> {
  const start = Date.now();
  let seen = await rediscoveries();
  while (Date.now() - start < timeoutMs) {
    if (
      seen.now >= expected.now &&
      seen.endOfBurst >= expected.endOfBurst &&
      seen.engine >= expected.engine
    ) {
      return;
    }
    await sleep(500);
    seen = await rediscoveries();
  }
  throw new Error(
    `expected rediscoveries ${JSON.stringify(expected)} within ${timeoutMs}ms, saw ${JSON.stringify(seen)}`,
  );
}

/** The full BingleMessage record with only `text` set (nulls for the rest, to be explicit). */
function textMessage(text: string): Record<string, unknown> {
  return {
    app: null,
    type: null,
    tag: null,
    response_tag: null,
    text,
    data: null,
    cipher_suite: null,
  };
}

/** Poll the event feed until it contains `substring`. */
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

describe('bingle_jsi networkChange with no engine running', () => {
  beforeAll(async () => {
    await device.launchApp({newInstance: true});
    await device.disableSynchronization();
    await waitFor(element(by.id('app-ready')))
      .toHaveText('ready')
      .withTimeout(30000);
    await call({
      method: 'init',
      args: [{local: localStatePath(`bingle_e2e_network_change_idle_${Date.now()}.json`)}],
    });
  });

  it('resolves and does nothing', async () => {
    assert.strictEqual(await call({method: 'networkChange', args: []}), null);
    assert.strictEqual(await call({method: 'isStarted', args: []}), false);
  });
});

describeOrSkip(`bingle_jsi networkChange reaches the engine (${backend})`, () => {
  beforeAll(async () => {
    await device.launchApp({
      newInstance: true,
      launchArgs: {logLevel: 'info', logMatch: 'network_change'},
    });
    await device.disableSynchronization();
    await waitFor(element(by.id('app-ready')))
      .toHaveText('ready')
      .withTimeout(30000);

    const net = await resolveNetworkInputs(nodeFile, stunFile);
    await call({
      method: 'init',
      args: [
        withSenderSelection({
          handle,
          passphrase,
          node_file: net.node_file,
          stun_servers: net.stun_servers,
          local: localStatePath(`bingle_e2e_network_change_${Date.now()}.json`),
        }),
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
  }, SETUP_TIMEOUT);

  afterAll(async () => {
    try {
      await call({method: 'stop', args: []});
    } catch (_e) {
      // ignore: the engine may already be stopped.
    }
  });

  itOnAndroid('one call reaches the engine once', async () => {
    const before = await rediscoveries();
    assert.strictEqual(await call({method: 'networkChange', args: []}), null);
    await waitForRediscoveries(
      {now: before.now + 1, endOfBurst: before.endOfBurst, engine: before.engine + 1},
      LOG_TIMEOUT,
    );
    // A single call schedules nothing for the end of the window.
    await sleep(PAST_WINDOW_MS);
    const after = await rediscoveries();
    assert.deepStrictEqual(after, {
      now: before.now + 1,
      endOfBurst: before.endOfBurst,
      engine: before.engine + 1,
    });
  });

  itOnAndroid('a burst of three calls rediscovers once at once and once at its end', async () => {
    await sleep(PAST_WINDOW_MS);
    const before = await rediscoveries();
    assert.strictEqual(await call({method: 'repeat', args: ['networkChange', 3]}), 3);
    await waitForRediscoveries(
      {now: before.now + 1, endOfBurst: before.endOfBurst + 1, engine: before.engine + 2},
      LOG_TIMEOUT,
    );
    await sleep(PAST_WINDOW_MS);
    const after = await rediscoveries();
    assert.deepStrictEqual(after, {
      now: before.now + 1,
      endOfBurst: before.endOfBurst + 1,
      engine: before.engine + 2,
    });
  });

  it('still delivers to the echo peer after a network change', async () => {
    await sleep(PAST_WINDOW_MS);
    assert.strictEqual(await call({method: 'networkChange', args: []}), null);
    const text = `e2e-after-network-change ${Date.now()}`;
    const ok = await call({method: 'sendMessageToHandle', args: [echoTo, textMessage(text)]});
    assert.strictEqual(ok, true, 'sendMessageToHandle should report success');
    await waitForFeed(`Echo: ${text}`, ECHO_TIMEOUT);
  }, ECHO_TIMEOUT + 30000);
});
