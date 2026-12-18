/// <reference types="detox" />
/**
 * HTTPS on Android (issue #687). Algorand HTTPS goes through rustls, which checks certificates with
 * rustls-platform-verifier: Rust calls the verifier's Kotlin classes (org.rustls.platformverifier.*)
 * through the Java Native Interface (JNI), and they ask Android's trust store. Without those classes
 * in the app every HTTPS request fails, and a minified (R8) build drops them unless the library's
 * consumer rules keep them.
 *
 * The emulator in CI has no internet, so the first case needs none: the app looks a handle up on an
 * HTTPS server on the host whose certificate no authority signed. The lookup must fail, and the
 * server must see the app's TLS client reject the certificate during the handshake. Only a
 * verifier that ran and consulted the trust store sends that rejection: missing classes make
 * `init` fail first, and a verifier that never started fails without a certificate alert.
 *
 * The second case reads a handle from TestNet over real HTTPS, and runs only on the testnet
 * backend (local runs; run_e2e_android.sh's default).
 *
 * Run both against a minified release build with `run_e2e_android.sh --release`.
 * Android only: iOS verifies certificates through the Security framework, with no JNI classes.
 */
import {describe, it, beforeAll, afterAll} from '@jest/globals';
import assert from 'assert';
import {execFileSync} from 'child_process';
import fs from 'fs';
import https from 'https';
import os from 'os';
import path from 'path';
import {call, callExpectingError, localStatePath, resolveNetworkInputs} from './harness';

const backend = process.env.BINGLE_E2E_BACKEND || 'testnet';
const nodeFile = process.env.BINGLE_E2E_NODE_FILE || '';
const stunFile = process.env.BINGLE_E2E_STUN_FILE || '';
const echoHandle = process.env.BINGLE_E2E_ECHO_TO || 'echo-testnet-1';
// The host port the untrusted HTTPS server listens on; .detoxrc.js adb-reverses it, so the app
// reaches it at localhost on the emulator.
const UNTRUSTED_PORT = 18443;

const onAndroid = () => device.getPlatform() === 'android';

async function launch(): Promise<void> {
  await device.launchApp({newInstance: true});
  await device.disableSynchronization();
  await waitFor(element(by.id('app-ready')))
    .toHaveText('ready')
    .withTimeout(30000);
}

/** A self-signed certificate for localhost, valid for a day, in a new temporary directory. */
function selfSignedCertificate(): {key: Buffer; cert: Buffer} {
  const dir = fs.mkdtempSync(path.join(os.tmpdir(), 'bingle_e2e_tls_'));
  const keyPath = path.join(dir, 'key.pem');
  const certPath = path.join(dir, 'cert.pem');
  execFileSync('openssl', ['req', '-x509', '-newkey', 'rsa:2048', '-nodes', '-keyout', keyPath, '-out', certPath, '-subj', '/CN=localhost', '-days', '1'], {stdio: 'ignore'});
  const pair = {key: fs.readFileSync(keyPath), cert: fs.readFileSync(certPath)};
  fs.rmSync(dir, {recursive: true, force: true});
  return pair;
}

describe('HTTPS through rustls-platform-verifier (#687)', () => {
  let server: https.Server | null = null;
  const clientErrors: string[] = [];
  let requests = 0;

  beforeAll(async () => {
    if (!onAndroid()) {
      return;
    }
    server = https.createServer(selfSignedCertificate(), (_req, res) => {
      requests += 1;
      res.writeHead(200, {'content-type': 'application/json'});
      res.end('{}');
    });
    // A client that rejects the certificate aborts the handshake with a TLS alert, which the server
    // reports here (for example "tlsv1 alert unknown ca" or "sslv3 alert bad certificate").
    server.on('tlsClientError', err => clientErrors.push(String(err.message)));
    await new Promise<void>(resolve => server!.listen(UNTRUSTED_PORT, '127.0.0.1', resolve));
  });

  afterAll(async () => {
    if (server) {
      await new Promise<void>(resolve => server!.close(() => resolve()));
    }
  });

  it('rejects a certificate no authority signed, from the verifier', async () => {
    if (!onAndroid()) {
      return;
    }
    await launch();
    const untrustedNode = path.join(os.tmpdir(), 'bingle_e2e_untrusted_node.json');
    fs.writeFileSync(
      untrustedNode,
      JSON.stringify({
        network: 'testnet',
        client_api_url: 'https://localhost',
        client_api_port: UNTRUSTED_PORT,
        indexer_api_url: 'https://localhost',
        indexer_api_port: UNTRUSTED_PORT,
        token: 'a'.repeat(64),
        token_key: null,
        app_id: 1,
        asset_id: 2,
      }),
    );
    // No STUN is needed: the engine isn't started. resolveNetworkInputs copies the node file to the
    // device; the STUN list it reads is left out of init.
    const noStun = path.join(os.tmpdir(), 'bingle_e2e_no_stun.txt');
    fs.writeFileSync(noStun, '');
    const net = await resolveNetworkInputs(untrustedNode, noStun);
    // init fails here if the verifier's classes are missing (BingleJsiTls names the class).
    await call({
      method: 'init',
      args: [{node_file: net.node_file, local: localStatePath(`bingle_e2e_tls_${Date.now()}.json`)}],
    });

    const error = await callExpectingError({method: 'handleLookup', args: ['tls-check']});
    console.log(`handleLookup against the untrusted server failed with: ${error}`);
    console.log(`the server saw these TLS client errors: ${JSON.stringify(clientErrors)}`);

    assert.ok(
      !/ClassNotFound|platformverifier|not initiali[sz]ed/i.test(error),
      `the verifier did not run: ${error}`,
    );
    assert.strictEqual(requests, 0, 'the app sent an HTTP request over a connection it should have refused');
    assert.ok(
      clientErrors.some(e => /alert|certificate|unknown ca/i.test(e)),
      `the app's TLS client never rejected the certificate (server saw: ${JSON.stringify(clientErrors)}; app error: ${error})`,
    );
  });

  const onTestnet = backend === 'testnet' && nodeFile !== '' && stunFile !== '';
  // A release build's cleartext policy breaks HTTPS to hosts it covers (#701), so on the minified
  // build this case is expected to fail until #701 is fixed. Jest then reports it passing; once it
  // starts to pass, Jest fails it, and this line should go.
  const releaseBuild = process.env.BINGLE_E2E_ANDROID_RELEASE === '1';
  const testnetCase = !onTestnet ? it.skip : releaseBuild ? it.failing : it;
  testnetCase('reads a handle from TestNet over HTTPS', async () => {
    if (!onAndroid()) {
      return;
    }
    await launch();
    const net = await resolveNetworkInputs(nodeFile, stunFile);
    await call({
      method: 'init',
      args: [{node_file: net.node_file, local: localStatePath(`bingle_e2e_tls_testnet_${Date.now()}.json`)}],
    });
    const id = await call({method: 'handleLookup', args: [echoHandle]});
    assert.strictEqual(typeof id, 'string');
    assert.ok(id.length > 0, `handleLookup(${echoHandle}) returned an empty id`);
  });
});
